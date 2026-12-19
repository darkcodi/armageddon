//! The daemon assembled: the store, the supervisor, Links, the registry, ingest, the topics task
//! and the local API, started as one by [`Daemon::start`] and stopped as one by
//! [`Running::stop`].
//!
//! **One daemon per data folder and per socket.** Before anything else, the daemon takes an
//! exclusive `flock` on `<data_dir>/daemon.lock` and on `<socket>.lock`, held for its life: a
//! second daemon on either is [`StartError::AlreadyRunning`] before it opens the store or
//! touches the socket. Only the lock's holder probes the socket and replaces a stale one.
//!
//! **Start order:** the locks; the socket, bound; the store; the ingest port, bound, which gives
//! the bridges' `ARMAGEDDON_URL`; the supervisor, the status board, Links and the registry,
//! whose load starts the bridges; the proposals of previously removed bridges, withdrawn
//! (`withdraw_orphans`); the executor, which takes up the actions the last run left open
//! (`resume`); the agent host and intake; ingest, serving; the topics task; the API, serving. A failure stops what had started.
//!
//! **Stop is the reverse:** the API stops accepting and reading, and its calls in flight get
//! 5 s; ingest stops; the topics task ends; the executor cuts its calls and records their
//! answers (2 s); the bridges get SIGTERM, then SIGKILL after their grace (10 s); Links ends
//! its tasks; the store closes last, then both locks are released.

use std::fs::{File, TryLockError};
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::git::coder::push::Transport;
use armageddon_core::bridge_run::env::inherited;
use armageddon_core::clock::Clock;
use armageddon_core::secrets::Secrets;
use armageddon_core::store::Store;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::api::{self, ApiConfig, ApiServer, ApiSocket, Ctx, Info, Limits, SocketError, Topics};
use crate::changes::Changes;
use crate::executor::{Carrier, Carry, Executor, ExecutorConfig, LocalGit};
use crate::ingest::{BindError, IngestConfig, IngestListener, IngestServer, StatusBoard};
use crate::links::{Links, LinksConfig};
use crate::registry::{
    DEFAULT_INTERACTIVE_TIMEOUT, DEFAULT_KEYRING_RETRY, DEFAULT_KEYRING_TIMEOUT, Lookup, Paths,
    Registry, RegistryConfig,
};
use crate::store::{DEFAULT_CAPACITY, StoreHandle, StoreThread};
use crate::supervisor::{Supervisor, SupervisorConfig, Timing};
use crate::timer::Timer;

/// The port bridges reach the daemon on (plan §3.2).
pub use armageddon_proto::limits::DEFAULT_DAEMON_PORT;

/// How long the store gets to close at stop once every part is gone.
const STORE_CLOSE: Duration = Duration::from_secs(10);

pub struct Config {
    pub data_dir: PathBuf,
    pub socket: PathBuf,
    /// Where bridges push: loopback only; port 0 takes a free one (tests).
    pub listen: SocketAddr,
    pub secrets: Arc<dyn Secrets>,
    pub timer: Arc<dyn Timer>,
    /// Tests only: the app that may `decide`. `None`: the `armageddon` beside the daemon.
    pub app_path: Option<PathBuf>,
    pub tuning: Tuning,
}

/// Every wait and limit, SPEC's and the plan's by default; shorter in tests.
pub struct Tuning {
    pub timing: Timing,
    /// Its `changes` is the daemon's own; whatever is here is replaced.
    pub links: LinksConfig,
    /// Its `listen` is [`Config::listen`].
    pub ingest: IngestConfig,
    pub keyring_timeout: Duration,
    pub interactive_timeout: Duration,
    pub keyring_retry: Duration,
    pub limits: Limits,
    pub call_grace: Duration,
    pub lookup: Lookup,
    /// What bridges inherit of the daemon's environment.
    pub inherited_env: Vec<(String, String)>,
    /// `--dev`: `dev.propose` is served. Off, it is `unknown_method`.
    pub dev: bool,
    /// The binary opts in explicitly. Library launches never discover Claude by default.
    pub agents: Option<crate::agents::Config>,
    /// Tests only: holds the topics task.
    pub topics_hold: Option<api::topics::Hold>,
    /// How git reaches the person's remotes, for the Coder and an approved push: the daemon's
    /// own environment and `/usr/bin/git`, 120 s a call. Tests give their own HOME.
    pub git: Transport,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            timing: Timing::default(),
            links: LinksConfig::default(),
            ingest: IngestConfig::default(),
            keyring_timeout: DEFAULT_KEYRING_TIMEOUT,
            interactive_timeout: DEFAULT_INTERACTIVE_TIMEOUT,
            keyring_retry: DEFAULT_KEYRING_RETRY,
            limits: Limits::default(),
            call_grace: Duration::from_secs(5),
            lookup: Lookup::from_env(),
            inherited_env: inherited(std::env::vars()),
            dev: false,
            agents: None,
            topics_hold: None,
            git: crate::agents::git_transport(),
        }
    }
}

/// Why the daemon didn't start, with the exit code `armageddond` gives for it.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// Another daemon holds the lock, or answers on the socket: 69.
    #[error("another daemon is running: {0}")]
    AlreadyRunning(String),
    /// The port is taken: 69.
    #[error("{0}")]
    PortTaken(String),
    /// A folder, a socket path or an address it can't use: 78.
    #[error("{0}")]
    Config(String),
    /// Anything else: 70.
    #[error("{0}")]
    Other(String),
}

impl StartError {
    /// `sysexits.h`'s: `EX_UNAVAILABLE`, `EX_CONFIG`, `EX_SOFTWARE`.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::AlreadyRunning(_) | Self::PortTaken(_) => 69,
            Self::Config(_) => 78,
            Self::Other(_) => 70,
        }
    }
}

/// An exclusive `flock` on a file, held until dropped.
struct Lock(File);

impl Lock {
    fn take(path: &Path) -> Result<Self, StartError> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| StartError::Config(format!("{}: {e}", path.display())))?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(TryLockError::WouldBlock) => Err(StartError::AlreadyRunning(format!(
                "{} is held",
                path.display()
            ))),
            Err(TryLockError::Error(e)) => {
                Err(StartError::Other(format!("{}: {e}", path.display())))
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Between fork and exec a child can still hold the same open file description.
        // Closing our descriptor alone would leave the next daemon locked out until exec.
        if let Err(e) = self.0.unlock() {
            tracing::warn!(error = %e, "couldn't release a daemon lock");
        }
    }
}

/// Refuses paths owned by a different effective UID.
pub(crate) fn check_owned_uid(uid: u32, me: u32, path: &Path) -> io::Result<()> {
    if uid != me {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another account", path.display()),
        ));
    }
    Ok(())
}

/// Ensures `dir` exists as a real directory (not a symlink) owned by the current effective UID,
/// and enforces mode 0700.
pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    let me = api::peer::my_uid();
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is a symlink", dir.display()),
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a folder", dir.display()),
                ));
            }
            check_owned_uid(meta.uid(), me, dir)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            let meta = std::fs::symlink_metadata(dir)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a folder", dir.display()),
                ));
            }
            check_owned_uid(meta.uid(), me, dir)?;
        }
        Err(e) => return Err(e),
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Makes the data folder, mode 0700, refusing symlinks and foreign ownership.
fn data_folder(dir: &Path) -> Result<(), StartError> {
    ensure_private_dir(dir).map_err(|e| StartError::Config(format!("{}: {e}", dir.display())))
}

/// The data folder when no flag names one, on this host: see [`default_data_dir_on`].
pub fn default_data_dir(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    default_data_dir_on(armageddon_proto::local_api::paths::Os::HOST, var)
}

/// The data folder when no flag names one: `~/Library/Application Support/Armageddon` on macOS;
/// `$XDG_DATA_HOME/armageddon`, else `~/.local/share/armageddon`, on Linux. `None` without a
/// HOME (or an absolute XDG_DATA_HOME).
pub fn default_data_dir_on(
    os: armageddon_proto::local_api::paths::Os,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    use armageddon_proto::local_api::paths::Os;
    let absolute = |name: &str| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
    match os {
        Os::MacOs => absolute("HOME").map(|h| h.join("Library/Application Support/Armageddon")),
        Os::Linux => absolute("XDG_DATA_HOME")
            .map(|d| d.join("armageddon"))
            .or_else(|| absolute("HOME").map(|h| h.join(".local/share/armageddon"))),
    }
}

/// How long the process waits, after the daemon has stopped, for its runtime's threads.
pub const RUNTIME_END: Duration = Duration::from_secs(2);

/// Runs `main` on `runtime`, then ends the runtime within `bound`. A blocking thread still
/// held (a keyring call waiting on an unlock dialog nobody answers) is left to the process's
/// exit, not waited for: a runtime's drop would wait on it without limit, and the stopped
/// daemon's process would outlive its stop.
pub fn run_on<T>(
    runtime: tokio::runtime::Runtime,
    main: impl Future<Output = T>,
    bound: Duration,
) -> T {
    let out = runtime.block_on(main);
    runtime.shutdown_timeout(bound);
    out
}

pub struct Daemon;

impl Daemon {
    pub async fn start(config: Config) -> Result<Running, StartError> {
        let Config {
            data_dir,
            socket,
            listen,
            secrets,
            timer,
            app_path,
            tuning,
        } = config;
        let started_at = timer.now();

        data_folder(&data_dir)?;
        let data_lock = Lock::take(&data_dir.join("daemon.lock"))?;
        api::socket_folder(&socket).map_err(socket_error)?;
        let socket_lock = Lock::take(&lock_path(&socket))?;
        // The port after the socket's lock, so a second daemon on this socket is refused by the
        // lock; and before the socket's file and the store, so a port taken leaves nothing.
        let listener = IngestListener::bind(IngestConfig {
            listen,
            ..tuning.ingest
        })
        .await
        .map_err(bind_error)?;
        let api_socket = ApiSocket::bind(&socket).await.map_err(socket_error)?;

        // What `assemble` opens that must be closed in order, filled as it goes. On a failure
        // its locals, every other handle to the store among them, are gone when it returns, so
        // closing these waits on nothing; the socket's file went with `api_socket`.
        let mut parts = None;
        let assembled = assemble(
            Pieces {
                data_dir,
                socket: socket.clone(),
                secrets,
                timer,
                app_path,
                tuning,
                started_at,
            },
            listener,
            api_socket,
            &mut parts,
        )
        .await;
        match (assembled, parts) {
            (Ok(a), Some(parts)) => {
                tracing::info!(socket = %socket.display(), addr = %a.addr, "the daemon is running");
                Ok(Running {
                    api: a.api,
                    ingest: a.ingest,
                    topics_stop: a.topics_stop,
                    topics_task: a.topics_task,
                    registry: a.registry,
                    executor: a.executor,
                    parts,
                    addr: a.addr,
                    socket,
                    _locks: [socket_lock, data_lock],
                })
            }
            (Ok(a), None) => {
                // Not reached: `assemble` fills the parts before it can succeed.
                drop(a);
                Err(StartError::Other("the daemon's parts went missing".into()))
            }
            (Err(e), parts) => {
                if let Some(parts) = parts {
                    parts.close().await;
                }
                Err(e)
            }
        }
    }
}

/// What [`assemble`] builds the daemon from.
struct Pieces {
    data_dir: PathBuf,
    socket: PathBuf,
    secrets: Arc<dyn Secrets>,
    timer: Arc<dyn Timer>,
    app_path: Option<PathBuf>,
    tuning: Tuning,
    started_at: jiff::Timestamp,
}

/// What [`assemble`] gives back, beside the parts.
struct Assembled {
    api: ApiServer,
    ingest: IngestServer,
    topics_stop: watch::Sender<bool>,
    topics_task: JoinHandle<()>,
    registry: Arc<Registry>,
    executor: Arc<Executor>,
    addr: SocketAddr,
}

/// The store, the bridges and the API, on the port and socket `start` took. What must be
/// closed in order goes into `parts` as soon as it exists.
async fn assemble(
    pieces: Pieces,
    listener: IngestListener,
    api_socket: ApiSocket,
    parts: &mut Option<Parts>,
) -> Result<Assembled, StartError> {
    let Pieces {
        data_dir,
        socket,
        secrets,
        timer,
        app_path,
        tuning,
        started_at,
    } = pieces;
    let tuning_dev = tuning.dev;
    let database = data_dir.join("armageddon.db");
    private_database(&database).map_err(|e| StartError::Other(format!("the database: {e}")))?;
    let store =
        Store::open(&database).map_err(|e| StartError::Other(format!("the database: {e}")))?;
    let (store_thread, store) = StoreThread::spawn(store, DEFAULT_CAPACITY)
        .map_err(|e| StartError::Other(format!("the store's thread: {e}")))?;
    *parts = Some(Parts {
        store: store.clone(),
        store_thread,
        supervisor: None,
        links: None,
        executor: None,
        agents: None,
    });

    let addr = listener.local_addr();
    let daemon_url = format!("http://{addr}");
    let changes = Arc::new(Changes::new());
    let clock: Arc<dyn Clock> = timer.clone();
    let supervisor = Arc::new(Supervisor::new(SupervisorConfig {
        daemon_url: daemon_url.clone(),
        state_root: data_dir.join("bridges"),
        records: data_dir.join("run/groups"),
        inherited_env: tuning.inherited_env,
        timing: tuning.timing,
        clock: clock.clone(),
        changes: changes.clone(),
    }));
    // What a daemon killed on this folder left, before any bridge starts. `start` holds the
    // data folder by now: a second daemon, refused, never gets here.
    supervisor.end_leftovers().await;
    let board = Arc::new(StatusBoard::with_changes(changes.clone()));
    let links = Links::new(
        LinksConfig {
            daemon_port: Some(addr.port()),
            changes: changes.clone(),
            ..tuning.links
        },
        timer.clone(),
        store.clone(),
        board.clone(),
        supervisor.clone(),
    );
    if let Some(parts) = parts.as_mut() {
        parts.supervisor = Some(supervisor.clone());
        parts.links = Some(links.clone());
    }
    // The registry's results wait in it until the executor exists (a removal its load finishes).
    let carrier = Arc::new(Carrier::default());
    let registry = match Registry::load(
        RegistryConfig {
            paths: Paths {
                data_dir: data_dir.clone(),
                daemon_url,
            },
            keyring_timeout: tuning.keyring_timeout,
            interactive_timeout: tuning.interactive_timeout,
            keyring_retry: tuning.keyring_retry,
            clock: clock.clone(),
            lookup: tuning.lookup,
            carrier: carrier.clone(),
        },
        store.clone(),
        secrets,
        supervisor.clone(),
        links.clone(),
    )
    .await
    {
        Ok(registry) => registry,
        Err(e) => return Err(StartError::Other(format!("the bridges: {e}"))),
    };
    // A bridge removed before its proposals were withdrawn with it left them waiting for a send
    // that can never be: withdrawn now, after the load (which can finish a removal) and before
    // `resume` (which would take up their sends). Carried as the load's results are.
    let now = clock.now();
    match store.call(move |s| s.withdraw_orphans(now)).await {
        Ok(executed) => carrier.carry(executed),
        Err(e) => {
            return Err(StartError::Other(format!(
                "the proposals of bridges removed before: {e}"
            )));
        }
    }

    // The executor's answerer and waker start first; then what the last run left open is
    // taken up, before any bridge can push.
    let executor = Executor::start(
        store.clone(),
        links.clone(),
        supervisor.clone(),
        timer.clone(),
        changes.clone(),
        ExecutorConfig {
            local: crate::agents::coder_root(&data_dir).map(|root| {
                Arc::new(LocalGit {
                    root,
                    transport: tuning.git.clone(),
                })
            }),
            ..ExecutorConfig::default()
        },
    );
    if let Some(parts) = parts.as_mut() {
        parts.executor = Some(executor.clone());
    }
    // Before `resume`, and before the API or the bridges' HTTP serve: what the registry's load
    // left is carried first, and from here on every carry is carried in its own job, never kept.
    let carry: Arc<dyn Carry> = executor.clone();
    carrier.set(&carry);
    if let Err(e) = executor.resume().await {
        return Err(StartError::Other(format!("the actions left open: {e}")));
    }
    if let Some(config) = tuning.agents {
        let agents = crate::agents::Agents::start(
            config,
            &data_dir,
            &socket,
            store.clone(),
            registry.clone(),
            executor.clone(),
            timer.clone(),
            tuning.git.clone(),
        )
        .await
        .map_err(StartError::Other)?;
        if let Some(parts) = parts.as_mut() {
            parts.agents = agents;
        }
    }
    let ingest = listener.serve(
        registry.clone(),
        store.clone(),
        board.clone(),
        clock,
        executor.clone(),
    );
    let (topics_stop, topics_stopped) = watch::channel(false);
    let changes_for_api = changes.clone();
    let (topics, topics_task) = Topics::start(
        registry.clone(),
        store.clone(),
        executor.clone(),
        timer.clone(),
        changes,
        tuning.limits.topic_capacity,
        topics_stopped,
        tuning.topics_hold.clone(),
    );
    let app = match app_path {
        Some(path) => std::fs::canonicalize(&path).unwrap_or(path),
        None => api::peer::app_beside_daemon().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "no app beside the daemon: no client may decide");
            PathBuf::new()
        }),
    };
    let ctx = Arc::new(Ctx {
        review_checks: Arc::new(tokio::sync::Semaphore::new(2)),
        agents: parts
            .as_ref()
            .and_then(|p| p.agents.as_ref())
            .map(|a| a.commands.clone()),
        registry: registry.clone(),
        supervisor: supervisor.clone(),
        store: store.clone(),
        status_board: board,
        topics,
        executor: executor.clone(),
        changes: changes_for_api,
        payloads: crate::payload::Payloads::new(links.clone()),
        dev: tuning_dev,
        timer,
        info: Info {
            started_at: started_at.into(),
            data_dir,
            socket: socket.clone(),
            port: addr.port(),
        },
    });
    let api = ApiServer::serve(
        api_socket,
        ctx,
        ApiConfig {
            app,
            limits: tuning.limits,
            call_grace: tuning.call_grace,
        },
    );
    Ok(Assembled {
        api,
        ingest,
        topics_stop,
        topics_task,
        registry,
        executor,
        addr,
    })
}

fn check_private_file(path: &Path, me: u32) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is a symlink", path.display()),
                ));
            }
            if !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a file", path.display()),
                ));
            }
            check_owned_uid(meta.uid(), me, path)?;
            Ok(true)
        }
    }
}

/// The database and its -wal and -shm are the person's alone (0600), whatever the folder's
/// mode: made so before SQLite opens it, which gives the -wal and -shm the database's mode.
/// Symlinks and foreign-owned files are refused; those of an earlier build are narrowed.
fn private_database(database: &Path) -> io::Result<()> {
    let me = api::peer::my_uid();
    check_private_file(database, me)?;
    drop(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(database)?,
    );
    for suffix in ["", "-wal", "-shm"] {
        let mut name = database.as_os_str().to_owned();
        name.push(suffix);
        let path = Path::new(&name);
        if check_private_file(path, me)? {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

fn bind_error(e: BindError) -> StartError {
    match e {
        BindError::NotLoopback(_) => StartError::Config(e.to_string()),
        BindError::Io(_, ref io) if io.kind() == io::ErrorKind::AddrInUse => {
            StartError::PortTaken(e.to_string())
        }
        BindError::Io(..) => StartError::Other(e.to_string()),
    }
}

fn lock_path(socket: &Path) -> PathBuf {
    let mut name = socket.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn socket_error(e: SocketError) -> StartError {
    match e {
        SocketError::AlreadyRunning(_) => StartError::AlreadyRunning(e.to_string()),
        SocketError::Folder { .. } | SocketError::NotASocket(_) => {
            StartError::Config(e.to_string())
        }
        SocketError::Io(..) => StartError::Other(e.to_string()),
    }
}

/// What is stopped last, in this order: the executor's calls, the bridges, Links' tasks, then
/// the store.
struct Parts {
    store: StoreHandle,
    store_thread: StoreThread,
    supervisor: Option<Arc<Supervisor>>,
    links: Option<Arc<Links>>,
    executor: Option<Arc<Executor>>,
    agents: Option<crate::agents::Agents>,
}

impl Parts {
    async fn close(self) {
        if let Some(agents) = self.agents {
            agents.close().await;
        }
        if let Some(executor) = &self.executor {
            executor.shutdown().await;
        }
        drop(self.executor);
        if let Some(supervisor) = &self.supervisor {
            supervisor.shutdown().await;
        }
        if let Some(links) = &self.links {
            links.shutdown().await;
        }
        drop(self.links);
        drop(self.supervisor);
        drop(self.store);
        let thread = self.store_thread;
        let join = tokio::task::spawn_blocking(move || thread.join());
        if tokio::time::timeout(STORE_CLOSE, join).await.is_err() {
            tracing::error!("the store didn't close in time: a part still holds it");
        }
    }
}

/// The daemon, running.
pub struct Running {
    api: ApiServer,
    ingest: IngestServer,
    topics_stop: watch::Sender<bool>,
    topics_task: JoinHandle<()>,
    registry: Arc<Registry>,
    executor: Arc<Executor>,
    parts: Parts,
    addr: SocketAddr,
    socket: PathBuf,
    /// Released when the process, or this, ends.
    _locks: [Lock; 2],
}

impl Running {
    /// Where bridges push.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    pub fn store(&self) -> &StoreHandle {
        &self.parts.store
    }

    /// What carries out core's decisions: approvals and the rest go through it.
    pub fn executor(&self) -> &Arc<Executor> {
        &self.executor
    }

    /// The local Coder's host while it runs. Its intake (M8d) offers it a recorded failure;
    /// private tests offer one directly.
    pub fn coder(&self) -> Option<&armageddon_agents::host::coder::CoderHost> {
        self.parts.agents.as_ref()?.commands.coder.as_ref()
    }

    /// Live triage collector timing updates while the agent host runs.
    pub fn triage_timing(
        &self,
    ) -> Option<watch::Receiver<armageddon_agents::triage::CollectorTiming>> {
        Some(self.parts.agents.as_ref()?.commands.settings.timing())
    }

    /// A command bridge's process id while it runs: a diagnostic, off the wire.
    pub fn bridge_pid(&self, id: &armageddon_proto::BridgeId) -> Option<u32> {
        self.registry.bridge_pid(id)
    }

    pub async fn stop(self) {
        let Self {
            api,
            ingest,
            topics_stop,
            topics_task,
            registry,
            executor,
            parts,
            _locks,
            ..
        } = self;
        if let Some(agents) = &parts.agents {
            agents.stop();
        }
        api.shutdown().await;
        ingest.shutdown().await;
        topics_stop.send_replace(true);
        let _ = topics_task.await;
        drop(registry);
        drop(executor);
        // The agents' host closes first, while the executor, links and store are still open.
        // That keeps a stop from losing an investigation: one whose search has settled writes
        // its report and card then, and a begun one is left as it stands for the next start.
        parts.close().await;
        tracing::info!("the daemon has stopped");
        drop(_locks);
    }
}

/// A fork before exec can keep both open file descriptions alive past shutdown.
/// Duplicate them here so the test doesn't depend on the timing of a spawn.
#[tokio::test]
async fn daemon_locks_exclude_peers_until_stop_even_with_duplicate_descriptors()
-> Result<(), Box<dyn std::error::Error>> {
    use armageddon_core::secrets::MemorySecrets;

    let dir = tempfile::tempdir()?;
    let config = |data: &str, socket: &str| Config {
        data_dir: dir.path().join(data),
        socket: dir.path().join("run").join(socket),
        listen: ([127, 0, 0, 1], 0).into(),
        secrets: Arc::new(MemorySecrets::new()),
        timer: Arc::new(crate::timer::SystemTimer),
        app_path: None,
        tuning: Tuning::default(),
    };
    let running = Daemon::start(config("data", "api.sock")).await?;
    let [socket, data] = &running._locks;
    let inherited = [socket.0.try_clone()?, data.0.try_clone()?];
    for peer in [config("data", "other.sock"), config("other", "api.sock")] {
        assert!(matches!(
            Daemon::start(peer).await,
            Err(StartError::AlreadyRunning(_))
        ));
    }
    running.stop().await;

    let next = Daemon::start(config("data", "api.sock")).await?;
    drop(inherited);
    next.stop().await;
    Ok(())
}

#[test]
fn check_owned_uid_refuses_foreign_account() {
    let me = api::peer::my_uid();
    assert!(check_owned_uid(me, me, Path::new("/tmp/x")).is_ok());
    let err = check_owned_uid(me.wrapping_add(1), me, Path::new("/tmp/x")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
}
