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
//! a timeout: an unlock dialog nobody answers becomes the bridge's error, never a stall. A call
//! the person starts waits [`DEFAULT_INTERACTIVE_TIMEOUT`], time to type a password; the reads
//! at start and their retries wait [`DEFAULT_KEYRING_TIMEOUT`].
//!
//! A refusal names the field it is about by its path (`name`, `mode.program`,
//! `mode.env[2].value`: [`RegistryError::Invalid`]) and never holds a value: a secret's least of
//! all, since an error's words go to the app and to the log.

use std::collections::{BTreeMap, HashMap, HashSet};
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
use armageddon_proto::local_api::KeyringFailure;
use armageddon_proto::local_api::bridges::{BlockedReason, StopReason};
use armageddon_proto::{BridgeId, LoopbackUrl};

use crate::executor::Carrier;
use crate::links::{LinkStatus, Links, Registered};
use crate::store::{StoreCallError, StoreHandle};
use crate::supervisor::{BridgeCommand, Launch, RunState, Supervisor, SupervisorError};

/// How long a keyring call the daemon makes on its own may take before it counts as failed.
pub const DEFAULT_KEYRING_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a keyring call the person started (register, update, regenerate, show the token…)
/// may take: long enough to answer an unlock dialog.
pub const DEFAULT_INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// How long a keyring call the person started may take ([`DEFAULT_INTERACTIVE_TIMEOUT`]).
    pub interactive_timeout: Duration,
    /// How long before a keyring that wasn't reachable (no session bus) is tried again.
    pub keyring_retry: Duration,
    pub clock: Arc<dyn Clock>,
    pub lookup: Lookup,
    /// What carries the store's results: turning a bridge on or off, forgetting one.
    pub carrier: Arc<Carrier>,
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
    /// The app's choice, or `None` for one made from `name`: `confluence`, then `confluence-2`.
    pub id: Option<String>,
    pub name: String,
    pub mode: NewMode,
    pub enabled: bool,
}

/// A bridge's new name and way to run (`bridges.update`); its id and token stay.
#[derive(Clone, Debug)]
pub struct Changed {
    pub id: BridgeId,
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
    /// `None` only in an update, for a secret variable that keeps the value it has.
    pub value: Option<String>,
    pub secret: bool,
}

impl fmt::Debug for NewVar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.value, self.secret) {
            (None, _) => write!(f, "{}=[kept]", self.name),
            (Some(_), true) => write!(f, "{}=[redacted]", self.name),
            (Some(value), false) => write!(f, "{}={value:?}", self.name),
        }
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
    /// The keyring couldn't be used, and what it did: locked at login, say, or not there. A
    /// read that is still waiting maps and starts the bridge when it answers.
    KeyringUnavailable(KeyringFailure, String),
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
            Self::KeyringUnavailable(..) => "keyring_unavailable",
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
            Self::KeyringUnavailable(failure, e) => {
                write!(f, "the keyring couldn't be used ({failure}): {e}")
            }
            Self::BadItem => f.write_str("its keyring item doesn't read back"),
            Self::SecretMissing(name) => write!(f, "{name} isn't in the keyring"),
            Self::Start(e) => write!(f, "it couldn't start: {e}"),
            Self::Removal(e) => write!(f, "its removal didn't finish: {e}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// What was given is refused: the field by its path (`id`, `name`, `mode.program`,
    /// `mode.args[i]`, `mode.cwd`, `mode.env[i].name`, `mode.env[i].value`, `mode.base_url`), and
    /// why, in words that never hold the value.
    #[error("{path}: {why}")]
    Invalid { path: String, why: String },
    #[error("bridge {0} is already registered")]
    Exists(BridgeId),
    #[error("no bridge {0}")]
    Unknown(BridgeId),
    #[error("bridge {0} is being removed")]
    Removing(BridgeId),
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
    #[error(
        "can't regenerate the token without all the secret environment values. \
         Re-enter the missing values with bridges.update and try again"
    )]
    IncompleteSecrets,
    #[error(
        "can't regenerate the token without the secret environment values. To recover, \
         restore the bridge's keyring item or remove and add the bridge again with its \
         secrets. Removal deletes its settings and state"
    )]
    LostSecrets,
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

impl RegistryError {
    /// What the keyring did, when it is why this failed. A gone item or a missing secret is no
    /// keyring failure: the keyring answered.
    pub fn keyring_failure(&self) -> Option<KeyringFailure> {
        match self {
            Self::Keyring(e) => Some(e.failure()),
            Self::KeyringTimeout => Some(KeyringFailure::NoAnswer),
            Self::BadItem(_) => Some(KeyringFailure::Unreadable),
            _ => None,
        }
    }

    fn invalid(path: impl Into<String>, why: impl Into<String>) -> Self {
        Self::Invalid {
            path: path.into(),
            why: why.into(),
        }
    }
}

/// A command or URL as checked: what goes in the database, the secret values given, and the
/// secret variables that keep the values they have.
struct Checked {
    mode: Mode,
    given: BTreeMap<String, SecretValue>,
    kept: Vec<String>,
}

/// An id taken by a registration under way, from its acceptance until the bridge is in the map
/// or the registration has failed (then [`Registry::undoing`] holds it until it is undone), so
/// that a second register of it answers at once. Dropped however the registration ends, a
/// cancel included.
struct Reservation<'a> {
    reserved: &'a Mutex<HashSet<BridgeId>>,
    id: BridgeId,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        release(self.reserved, &self.id);
    }
}

fn release(reserved: &Mutex<HashSet<BridgeId>>, id: &BridgeId) {
    reserved
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
}

type Map<K, V> = RwLock<Arc<HashMap<K, V>>>;

/// A request keeps this mapping, never the presented secret. A stamp can be
/// retired once and cannot be reopened, even with the same id and clock.
#[derive(Clone)]
pub(crate) struct Caller {
    pub id: BridgeId,
    retired: Arc<RwLock<Option<Retired>>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Retired {
    Revoked,
    Disabled,
    Moved,
}

impl Caller {
    fn new(id: BridgeId, enabled: bool) -> Self {
        Self {
            id,
            retired: Arc::new(RwLock::new((!enabled).then_some(Retired::Disabled))),
        }
    }

    fn retire(&self, reason: Retired) {
        *self.retired.write().unwrap_or_else(PoisonError::into_inner) = Some(reason);
    }

    /// Only for short in-memory publication or an admission check. No store
    /// work, registry lookups or waits while holding the stamp.
    pub(crate) fn current<T>(&self, publish: impl FnOnce() -> T) -> Result<T, Retired> {
        let guard = self.retired.read().unwrap_or_else(PoisonError::into_inner);
        match *guard {
            Some(reason) => Err(reason),
            None => Ok(publish()),
        }
    }
}

pub struct Registry {
    /// Itself, for the tasks it leaves running: they don't keep a stopping daemon alive.
    me: std::sync::Weak<Registry>,
    paths: Paths,
    keyring_timeout: Duration,
    interactive_timeout: Duration,
    keyring_retry: Duration,
    clock: Arc<dyn Clock>,
    lookup: Lookup,
    carrier: Arc<Carrier>,
    store: StoreHandle,
    secrets: Arc<dyn Secrets>,
    supervisor: Arc<Supervisor>,
    links: Arc<Links>,
    tokens: Map<Digest, Caller>,
    bridges: RwLock<Arc<BTreeMap<BridgeId, Bridge>>>,
    locks: Mutex<HashMap<BridgeId, Arc<tokio::sync::Mutex<()>>>>,
    /// Ids of registrations under way ([`Reservation`]).
    reserved: Mutex<HashSet<BridgeId>>,
    /// Registrations that failed, being undone: a register of one of these ids is `Removing`.
    undoing: Mutex<HashSet<BridgeId>>,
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
        let registry = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            paths: config.paths,
            keyring_timeout: config.keyring_timeout,
            interactive_timeout: config.interactive_timeout,
            keyring_retry: config.keyring_retry,
            clock: config.clock,
            lookup: config.lookup,
            carrier: config.carrier,
            store,
            secrets,
            supervisor,
            links,
            tokens: RwLock::new(Arc::new(HashMap::new())),
            bridges: RwLock::new(Arc::new(BTreeMap::new())),
            locks: Mutex::new(HashMap::new()),
            reserved: Mutex::new(HashSet::new()),
            undoing: Mutex::new(HashSet::new()),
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
            let waiting = BridgeError::KeyringUnavailable(
                KeyringFailure::NoAnswer,
                "waiting for the keyring".into(),
            );
            registry.put(Bridge {
                registration,
                error: (!removing).then_some(waiting),
            });
            if removing {
                if let Err(e) = registry.finish_removal(&id, registry.keyring_timeout).await {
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

    /// Registers a bridge: a new token and the secret variables go to the keyring, the rest to
    /// the database, and an enabled command bridge starts. A refusal leaves nothing behind.
    ///
    /// The row goes in first, marked `removing`; then the keyring item; then the mark comes off.
    /// A registration cut short anywhere before that (the daemon stopped) is finished as a
    /// removal at the next start, its keyring item deleted with it: after a restart it is either
    /// whole or gone. The id is taken from the moment the call is accepted, so a second register
    /// of it is `Exists` at once, even while the first waits on the keyring.
    pub async fn register(&self, new: NewBridge) -> Result<Bridge, RegistryError> {
        let wanted = match &new.id {
            Some(id) => Some(
                BridgeId::try_from(id.as_str())
                    .map_err(|_| RegistryError::invalid("id", "not a bridge id"))?,
            ),
            None => None,
        };
        let name = check_name(&new.name)?;
        let checked = self.check_mode(new.mode, None)?;
        let reservation = self.reserve(wanted, &name)?;
        let id = reservation.id.clone();
        let lock = self.lock_for(&id);
        let _guard = lock.lock().await;
        let command = matches!(checked.mode, Mode::Command(_));
        let mut registration = Registration {
            id: id.clone(),
            name,
            created_at: self.clock.now().into(),
            enabled: new.enabled,
            removing: true,
            mode: checked.mode,
        };
        let item = BridgeSecrets {
            token: Token::generate().map_err(|e| RegistryError::Random(e.to_string()))?,
            env: checked.given,
        };

        let row = registration.clone();
        self.store.call(move |s| s.insert_bridge(&row)).await?;
        let user = secrets::user(&id);
        let json = item.to_json();
        let mut write = spawn_keyring(self.secrets.clone(), move |s| s.set(&user, &json));
        let (completed, written) =
            match tokio::time::timeout(self.interactive_timeout, &mut write).await {
                Ok(written) => match joined(written) {
                    Ok(()) => {
                        let row = id.clone();
                        let completed = self
                            .store
                            .call(move |s| s.complete_registration(&row))
                            .await
                            .map_err(RegistryError::from);
                        (completed, Written::Landed)
                    }
                    Err(e) => (Err(e), Written::Failed),
                },
                Err(_) => (Err(RegistryError::KeyringTimeout), Written::Pending(write)),
            };
        if let Err(e) = completed {
            // The id is `Removing` from here until the undo is done; a daemon that stops first
            // finishes it at its next start.
            self.undoing(&id, true);
            drop(reservation);
            match written {
                // A write that failed wrote nothing: no keyring call, and the id is free at once.
                Written::Failed => {
                    if self.undo_registration(&id, false).await.is_ok() {
                        self.undoing(&id, false);
                    }
                }
                // Undone once the write has landed or failed, so the delete can't come before it.
                Written::Pending(write) => {
                    drop(tokio::spawn(undo_register(
                        self.me.clone(),
                        id,
                        Some(write),
                    )));
                }
                Written::Landed => {
                    drop(tokio::spawn(undo_register(self.me.clone(), id, None)));
                }
            }
            return Err(e);
        }
        registration.removing = false;
        self.put(Bridge {
            registration,
            error: None,
        });
        drop(reservation);
        self.links.add(&id, !command, new.enabled, self.clock.now());
        self.set_token(&id, Some(&item.token));
        if command && new.enabled {
            self.start(&id, &item);
        }
        self.get(&id).ok_or(RegistryError::Unknown(id))
    }

    /// A bridge's new name and way to run. Its id, token, creation time and enabled stay; a
    /// secret variable given no value keeps the one it has. A running command bridge restarts
    /// with them; one that runs another way now, or at another address, is called as if newly
    /// registered (its hello is waited for again).
    ///
    /// The keyring item is written first with the secret values old and new, then the row, then
    /// the item again with only the new ones: cut short anywhere, the row's variables are all in
    /// the keyring.
    pub async fn update(&self, changed: Changed) -> Result<Bridge, RegistryError> {
        let id = changed.id;
        let name = check_name(&changed.name)?;
        let lock = self.lock_for(&id);
        let _guard = lock.lock().await;
        let bridge = self.live(&id)?;
        let old = &bridge.registration;
        let old_spec = match &old.mode {
            Mode::Command(spec) => Some(spec),
            Mode::Url(_) => None,
        };
        let checked = self.check_mode(changed.mode, old_spec)?;
        let had_secrets =
            old_spec.is_some_and(|s| s.env.iter().any(|v| v.value == EnvValue::Secret));
        let command = matches!(checked.mode, Mode::Command(_));
        let must_read = had_secrets || !checked.given.is_empty() || (command && old.enabled);
        let item = if must_read {
            let old_item = self.read_item(&id, self.interactive_timeout).await?;
            let mut kept = BTreeMap::new();
            for name in &checked.kept {
                match old_item.env.get(name) {
                    Some(value) => {
                        kept.insert(name.clone(), value.clone());
                    }
                    None => {
                        return Err(RegistryError::SecretMissing(name.clone()));
                    }
                }
            }
            let mut both = old_item.env.clone();
            both.extend(checked.given.clone());
            let mut env = kept;
            env.extend(checked.given);
            if both != old_item.env {
                self.write_item(&id, &old_item.token, both.clone()).await?;
            }
            Some((old_item.token, env, both))
        } else {
            None
        };

        let moved = match (&old.mode, &checked.mode) {
            (Mode::Url(a), Mode::Url(b)) => a != b,
            (Mode::Command(_), Mode::Command(_)) => false,
            _ => true,
        };
        let caller = self.caller(&id);
        let row = id.clone();
        let (row_name, row_mode) = (name.clone(), checked.mode.clone());
        let found = self
            .store
            .call(move |s| {
                let changed = s.update_bridge(&row, &row_name, &row_mode)?;
                // Retire the mode checked by an old hello before the next
                // writer job, including the gap before the registry updates.
                if changed
                    && moved
                    && let Some(caller) = caller
                {
                    caller.retire(Retired::Moved);
                }
                Ok(changed)
            })
            .await?;
        if !found {
            return Err(RegistryError::Unknown(id));
        }
        let item = match item {
            Some((token, env, written)) => {
                if env != written {
                    // Only the variables left behind stay if this fails: harmless, and gone
                    // with the bridge.
                    if let Err(e) = self.write_item(&id, &token, env.clone()).await {
                        tracing::warn!(bridge = id.as_str(), error = %e,
                            "couldn't drop the secret variables an update took out");
                    }
                }
                Some(BridgeSecrets { token, env })
            }
            None => None,
        };
        let was_command = old_spec.is_some();
        let enabled = old.enabled;
        self.modify(&id, |b| {
            b.registration.name = name;
            b.registration.mode = checked.mode;
            if moved {
                self.links.changes().reset_health(&id);
            }
        });
        let stopped = if was_command && (!command || !enabled) {
            match self.supervisor.stop(&id, StopReason::Restart).await {
                Ok(()) | Err(SupervisorError::Unknown(_)) => Ok(()),
                Err(e) => Err(RegistryError::Supervisor(e)),
            }
        } else {
            Ok(())
        };
        if moved {
            self.links
                .reset(&id, !command, enabled, self.clock.now())
                .await;
            self.renew(&id, enabled);
        }
        stopped?;
        // An enabled command bridge always has its item read (`must_read`).
        if command
            && enabled
            && let Some(item) = &item
        {
            let launch = self.launch(&id, item)?;
            let restarted = if was_command {
                self.supervisor.restart(launch, StopReason::Restart).await
            } else {
                self.supervisor.start(launch)
            };
            match restarted {
                Ok(_) => self.set_error(&id, None),
                Err(e) => self.set_error(&id, Some(BridgeError::Start(e.to_string()))),
            }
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
        let now = self.clock.now();
        let carrier = self.carrier.clone();
        let off = (!enabled).then(|| self.caller(id)).flatten();
        // Its lapses ended (off) or kept again (on), carried in the job.
        self.store
            .call(move |s| {
                if let Some(executed) = s.set_bridge_enabled(&row, enabled, now)? {
                    if let Some(caller) = off {
                        caller.retire(Retired::Disabled);
                    }
                    carrier.carry(executed);
                }
                Ok(())
            })
            .await?;
        self.modify(id, |b| {
            if b.registration.enabled != enabled {
                b.registration.enabled = enabled;
                self.links.changes().reset_health(id);
            }
        });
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
        if !bridge.registration.enabled {
            self.renew(id, true);
        }
        if !command && self.mapped(id) {
            return Ok(());
        }
        // The item: a command bridge's variables, and an unmapped bridge's way back after a
        // read at start that was refused (a dismissed unlock dialog). This is the one read
        // again, and only because the person asked.
        let item = match self.read_optional(id, self.interactive_timeout).await {
            Ok(Some(item)) => item,
            Ok(None) => {
                self.set_error(id, Some(BridgeError::TokenMissing));
                return Err(RegistryError::TokenMissing(id.clone()));
            }
            Err(e) => {
                let error = match &e {
                    RegistryError::BadItem(_) => BridgeError::BadItem,
                    other => BridgeError::KeyringUnavailable(
                        other.keyring_failure().unwrap_or(KeyringFailure::Failed),
                        other.to_string(),
                    ),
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

    /// A new token. The old one is refused from the moment this succeeds. A running command
    /// bridge restarts with the new one; a URL bridge gets 401 until it is given the new one,
    /// which this returns for it (`None` for a command bridge).
    pub async fn regenerate(&self, id: &BridgeId) -> Result<Option<Token>, RegistryError> {
        let started = std::time::Instant::now();
        let lock = self.lock_for(id);
        let _guard = lock.lock().await;
        let locked = started.elapsed();
        let bridge = self.live(id)?;
        // A missing or corrupt item can be rebuilt. A refused or failed read tells us
        // nothing about its contents. A write failure always goes back to the caller.
        let saved = match self.read_optional(id, self.interactive_timeout).await {
            Ok(item) => item,
            Err(
                RegistryError::BadItem(_) | RegistryError::Keyring(SecretsError::Unreadable(_)),
            ) => None,
            Err(e) => return Err(e),
        };
        // Even a stopped command will need every secret on its next start. Check before
        // writing or changing live state. Only a readable item can be fixed by an update.
        if let Mode::Command(spec) = &bridge.registration.mode {
            for var in spec.env.iter().filter(|v| v.value == EnvValue::Secret) {
                let item = saved.as_ref().ok_or(RegistryError::LostSecrets)?;
                if !item.env.contains_key(&var.name) {
                    return Err(RegistryError::IncompleteSecrets);
                }
            }
        }
        let env = saved.map(|item| item.env).unwrap_or_default();
        let read = started.elapsed();
        let token = Token::generate().map_err(|e| RegistryError::Random(e.to_string()))?;
        let item = self.write_item(id, &token, env).await?;
        let written = started.elapsed();
        self.switch_token(
            id,
            Some(&item.token),
            matches!(bridge.registration.mode, Mode::Url(_)),
        );
        self.set_error(id, None);
        // Where the time goes: the lock (another call on this bridge), the keyring's read and
        // its write, and the rest.
        let step = |d: std::time::Duration| u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        tracing::debug!(
            bridge = id.as_str(),
            lock_us = step(locked),
            read_us = step(read.saturating_sub(locked)),
            write_us = step(written.saturating_sub(read)),
            "the token regenerated"
        );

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
        let caller = self.caller(id);
        self.store
            .call(move |s| {
                s.mark_bridge_removing(&row)?;
                if let Some(caller) = caller {
                    caller.retire(Retired::Revoked);
                }
                Ok(())
            })
            .await?;
        self.modify(id, |b| {
            b.registration.removing = true;
            self.links.changes().reset_health(id);
        });
        self.set_token(id, None);
        self.links.forget(id).await;
        self.supervisor.remove(id).await;
        let result = self.finish_removal(id, self.interactive_timeout).await;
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
        let item = self.read_item(id, self.interactive_timeout).await?;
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
        let (blocked, keyring) = match &bridge.error {
            Some(BridgeError::TokenMissing | BridgeError::BadItem) => {
                (Some(BlockedReason::TokenMissing), None)
            }
            Some(BridgeError::KeyringUnavailable(failure, _)) => (
                Some(BlockedReason::KeyringUnavailable),
                Some(failure.clone()),
            ),
            _ => (None, None),
        };
        let registered = Registered {
            url_mode: matches!(bridge.registration.mode, Mode::Url(_)),
            enabled: bridge.registration.enabled,
            removing: bridge.registration.removing,
            blocked,
            keyring,
            registered_at: bridge.registration.created_at.as_jiff(),
        };
        Some(self.links.status(id, &registered))
    }

    /// The bridges' calls: health, settings, requests.
    pub fn links(&self) -> &Arc<Links> {
        &self.links
    }

    /// A command bridge's process id while it runs: a diagnostic, off the wire.
    pub fn bridge_pid(&self, id: &BridgeId) -> Option<u32> {
        match self.supervisor.status(id)? {
            RunState::Running { pid, .. } => Some(pid),
            _ => None,
        }
    }

    /// A URL bridge's token, for the person to copy into it. A command bridge's is never shown.
    pub async fn token(&self, id: &BridgeId) -> Result<Token, RegistryError> {
        let bridge = self.live(id)?;
        if !matches!(bridge.registration.mode, Mode::Url(_)) {
            return Err(RegistryError::NotRevealed(id.clone()));
        }
        Ok(self.read_item(id, self.interactive_timeout).await?.token)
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
        self.authenticate(presented).map(|caller| caller.id)
    }

    pub(crate) fn authenticate(&self, presented: &str) -> Option<Caller> {
        let tokens = self
            .tokens
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        tokens.get(&Digest::of(presented)).cloned()
    }

    // ---------------------------------------------------------------------------------------

    /// Takes an id for a registration: `wanted`, unless a bridge or another registration has
    /// it, or else one made from `name`.
    fn reserve(
        &self,
        wanted: Option<BridgeId>,
        name: &str,
    ) -> Result<Reservation<'_>, RegistryError> {
        let mut reserved = self.reserved.lock().unwrap_or_else(PoisonError::into_inner);
        let undoing = self.undoing.lock().unwrap_or_else(PoisonError::into_inner);
        let bridges = self.snapshot();
        let id = {
            let taken = |id: &BridgeId| {
                bridges.contains_key(id) || reserved.contains(id) || undoing.contains(id)
            };
            match wanted {
                Some(id) if undoing.contains(&id) => return Err(RegistryError::Removing(id)),
                Some(id) if taken(&id) => return Err(RegistryError::Exists(id)),
                Some(id) => id,
                None => id_from_name(name, bridges.len() + reserved.len() + undoing.len(), taken)
                    .ok_or_else(|| {
                    RegistryError::invalid("name", "no bridge id can be made of it")
                })?,
            }
        };
        drop(undoing);
        reserved.insert(id.clone());
        Ok(Reservation {
            reserved: &self.reserved,
            id,
        })
    }

    /// Checks a command or URL. With `old`, the command it replaces: a secret variable of it
    /// may be given again with no value, to keep the one it has.
    fn check_mode(
        &self,
        mode: NewMode,
        old: Option<&CommandSpec>,
    ) -> Result<Checked, RegistryError> {
        let mut given = BTreeMap::new();
        let mut kept = Vec::new();
        let mode = match mode {
            NewMode::Url { url } => Mode::Url(
                LoopbackUrl::try_from(url.as_str())
                    .map_err(|_| RegistryError::invalid("mode.base_url", "not a loopback URL"))?,
            ),
            NewMode::Command {
                program,
                args,
                cwd,
                env,
            } => {
                let home = self.lookup.home.as_deref();
                let path = resolve_program(&program, home, self.lookup.path.clone())?;
                if let Some(i) = args.iter().position(|a| a.contains('\0')) {
                    return Err(RegistryError::invalid(
                        format!("mode.args[{i}]"),
                        "an argument can't hold NUL",
                    ));
                }
                // Kept as entered (`~/wiki`), as the program is, so the app finds what it sent;
                // resolved at each start.
                let cwd = cwd.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty());
                if let Some(cwd) = &cwd {
                    let folder = absolute_folder(cwd, home)
                        .map_err(|why| RegistryError::invalid("mode.cwd", why))?;
                    // Checked now, so the add flow says so; a folder gone later fails the start.
                    if !Path::new(&folder).is_dir() {
                        return Err(RegistryError::invalid("mode.cwd", "no folder there"));
                    }
                }
                let was_secret = |name: &str| {
                    old.is_some_and(|o| {
                        o.env
                            .iter()
                            .any(|v| v.name == name && v.value == EnvValue::Secret)
                    })
                };
                let mut vars = Vec::with_capacity(env.len());
                for (i, var) in env.into_iter().enumerate() {
                    check_variable(i, &var, &vars)?;
                    let value = match (var.value, var.secret) {
                        (Some(value), true) => {
                            given.insert(var.name.clone(), SecretValue::new(value));
                            EnvValue::Secret
                        }
                        (Some(value), false) => EnvValue::Plain(value),
                        (None, true) if was_secret(&var.name) => {
                            kept.push(var.name.clone());
                            EnvValue::Secret
                        }
                        (None, _) => {
                            return Err(RegistryError::invalid(
                                format!("mode.env[{i}].value"),
                                "a value is needed",
                            ));
                        }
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
        Ok(Checked { mode, given, kept })
    }

    /// The rest of a removal, once the row is marked and the bridge stopped: the keyring item,
    /// the state folder, then the registration.
    async fn finish_removal(&self, id: &BridgeId, wait: Duration) -> Result<(), RegistryError> {
        let user = secrets::user(id);
        self.keyring(wait, move |s| s.delete(&user)).await?;
        remove_state_dir(&self.paths.state_root(), id).map_err(RegistryError::StateDir)?;
        // Last: until every step has succeeded, the marked row is what finishes the removal.
        let row = id.clone();
        let now = self.clock.now();
        // Its countdowns sent back, its setup card withdrawn, its lapses ended: carried in the
        // job.
        let carrier = self.carrier.clone();
        self.store
            .call(move |s| {
                carrier.carry(s.forget_bridge(&row, now)?);
                Ok(())
            })
            .await?;
        self.forget(id);
        Ok(())
    }

    /// Removes what a registration that failed left: its row, its state folder and, if its
    /// keyring write `landed`, its item (one delete, no retry). The row goes last, so a failure
    /// leaves it marked `removing` for the next start.
    async fn undo_registration(&self, id: &BridgeId, landed: bool) -> Result<(), RegistryError> {
        if landed {
            let user = secrets::user(id);
            self.keyring(self.keyring_timeout, move |s| s.delete(&user))
                .await?;
        }
        remove_state_dir(&self.paths.state_root(), id).map_err(RegistryError::StateDir)?;
        let row = id.clone();
        let now = self.clock.now();
        let carrier = self.carrier.clone();
        self.store
            .call(move |s| {
                carrier.carry(s.forget_bridge(&row, now)?);
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Marks `id` as a registration being undone (`on`), or no longer.
    fn undoing(&self, id: &BridgeId, on: bool) {
        let mut undoing = self.undoing.lock().unwrap_or_else(PoisonError::into_inner);
        if on {
            undoing.insert(id.clone());
        } else {
            undoing.remove(id);
        }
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
            Err(e) => Err(BridgeError::KeyringUnavailable(e.failure(), e.to_string())),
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
        self.caller(id).is_some()
    }

    fn caller(&self, id: &BridgeId) -> Option<Caller> {
        self.tokens
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .find(|owner| &owner.id == id)
            .cloned()
    }

    /// After the old stamp was retired on the writer, start accepting
    /// requests with the same token under a fresh stamp.
    fn renew(&self, id: &BridgeId, enabled: bool) {
        let mut guard = self.tokens.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(owner) = Arc::make_mut(&mut guard)
            .values_mut()
            .find(|owner| &owner.id == id)
        {
            *owner = Caller::new(id.clone(), enabled);
        }
    }

    fn launch(&self, id: &BridgeId, item: &BridgeSecrets) -> Result<Launch, RegistryError> {
        let bridge = self.live(id)?;
        let Mode::Command(spec) = bridge.registration.mode else {
            return Err(RegistryError::Unknown(id.clone()));
        };
        let mut env = Vec::with_capacity(spec.env.len());
        let mut secrets = Vec::new();
        for var in spec.env {
            let value = match var.value {
                EnvValue::Plain(value) => value,
                EnvValue::Secret => match item.env.get(&var.name) {
                    Some(value) => {
                        secrets.push(value.clone());
                        value.expose().to_owned()
                    }
                    None => {
                        self.set_error(id, Some(BridgeError::SecretMissing(var.name.clone())));
                        return Err(RegistryError::SecretMissing(var.name));
                    }
                },
            };
            env.push((var.name, value));
        }
        let cwd = match spec.cwd {
            Some(cwd) => match absolute_folder(&cwd, self.lookup.home.as_deref()) {
                Ok(cwd) => Some(PathBuf::from(cwd)),
                Err(why) => {
                    self.set_error(id, Some(BridgeError::Start(format!("its folder: {why}"))));
                    return Err(RegistryError::invalid("mode.cwd", why));
                }
            },
            None => None,
        };
        Ok(Launch {
            id: id.clone(),
            command: BridgeCommand {
                program: spec.path,
                args: spec.args,
                env,
                cwd,
            },
            token: item.token.clone(),
            secrets,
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
    async fn read_item(
        &self,
        id: &BridgeId,
        wait: Duration,
    ) -> Result<BridgeSecrets, RegistryError> {
        match self.read_optional(id, wait).await? {
            Some(item) => Ok(item),
            None => {
                self.set_error(id, Some(BridgeError::TokenMissing));
                Err(RegistryError::TokenMissing(id.clone()))
            }
        }
    }

    async fn read_optional(
        &self,
        id: &BridgeId,
        wait: Duration,
    ) -> Result<Option<BridgeSecrets>, RegistryError> {
        let user = secrets::user(id);
        match self.keyring(wait, move |s| s.get(&user)).await? {
            Some(json) => Ok(Some(BridgeSecrets::from_json(&json)?)),
            None => Ok(None),
        }
    }

    /// Writes the bridge's keyring item, for a call the person started.
    async fn write_item(
        &self,
        id: &BridgeId,
        token: &Token,
        env: BTreeMap<String, SecretValue>,
    ) -> Result<BridgeSecrets, RegistryError> {
        let item = BridgeSecrets {
            token: token.clone(),
            env,
        };
        let user = secrets::user(id);
        let json = item.to_json();
        self.keyring(self.interactive_timeout, move |s| s.set(&user, &json))
            .await?;
        Ok(item)
    }

    async fn keyring<T, F>(&self, wait: Duration, f: F) -> Result<T, RegistryError>
    where
        T: Send + 'static,
        F: FnOnce(&dyn Secrets) -> Result<T, SecretsError> + Send + 'static,
    {
        keyring(self.secrets.clone(), wait, f).await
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
        let id = bridge.registration.id.clone();
        self.swap_bridges(|m| {
            m.insert(id.clone(), bridge);
        });
        self.links.changes().bridge(&id);
    }

    fn forget(&self, id: &BridgeId) {
        self.swap_bridges(|m| {
            m.remove(id);
        });
        self.links.changes().removed(id);
    }

    fn modify(&self, id: &BridgeId, f: impl FnOnce(&mut Bridge)) {
        self.swap_bridges(|m| {
            if let Some(b) = m.get_mut(id) {
                f(b);
            }
        });
        self.links.changes().bridge(id);
    }

    fn set_error(&self, id: &BridgeId, error: Option<BridgeError>) {
        self.modify(id, |b| b.error = error);
    }

    /// Maps `id` to `token` alone, or to nothing, and gives Links the token it calls the
    /// bridge with.
    fn set_token(&self, id: &BridgeId, token: Option<&Token>) {
        self.switch_token(id, token, false);
    }

    fn switch_token(&self, id: &BridgeId, token: Option<&Token>, regenerated_url: bool) {
        let enabled = self.get(id).is_some_and(|b| b.registration.enabled);
        let digest = token.map(Token::digest);
        {
            let mut guard = self.tokens.write().unwrap_or_else(PoisonError::into_inner);
            // Rereading an unchanged token on restart preserves in-flight work.
            if regenerated_url
                || !digest
                    .and_then(|d| guard.get(&d))
                    .is_some_and(|owner| &owner.id == id)
            {
                let next = Arc::make_mut(&mut guard);
                next.retain(|_, owner| {
                    if &owner.id == id {
                        owner.retire(Retired::Revoked);
                        return false;
                    }
                    true
                });
                if regenerated_url {
                    self.links.regenerated(id);
                }
                if let Some(digest) = digest
                    && let Some(old) = next.insert(digest, Caller::new(id.clone(), enabled))
                {
                    old.retire(Retired::Revoked);
                }
            }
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
            this.set_error(
                &id,
                Some(BridgeError::KeyringUnavailable(
                    KeyringFailure::Absent,
                    e.clone(),
                )),
            );
            drop(this);
            tokio::time::sleep(retry).await;
            continue;
        }
        this.apply_read(&id, read).await;
        return;
    }
}

/// How a registration's keyring write ended.
enum Written {
    Landed,
    Failed,
    /// Still waiting on the keyring (an unlock dialog, say).
    Pending(tokio::task::JoinHandle<Result<(), SecretsError>>),
}

/// Undoes a registration that failed after its row went in: waits for its keyring write, if it
/// is `pending`, then removes the row, the state folder and, if the write landed, the item. The
/// keyring was just answered, so its delete raises no dialog; it is tried again only while the
/// keyring can't be reached (no dialog can show then). Any other failure leaves the row marked
/// `removing`, for the next start to finish, and the id `Removing` until then. Frees the id when
/// done.
async fn undo_register(
    registry: std::sync::Weak<Registry>,
    id: BridgeId,
    pending: Option<tokio::task::JoinHandle<Result<(), SecretsError>>>,
) {
    let landed = match pending {
        // A write whose thread ended without an answer may have landed.
        Some(write) => !matches!(write.await, Ok(Err(_))),
        None => true,
    };
    loop {
        let Some(this) = registry.upgrade() else {
            return;
        };
        let lock = this.lock_for(&id);
        let guard = lock.lock().await;
        match this.undo_registration(&id, landed).await {
            Ok(()) => {
                this.undoing(&id, false);
                return;
            }
            Err(RegistryError::Keyring(SecretsError::Unavailable(e))) => {
                tracing::warn!(bridge = id.as_str(), error = %e,
                    "couldn't undo a registration that failed: the keyring can't be reached; trying again");
            }
            Err(e) => {
                tracing::warn!(bridge = id.as_str(), error = %e,
                    "couldn't undo a registration that failed; the next start finishes it");
                return;
            }
        }
        let retry = this.keyring_retry;
        drop(guard);
        drop(this);
        tokio::time::sleep(retry).await;
    }
}

/// Runs `f` on a blocking thread.
fn spawn_keyring<T, F>(
    secrets: Arc<dyn Secrets>,
    f: F,
) -> tokio::task::JoinHandle<Result<T, SecretsError>>
where
    T: Send + 'static,
    F: FnOnce(&dyn Secrets) -> Result<T, SecretsError> + Send + 'static,
{
    tokio::task::spawn_blocking(move || f(&*secrets))
}

/// A keyring call's result, once its thread has ended.
fn joined<T>(
    result: Result<Result<T, SecretsError>, tokio::task::JoinError>,
) -> Result<T, RegistryError> {
    match result {
        Err(_) => Err(RegistryError::Keyring(SecretsError::Failed(
            "the keyring call panicked".into(),
        ))),
        Ok(result) => Ok(result?),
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
    match tokio::time::timeout(timeout, spawn_keyring(secrets, f)).await {
        Err(_) => Err(RegistryError::KeyringTimeout),
        Ok(result) => joined(result),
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
    let bad = |why: String| RegistryError::invalid("mode.program", why);
    let program = program.trim();
    if program.is_empty() {
        return Err(bad("a command bridge needs a program".into()));
    }
    if program.contains('\0') {
        return Err(bad("a program can't hold NUL".into()));
    }
    if program.starts_with("~/") || program.starts_with('/') {
        return absolute_folder(program, home).map_err(bad);
    }
    if program.contains('/') {
        return Err(bad(format!("a relative path; {PATH_HINT}")));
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
        None => Err(bad(format!("not on the daemon's PATH; {PATH_HINT}"))),
    }
}

/// `~/…` or `/…`, as an absolute path in UTF-8, or why not, in words without the path.
fn absolute_folder(path: &str, home: Option<&std::ffi::OsStr>) -> Result<String, String> {
    let absolute = match path.strip_prefix("~/") {
        Some(rest) => {
            let home = home.ok_or_else(|| format!("HOME isn't set; {PATH_HINT}"))?;
            Path::new(home).join(rest)
        }
        None if path.starts_with('/') => PathBuf::from(path),
        None => return Err(format!("a relative path; {PATH_HINT}")),
    };
    absolute
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "not UTF-8".to_owned())
}

/// A bridge's name, trimmed; never empty.
fn check_name(name: &str) -> Result<String, RegistryError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(RegistryError::invalid("name", "a bridge needs a name"));
    }
    Ok(name.to_owned())
}

/// Variable `i`, after the `earlier` ones. Its value is looked at only for a NUL, and never
/// shown.
fn check_variable(i: usize, var: &NewVar, earlier: &[EnvVar]) -> Result<(), RegistryError> {
    let name = |why: &str| Err(RegistryError::invalid(format!("mode.env[{i}].name"), why));
    if var.name.is_empty() {
        return name("a variable needs a name");
    }
    if var.name.contains(['=', '\0']) {
        return name("a name can't hold = or NUL");
    }
    if is_reserved(&var.name) {
        return name("ARMAGEDDON_* variables are set by the daemon");
    }
    if earlier.iter().any(|e| e.name == var.name) {
        return name("given twice");
    }
    if var.value.as_ref().is_some_and(|v| v.contains('\0')) {
        return Err(RegistryError::invalid(
            format!("mode.env[{i}].value"),
            "a value can't hold NUL",
        ));
    }
    Ok(())
}

/// The longest id SPEC §6.3 allows.
const MAX_ID: usize = 40;

/// An id made from a bridge's name (SPEC §6.3's grammar): its ASCII letters and digits in lower
/// case, each run of anything else one `-`; `bridge` for a name with none. Taken already, it
/// gets `-2`, `-3`… Of `taken_count + 2` candidates, at most `taken_count` are taken, so one is
/// free: `None` isn't reached.
fn id_from_name(
    name: &str,
    taken_count: usize,
    taken: impl Fn(&BridgeId) -> bool,
) -> Option<BridgeId> {
    let mut base = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let with = |suffix: &str| {
        let mut id = base.clone();
        // ASCII only: every byte is a char boundary.
        id.truncate(MAX_ID - suffix.len());
        while id.ends_with('-') {
            id.pop();
        }
        if id.is_empty() {
            id.push_str("bridge");
        }
        id.push_str(suffix);
        BridgeId::try_from(id.as_str()).ok()
    };
    std::iter::once(String::new())
        .chain((2..=taken_count.saturating_add(2)).map(|n| format!("-{n}")))
        .filter_map(|suffix| with(&suffix))
        .find(|id| !taken(id))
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
