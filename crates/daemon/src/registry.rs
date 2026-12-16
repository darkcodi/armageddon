//! Bridges as the daemon knows them (SPEC §7.1): registered, enabled or disabled, and removed.
//! Each has its `armb_` token (SPEC §4) in the keyring, and a command bridge runs under the
//! [`Supervisor`] with it (SPEC §7.2).
//!
//! The token map answers [`Registry::resolve`] on every push: a bridge for a token, keyed on the
//! token's SHA-256, so no raw token is ever compared. Reading it takes a read lock for as long
//! as it takes to clone an `Arc`, and every change swaps in a new map, so a push never waits on
//! a keyring prompt, and an operation that has returned has already swapped.
//!
//! Operations on one bridge run one at a time, under that bridge's async mutex: the one lock
//! held across an `.await`, on purpose, so a regenerate racing a remove can't put a removed
//! bridge's token back. Reads never take it. Every keyring call runs on a blocking thread under
//! a timeout: an unlock dialog nobody answers becomes the bridge's error, never a stall.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use armageddon_core::bridge_run::env::is_reserved;
use armageddon_core::clock::Clock;
use armageddon_core::secrets::{self, BridgeSecrets, SecretValue, Secrets, SecretsError};
use armageddon_core::store::{CommandSpec, EnvValue, EnvVar, Mode, Registration};
use armageddon_core::token::{Digest, Token};
use armageddon_proto::local_api::bridges::{BlockedReason, StopReason};
use armageddon_proto::{BridgeId, LoopbackUrl};

use crate::links::{LinkStatus, Links, Registered};
use crate::store::{StoreCallError, StoreHandle};
use crate::supervisor::{BridgeCommand, Launch, Supervisor, SupervisorError};

/// How long a keyring call may take before it counts as failed.
pub const DEFAULT_KEYRING_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the daemon keeps things. `config.toml` will fill it in (M2-service).
#[derive(Clone, Debug)]
pub struct Paths {
    /// `$XDG_DATA_HOME/armageddon` or `~/Library/Application Support/Armageddon`.
    pub data_dir: PathBuf,
    /// `ARMAGEDDON_URL`, e.g. `http://127.0.0.1:47821`.
    pub daemon_url: String,
}

impl Paths {
    /// The folder holding each bridge's state folder (SPEC §7.2).
    pub fn state_root(&self) -> PathBuf {
        self.data_dir.join("bridges")
    }

    /// The database file.
    pub fn database(&self) -> PathBuf {
        self.data_dir.join("armageddon.db")
    }
}

/// How long before a keyring that wasn't reachable at all is tried again.
pub const DEFAULT_KEYRING_RETRY: Duration = Duration::from_secs(10);

pub struct RegistryConfig {
    pub paths: Paths,
    /// How long a keyring call may take before the caller gets an error. At start, how long
    /// [`Registry::load`] waits: the reads themselves go on.
    pub keyring_timeout: Duration,
    /// How long before a keyring that wasn't reachable (no session bus) is tried again.
    pub keyring_retry: Duration,
    pub clock: Arc<dyn Clock>,
    pub lookup: Lookup,
}

/// Where a program as entered is looked for: `~/` is HOME, a bare name is found on PATH.
#[derive(Clone, Debug, Default)]
pub struct Lookup {
    pub home: Option<OsString>,
    pub path: Option<OsString>,
}

impl Lookup {
    /// The daemon's own HOME and PATH.
    pub fn from_env() -> Self {
        Self {
            home: std::env::var_os("HOME"),
            path: std::env::var_os("PATH"),
        }
    }
}

/// A bridge to register, as the app's Add bridge dialog gives it.
#[derive(Clone, Debug)]
pub struct NewBridge {
    pub id: String,
    pub name: String,
    pub mode: NewMode,
}

#[derive(Clone, Debug)]
pub enum NewMode {
    Command {
        /// Absolute, `~/…`, or a bare name found on the daemon's PATH.
        program: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<NewVar>,
    },
    Url {
        url: String,
    },
}

/// One environment variable. A secret one (locked in the app) goes to the keyring.
#[derive(Clone)]
pub struct NewVar {
    pub name: String,
    pub value: String,
    pub secret: bool,
}

impl fmt::Debug for NewVar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = if self.secret {
            "[redacted]"
        } else {
            &self.value
        };
        write!(f, "{}={value:?}", self.name)
    }
}

/// A bridge, and what is wrong with it, if anything. Never holds a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bridge {
    pub registration: Registration,
    pub error: Option<BridgeError>,
}

/// What keeps a bridge from working, for the app to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeError {
    /// Never answered by a new token in secret: a URL bridge would break without a word.
    TokenMissing,
    /// The keyring failed or hasn't answered yet (locked at login, say). A read that is still
    /// waiting maps and starts the bridge when it answers.
    KeyringUnavailable(String),
    /// The keyring item isn't a bridge's.
    BadItem,
    /// A secret variable's value isn't in the keyring.
    SecretMissing(String),
    /// The supervisor wouldn't start it.
    Start(String),
    /// Its removal didn't finish; it goes on at the next start.
    Removal(String),
}

impl BridgeError {
    /// A stable name for the app and the local API.
    pub fn code(&self) -> &'static str {
        match self {
            Self::TokenMissing => "token_missing",
            Self::KeyringUnavailable(_) => "keyring_unavailable",
            Self::BadItem => "keyring_item_unreadable",
            Self::SecretMissing(_) => "secret_missing",
            Self::Start(_) => "start_failed",
            Self::Removal(_) => "removal_unfinished",
        }
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenMissing => f.write_str("its token isn't in the keyring"),
            Self::KeyringUnavailable(e) => write!(f, "the keyring didn't answer: {e}"),
            Self::BadItem => f.write_str("its keyring item doesn't read back"),
            Self::SecretMissing(name) => write!(f, "{name} isn't in the keyring"),
            Self::Start(e) => write!(f, "it couldn't start: {e}"),
            Self::Removal(e) => write!(f, "its removal didn't finish: {e}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("not a bridge id: {0}")]
    BadId(String),
    #[error("a bridge needs a name")]
    BadName,
    #[error("bridge {0} is already registered")]
    Exists(BridgeId),
    #[error("no bridge {0}")]
    Unknown(BridgeId),
    #[error("bridge {0} is being removed")]
    Removing(BridgeId),
    #[error("{0}")]
    BadVariable(String),
    #[error("{0}")]
    BadProgram(String),
    #[error("not a loopback URL: {0}")]
    BadUrl(String),
    /// A command bridge's token goes to its own process, and nowhere else.
    #[error("bridge {0} is started by the daemon; its token isn't shown")]
    NotRevealed(BridgeId),
    #[error("bridge {0}'s token isn't in the keyring")]
    TokenMissing(BridgeId),
    /// `bridges.restart` on a URL bridge: whoever runs it restarts it.
    #[error("bridge {0} is run outside Armageddon; restart it where it runs")]
    NotCommand(BridgeId),
    #[error("bridge {0} is stopped")]
    Disabled(BridgeId),
    #[error("{0} isn't in the keyring")]
    SecretMissing(String),
    #[error("{0}")]
    Random(String),
    #[error(transparent)]
    Keyring(#[from] SecretsError),
    #[error("the keyring didn't answer in time")]
    KeyringTimeout,
    #[error(transparent)]
    BadItem(#[from] secrets::BadItem),
    #[error(transparent)]
    Store(#[from] StoreCallError),
    #[error("{0}")]
    Supervisor(SupervisorError),
    #[error("couldn't delete the bridge's state folder: {0}")]
    StateDir(io::Error),
}

type Map<K, V> = RwLock<Arc<HashMap<K, V>>>;

pub struct Registry {
    paths: Paths,
    keyring_timeout: Duration,
    keyring_retry: Duration,
    clock: Arc<dyn Clock>,
    lookup: Lookup,
    store: StoreHandle,
    secrets: Arc<dyn Secrets>,
    supervisor: Arc<Supervisor>,
    links: Arc<Links>,
    tokens: Map<Digest, BridgeId>,
    bridges: RwLock<Arc<BTreeMap<BridgeId, Bridge>>>,
    locks: Mutex<HashMap<BridgeId, Arc<tokio::sync::Mutex<()>>>>,
}

impl Registry {
    /// Reads every registration, and each bridge's token from the keyring, in parallel, and
    /// starts the enabled command bridges. It waits for the keyring at most `keyring_timeout`:
    /// a read still waiting then (a keyring locked at login) goes on, and when it answers, its
    /// bridge is mapped and started. Until then the bridge shows `keyring_unavailable`.
    /// A bridge whose token is missing isn't started and shows `token_missing`: never a new
    /// token in secret. A row marked `removing` is never mapped or started: its removal is
    /// finished.
    pub async fn load(
        config: RegistryConfig,
        store: StoreHandle,
        secrets: Arc<dyn Secrets>,
        supervisor: Arc<Supervisor>,
        links: Arc<Links>,
    ) -> Result<Arc<Self>, RegistryError> {
        let registry = Arc::new(Self {
            paths: config.paths,
            keyring_timeout: config.keyring_timeout,
            keyring_retry: config.keyring_retry,
            clock: config.clock,
            lookup: config.lookup,
            store,
            secrets,
            supervisor,
            links,
            tokens: RwLock::new(Arc::new(HashMap::new())),
            bridges: RwLock::new(Arc::new(BTreeMap::new())),
            locks: Mutex::new(HashMap::new()),
        });
        let registrations = registry.store.call(|s| s.bridges()).await?;
        let now = registry.clock.now();
        let mut live = Vec::new();
        for r in registrations.iter().filter(|r| !r.removing) {
            let url = matches!(r.mode, Mode::Url(_));
            registry.links.add(&r.id, url, r.enabled, now);
            live.push((r.id.clone(), r.mode.clone()));
        }
        registry.links.restore(live).await;
        let deadline = tokio::time::Instant::now() + registry.keyring_timeout;
        let mut reads = Vec::new();
        for registration in registrations {
            let id = registration.id.clone();
            let removing = registration.removing;
            let waiting = BridgeError::KeyringUnavailable("waiting for the keyring".into());
            registry.put(Bridge {
                registration,
                error: (!removing).then_some(waiting),
            });
            if removing {
                if let Err(e) = registry.finish_removal(&id).await {
                    registry.set_error(&id, Some(BridgeError::Removal(e.to_string())));
                }
                continue;
            }
            reads.push(tokio::spawn(read_at_start(Arc::downgrade(&registry), id)));
        }
        for read in reads {
            // A read that hasn't answered by the deadline is left to finish on its own.
            let _ = tokio::time::timeout_at(deadline, read).await;
        }
        Ok(registry)
    }

    /// Registers a bridge, enabled: a new token and the secret variables go to the keyring,
    /// the rest to the database, and a command bridge starts. A refusal leaves nothing behind.
    pub async fn register(&self, new: NewBridge) -> Result<Bridge, RegistryError> {
        let (registration, env) = self.validate(new)?;
        let id = registration.id.clone();
        let lock = self.lock_for(&id);
        let _guard = lock.lock().await;
        if self.get(&id).is_some() {
            return Err(RegistryError::Exists(id));
        }

        let item = BridgeSecrets {
            token: Token::generate().map_err(|e| RegistryError::Random(e.to_string()))?,
            env,
        };
        let user = secrets::user(&id);
        let json = item.to_json();
        self.keyring(move |s| s.set(&user, &json)).await?;

        let row = registration.clone();
        if let Err(e) = self.store.call(move |s| s.insert_bridge(&row)).await {
            let user = secrets::user(&id);
            // Undo the keyring write; the registration failed either way.
            let _ = self.keyring(move |s| s.delete(&user)).await;
            return Err(e.into());
        }
        let command = matches!(registration.mode, Mode::Command(_));
        self.put(Bridge {
            registration,
            error: None,
        });
        self.links.add(&id, !command, true, self.clock.now());
        self.set_token(&id, Some(&item.token));
        if command {
            self.start(&id, &item);
        }
        self.get(&id).ok_or(RegistryError::Unknown(id))
    }

    /// Starts or stops a bridge. A disabled bridge keeps its token: its pushes get 503
    /// `unavailable` (M2-ingest), so its outbox keeps them.
    pub async fn set_enabled(&self, id: &BridgeId, enabled: bool) -> Result<(), RegistryError> {
        let lock = self.lock_for(id);
        let _guard = lock.lock().await;
        let bridge = self.live(id)?;
        let row = id.clone();
        self.store
            .call(move |s| s.set_bridge_enabled(&row, enabled))
            .await?;
        self.update(id, |b| b.registration.enabled = enabled);
        let command = matches!(bridge.registration.mode, Mode::Command(_));
        if !enabled {
            self.links.disable(id).await;
            if command {
                match self.supervisor.stop(id, StopReason::Disabled).await {
                    Ok(()) | Err(SupervisorError::Unknown(_)) => {}
                    Err(e) => return Err(RegistryError::Supervisor(e)),
                }
            }
            return Ok(());
        }
        self.links.enable(id);
        if !command && self.mapped(id) {
            return Ok(());
        }
        // The item: a command bridge's variables, and an unmapped bridge's way back after a
        // read at start that was refused (a dismissed unlock dialog). This is the one read
        // again, and only because the person asked.
        let item = match self.read_optional(id).await {
            Ok(Some(item)) => item,
            Ok(None) => {
                self.set_error(id, Some(BridgeError::TokenMissing));
                return Err(RegistryError::TokenMissing(id.clone()));
            }
            Err(e) => {
                let error = match &e {
                    RegistryError::BadItem(_) => BridgeError::BadItem,
                    other => BridgeError::KeyringUnavailable(other.to_string()),
                };
                self.set_error(id, Some(error));
                return Err(e);
            }
        };
        self.set_token(id, Some(&item.token));
        self.set_error(id, None);
        if command {
            self.start(id, &item);
        }
        Ok(())
    }

    /// A new token. The old one is refused from the moment this returns. A running command
    /// bridge restarts with the new one; a URL bridge gets 401 until it is given the new one,
    /// which this returns for it (`None` for a command bridge).
    pub async fn regenerate(&self, id: &BridgeId) -> Result<Option<Token>, RegistryError> {
        let lock = self.lock_for(id);
        let _guard = lock.lock().await;
        let bridge = self.live(id)?;
        // The secret variables are kept. A missing or unreadable item is replaced: this is how
        // a bridge whose token was lost gets a new one.
        // A keyring that fails is an error: writing now would drop the secret variables it
        // couldn't read.
        let env = match self.read_optional(id).await {
            Ok(Some(item)) => item.env,
            Ok(None) | Err(RegistryError::BadItem(_)) => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        let item = BridgeSecrets {
            token: Token::generate().map_err(|e| RegistryError::Random(e.to_string()))?,
            env,
        };
        let user = secrets::user(id);
        let json = item.to_json();
        self.keyring(move |s| s.set(&user, &json)).await?;
        self.set_token(id, Some(&item.token));
        self.set_error(id, None);

        match &bridge.registration.mode {
            Mode::Url(_) => Ok(Some(item.token)),
            Mode::Command(_) => {
                if bridge.registration.enabled {
                    let launch = self.launch(id, &item)?;
                    if let Err(e) = self
                        .supervisor
                        .restart(launch, StopReason::Regenerate)
                        .await
                    {
                        self.set_error(id, Some(BridgeError::Start(e.to_string())));
                    }
                }
                Ok(None)
            }
        }
    }

    /// Removes a bridge: stops it, deletes its keyring item, its state folder, and its
    /// registration, hello and scopes. Its events and scan reports stay. The row is marked
    /// `removing` first and forgotten last, so a removal cut short anywhere is finished by the
    /// next start or the next `remove`, never undone.
    pub async fn remove(&self, id: &BridgeId) -> Result<(), RegistryError> {
        let lock = self.lock_for(id);
        let _guard = lock.lock().await;
        if self.get(id).is_none() {
            return Err(RegistryError::Unknown(id.clone()));
        }
        let row = id.clone();
        self.store
            .call(move |s| s.mark_bridge_removing(&row))
            .await?;
        self.update(id, |b| b.registration.removing = true);
        self.set_token(id, None);
        self.links.forget(id).await;
        self.supervisor.remove(id).await;
        let result = self.finish_removal(id).await;
        if let Err(e) = &result {
            self.set_error(id, Some(BridgeError::Removal(e.to_string())));
        }
        result
    }

    /// Restarts a command bridge's process (`bridges.restart`): with its keyring item read
    /// again, since the person asked. A URL bridge is restarted by whoever runs it.
    pub async fn restart(&self, id: &BridgeId) -> Result<(), RegistryError> {
        let lock = self.lock_for(id);
        let _guard = lock.lock().await;
        let bridge = self.live(id)?;
        if !matches!(bridge.registration.mode, Mode::Command(_)) {
            return Err(RegistryError::NotCommand(id.clone()));
        }
        if !bridge.registration.enabled {
            return Err(RegistryError::Disabled(id.clone()));
        }
        let item = self.read_item(id).await?;
        self.set_token(id, Some(&item.token));
        let launch = self.launch(id, &item)?;
        match self.supervisor.restart(launch, StopReason::Restart).await {
            Ok(_) => {
                self.set_error(id, None);
                Ok(())
            }
            Err(e) => {
                self.set_error(id, Some(BridgeError::Start(e.to_string())));
                Err(RegistryError::Supervisor(e))
            }
        }
    }

    /// Where a bridge stands, for the app (SPEC §7.4), and the facts beside it.
    pub fn status(&self, id: &BridgeId) -> Option<LinkStatus> {
        let bridge = self.get(id)?;
        let blocked = match &bridge.error {
            Some(BridgeError::TokenMissing | BridgeError::BadItem) => {
                Some(BlockedReason::TokenMissing)
            }
            Some(BridgeError::KeyringUnavailable(_)) => Some(BlockedReason::KeyringUnavailable),
            _ => None,
        };
        let registered = Registered {
            url_mode: matches!(bridge.registration.mode, Mode::Url(_)),
            enabled: bridge.registration.enabled,
            removing: bridge.registration.removing,
            blocked,
            registered_at: bridge.registration.created_at.as_jiff(),
        };
        Some(self.links.status(id, &registered))
    }

    /// The bridges' calls: health, settings, requests.
    pub fn links(&self) -> &Arc<Links> {
        &self.links
    }

    /// A URL bridge's token, for the person to copy into it. A command bridge's is never shown.
    pub async fn token(&self, id: &BridgeId) -> Result<Token, RegistryError> {
        let bridge = self.live(id)?;
        if !matches!(bridge.registration.mode, Mode::Url(_)) {
            return Err(RegistryError::NotRevealed(id.clone()));
        }
        Ok(self.read_item(id).await?.token)
    }

    /// Every bridge, by id, being removed ones included.
    pub fn list(&self) -> Vec<Bridge> {
        self.snapshot().values().cloned().collect()
    }

    pub fn get(&self, id: &BridgeId) -> Option<Bridge> {
        self.snapshot().get(id).cloned()
    }

    /// The bridge a presented token belongs to, or `None`: 401 (SPEC §4).
    pub fn resolve(&self, presented: &str) -> Option<BridgeId> {
        let tokens = self
            .tokens
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        tokens.get(&Digest::of(presented)).cloned()
    }

    // ---------------------------------------------------------------------------------------

    fn validate(
        &self,
        new: NewBridge,
    ) -> Result<(Registration, BTreeMap<String, SecretValue>), RegistryError> {
        let id = BridgeId::try_from(new.id.as_str())
            .map_err(|_| RegistryError::BadId(new.id.clone()))?;
        let name = new.name.trim().to_owned();
        if name.is_empty() {
            return Err(RegistryError::BadName);
        }
        let mut secrets = BTreeMap::new();
        let mode = match new.mode {
            NewMode::Url { url } => Mode::Url(
                LoopbackUrl::try_from(url.as_str()).map_err(|_| RegistryError::BadUrl(url))?,
            ),
            NewMode::Command {
                program,
                args,
                cwd,
                env,
            } => {
                let home = self.lookup.home.as_deref();
                let path = resolve_program(&program, home, self.lookup.path.clone())?;
                if args.iter().any(|a| a.contains('\0')) {
                    return Err(RegistryError::BadProgram("an argument holds a NUL".into()));
                }
                let cwd = match cwd.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()) {
                    Some(cwd) => Some(absolute_folder(&cwd, home)?),
                    None => None,
                };
                let mut vars = Vec::with_capacity(env.len());
                for var in env {
                    check_variable(&var, &vars)?;
                    let value = if var.secret {
                        secrets.insert(var.name.clone(), SecretValue::new(var.value));
                        EnvValue::Secret
                    } else {
                        EnvValue::Plain(var.value)
                    };
                    vars.push(EnvVar {
                        name: var.name,
                        value,
                    });
                }
                Mode::Command(CommandSpec {
                    program: program.trim().to_owned(),
                    path,
                    args,
                    cwd,
                    env: vars,
                })
            }
        };
        let registration = Registration {
            id,
            name,
            created_at: self.clock.now().into(),
            enabled: true,
            removing: false,
            mode,
        };
        Ok((registration, secrets))
    }

    /// The rest of a removal, once the row is marked and the bridge stopped: the keyring item,
    /// the state folder, then the registration.
    async fn finish_removal(&self, id: &BridgeId) -> Result<(), RegistryError> {
        let user = secrets::user(id);
        self.keyring(move |s| s.delete(&user)).await?;
        remove_state_dir(&self.paths.state_root(), id).map_err(RegistryError::StateDir)?;
        // Last: until every step has succeeded, the marked row is what finishes the removal.
        let row = id.clone();
        self.store.call(move |s| s.forget_bridge(&row)).await?;
        self.forget(id);
        Ok(())
    }

    /// What a read at start found, applied under the bridge's mutex: only to a bridge still
    /// registered, not being removed, and not given a token since (a regenerate).
    async fn apply_read(&self, id: &BridgeId, read: Result<Option<String>, SecretsError>) {
        let lock = self.lock_for(id);
        let _guard = lock.lock().await;
        let Ok(bridge) = self.live(id) else {
            return;
        };
        if self.mapped(id) {
            return;
        }
        let item = match read {
            Ok(Some(json)) => BridgeSecrets::from_json(&json).map_err(|_| BridgeError::BadItem),
            Ok(None) => Err(BridgeError::TokenMissing),
            Err(e) => Err(BridgeError::KeyringUnavailable(e.to_string())),
        };
        match item {
            Err(error) => self.set_error(id, Some(error)),
            Ok(item) => {
                self.set_token(id, Some(&item.token));
                self.set_error(id, None);
                if bridge.registration.enabled
                    && matches!(bridge.registration.mode, Mode::Command(_))
                {
                    self.start(id, &item);
                }
            }
        }
    }

    fn mapped(&self, id: &BridgeId) -> bool {
        self.tokens
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .any(|owner| owner == id)
    }

    fn launch(&self, id: &BridgeId, item: &BridgeSecrets) -> Result<Launch, RegistryError> {
        let bridge = self.live(id)?;
        let Mode::Command(spec) = bridge.registration.mode else {
            return Err(RegistryError::Unknown(id.clone()));
        };
        let mut env = Vec::with_capacity(spec.env.len());
        for var in spec.env {
            let value = match var.value {
                EnvValue::Plain(value) => value,
                EnvValue::Secret => match item.env.get(&var.name) {
                    Some(value) => value.expose().to_owned(),
                    None => {
                        self.set_error(id, Some(BridgeError::SecretMissing(var.name.clone())));
                        return Err(RegistryError::SecretMissing(var.name));
                    }
                },
            };
            env.push((var.name, value));
        }
        Ok(Launch {
            id: id.clone(),
            command: BridgeCommand {
                program: spec.path,
                args: spec.args,
                env,
                cwd: spec.cwd.map(PathBuf::from),
            },
            token: item.token.clone(),
        })
    }

    /// Starts a command bridge; what goes wrong becomes its error. Its token is mapped in the
    /// same step: no bridge runs with a token the map doesn't hold. Called under the bridge's
    /// lock.
    fn start(&self, id: &BridgeId, item: &BridgeSecrets) {
        self.set_token(id, Some(&item.token));
        let Ok(launch) = self.launch(id, item) else {
            return;
        };
        match self.supervisor.start(launch) {
            Ok(_) | Err(SupervisorError::AlreadyRunning(_)) => self.set_error(id, None),
            Err(e) => self.set_error(id, Some(BridgeError::Start(e.to_string()))),
        }
    }

    /// The bridge's keyring item; a missing one is an error, and the bridge's error.
    async fn read_item(&self, id: &BridgeId) -> Result<BridgeSecrets, RegistryError> {
        match self.read_optional(id).await? {
            Some(item) => Ok(item),
            None => {
                self.set_error(id, Some(BridgeError::TokenMissing));
                Err(RegistryError::TokenMissing(id.clone()))
            }
        }
    }

    async fn read_optional(&self, id: &BridgeId) -> Result<Option<BridgeSecrets>, RegistryError> {
        let user = secrets::user(id);
        match self.keyring(move |s| s.get(&user)).await? {
            Some(json) => Ok(Some(BridgeSecrets::from_json(&json)?)),
            None => Ok(None),
        }
    }

    async fn keyring<T, F>(&self, f: F) -> Result<T, RegistryError>
    where
        T: Send + 'static,
        F: FnOnce(&dyn Secrets) -> Result<T, SecretsError> + Send + 'static,
    {
        keyring(self.secrets.clone(), self.keyring_timeout, f).await
    }

    /// The bridge, unless it is unknown or being removed.
    fn live(&self, id: &BridgeId) -> Result<Bridge, RegistryError> {
        match self.get(id) {
            None => Err(RegistryError::Unknown(id.clone())),
            Some(b) if b.registration.removing => Err(RegistryError::Removing(id.clone())),
            Some(b) => Ok(b),
        }
    }

    fn lock_for(&self, id: &BridgeId) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.clone())
            .or_default()
            .clone()
    }

    fn snapshot(&self) -> Arc<BTreeMap<BridgeId, Bridge>> {
        self.bridges
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn swap_bridges(&self, f: impl FnOnce(&mut BTreeMap<BridgeId, Bridge>)) {
        let mut guard = self.bridges.write().unwrap_or_else(PoisonError::into_inner);
        let mut next = (**guard).clone();
        f(&mut next);
        *guard = Arc::new(next);
    }

    fn put(&self, bridge: Bridge) {
        self.swap_bridges(|m| {
            m.insert(bridge.registration.id.clone(), bridge);
        });
    }

    fn forget(&self, id: &BridgeId) {
        self.swap_bridges(|m| {
            m.remove(id);
        });
    }

    fn update(&self, id: &BridgeId, f: impl FnOnce(&mut Bridge)) {
        self.swap_bridges(|m| {
            if let Some(b) = m.get_mut(id) {
                f(b);
            }
        });
    }

    fn set_error(&self, id: &BridgeId, error: Option<BridgeError>) {
        self.update(id, |b| b.error = error);
    }

    /// Maps `id` to `token` alone, or to nothing, and gives Links the token it calls the
    /// bridge with.
    fn set_token(&self, id: &BridgeId, token: Option<&Token>) {
        {
            let mut guard = self.tokens.write().unwrap_or_else(PoisonError::into_inner);
            let mut next = (**guard).clone();
            next.retain(|_, owner| owner != id);
            if let Some(token) = token {
                next.insert(token.digest(), id.clone());
            }
            *guard = Arc::new(next);
        }
        self.links.set_token(id, token.cloned());
    }
}

/// A bridge's one keyring read at start. It has no deadline: a locked keyring answers when the
/// person unlocks it, and nothing else reads meanwhile, so no second unlock dialog appears. Only
/// a keyring that wasn't reachable at all (no session bus yet) is tried again. It holds the
/// registry weakly, so a daemon shutting down isn't kept alive by it.
async fn read_at_start(registry: std::sync::Weak<Registry>, id: BridgeId) {
    loop {
        let Some(this) = registry.upgrade() else {
            return;
        };
        let secrets = this.secrets.clone();
        let retry = this.keyring_retry;
        drop(this);
        let user = secrets::user(&id);
        let read = tokio::task::spawn_blocking(move || secrets.get(&user))
            .await
            .unwrap_or_else(|_| Err(SecretsError::Failed("the keyring call panicked".into())));
        let Some(this) = registry.upgrade() else {
            return;
        };
        if let Err(SecretsError::Unavailable(e)) = &read {
            if this.live(&id).is_err() {
                return;
            }
            this.set_error(&id, Some(BridgeError::KeyringUnavailable(e.clone())));
            drop(this);
            tokio::time::sleep(retry).await;
            continue;
        }
        this.apply_read(&id, read).await;
        return;
    }
}

/// Runs `f` on a blocking thread, giving up after `timeout`. A call that times out keeps its
/// thread until the keyring answers (an unlock dialog); nothing waits for it.
async fn keyring<T, F>(
    secrets: Arc<dyn Secrets>,
    timeout: Duration,
    f: F,
) -> Result<T, RegistryError>
where
    T: Send + 'static,
    F: FnOnce(&dyn Secrets) -> Result<T, SecretsError> + Send + 'static,
{
    let call = tokio::task::spawn_blocking(move || f(&*secrets));
    match tokio::time::timeout(timeout, call).await {
        Err(_) => Err(RegistryError::KeyringTimeout),
        Ok(Err(_)) => Err(RegistryError::Keyring(SecretsError::Failed(
            "the keyring call panicked".into(),
        ))),
        Ok(Ok(result)) => Ok(result?),
    }
}

const PATH_HINT: &str =
    "give the full path: the daemon's PATH under systemd or launchd isn't your shell's";

/// The program as an absolute path: `~/` expanded, a bare name found on `path`. A relative path
/// is refused, since the daemon's working folder means nothing to the person.
pub fn resolve_program(
    program: &str,
    home: Option<&std::ffi::OsStr>,
    path: Option<OsString>,
) -> Result<String, RegistryError> {
    let program = program.trim();
    if program.is_empty() {
        return Err(RegistryError::BadProgram(
            "a command bridge needs a program".into(),
        ));
    }
    if program.contains('\0') {
        return Err(RegistryError::BadProgram("the program holds a NUL".into()));
    }
    if program.starts_with("~/") || program.starts_with('/') {
        return absolute_folder(program, home);
    }
    if program.contains('/') {
        return Err(RegistryError::BadProgram(format!(
            "{program} is a relative path; {PATH_HINT}"
        )));
    }
    let found = path.iter().flat_map(std::env::split_paths).find_map(|dir| {
        let candidate = dir.join(program);
        let executable = std::fs::metadata(&candidate).is_ok_and(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        });
        (executable && candidate.is_absolute()).then_some(candidate)
    });
    match found.and_then(|p| p.to_str().map(str::to_owned)) {
        Some(path) => Ok(path),
        None => Err(RegistryError::BadProgram(format!(
            "{program} isn't on the daemon's PATH; {PATH_HINT}"
        ))),
    }
}

/// `~/…` or `/…`, as an absolute path in UTF-8.
fn absolute_folder(path: &str, home: Option<&std::ffi::OsStr>) -> Result<String, RegistryError> {
    let absolute = match path.strip_prefix("~/") {
        Some(rest) => {
            let home = home.ok_or_else(|| {
                RegistryError::BadProgram(format!("{path}: HOME isn't set; {PATH_HINT}"))
            })?;
            Path::new(home).join(rest)
        }
        None if path.starts_with('/') => PathBuf::from(path),
        None => {
            return Err(RegistryError::BadProgram(format!(
                "{path} is a relative path; {PATH_HINT}"
            )));
        }
    };
    absolute
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| RegistryError::BadProgram(format!("{path} isn't UTF-8")))
}

fn check_variable(var: &NewVar, earlier: &[EnvVar]) -> Result<(), RegistryError> {
    let bad = |why: &str| Err(RegistryError::BadVariable(format!("{:?}: {why}", var.name)));
    if var.name.is_empty() {
        return bad("a variable needs a name");
    }
    if var.name.contains(['=', '\0']) {
        return bad("a name can't hold = or NUL");
    }
    if is_reserved(&var.name) {
        return bad("ARMAGEDDON_* variables are set by the daemon");
    }
    if var.value.contains('\0') {
        return bad("a value can't hold NUL");
    }
    if earlier.iter().any(|e| e.name == var.name) {
        return bad("it's given twice");
    }
    Ok(())
}

/// Deletes `<root>/<id>` and nothing else: a symlink there is unlinked, never followed, and a
/// folder's contents go without following the links inside it.
fn remove_state_dir(root: &Path, id: &BridgeId) -> io::Result<()> {
    let dir = root.join(id.as_str());
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.is_dir() => {
            make_writable(&dir);
            std::fs::remove_dir_all(&dir)
        }
        Ok(_) => std::fs::remove_file(&dir),
    }
}

/// Gives `top` and every real folder under it u+rwx, so a folder its bridge made read-only
/// (Go's module cache leaves them) can't hold the removal open. Links aren't followed: a
/// folder is known by its entry's own type. The bridge is stopped by then. What fails here is
/// left for the delete to report.
fn make_writable(top: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let mut folders = vec![top.to_owned()];
    while let Some(dir) = folders.pop() {
        if let Ok(meta) = std::fs::symlink_metadata(&dir) {
            let mode = meta.permissions().mode();
            if mode & 0o700 != 0o700 {
                let _ =
                    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode | 0o700));
            }
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(entry.path());
            }
        }
    }
}
