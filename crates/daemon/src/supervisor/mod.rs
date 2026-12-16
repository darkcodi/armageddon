//! The supervisor for command-mode bridges (SPEC §7.2): starts each bridge's
//! program, keeps its log, restarts it with backoff, and stops it with its children.
//!
//! The bridge registry (M2-bridges) drives it through [`Supervisor`]: start, stop,
//! restart, remove, status and the log. Each bridge's [`RunState`] is also a
//! `watch` channel, which the registry turns into SPEC §7.4's states: `Running`
//! without a hello yet is `starting`; `BackingOff` and `ConfigError` are `exited`.

mod group;
mod read;
mod run;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::bridge_run::env::is_reserved;
use armageddon_core::bridge_run::log::{LogLine, LogRing};
use armageddon_core::clock::Clock;
use armageddon_core::token::Token;
use jiff::Timestamp;
use tokio::sync::watch;

/// A bridge's id, SPEC §6.3: `[a-z0-9][a-z0-9-]{0,39}`. It names the bridge's state
/// folder, so the grammar also keeps it from ever being `..` or holding a `/`.
// TODO(M2-bridges): use M1-proto's BridgeId once it lands.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BridgeId(String);

impl BridgeId {
    pub fn parse(s: &str) -> Result<Self, SupervisorError> {
        let mut chars = s.chars();
        let first_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if first_ok && rest_ok && s.len() <= 40 {
            Ok(Self(s.to_owned()))
        } else {
            Err(SupervisorError::BadId(s.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BridgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a bridge is started, as registered (SPEC §7.1).
#[derive(Debug, Clone)]
pub struct BridgeCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Extra variables. None may be named `ARMAGEDDON_*`.
    pub env: Vec<(String, String)>,
    /// The working folder; the bridge's state folder if `None`.
    pub cwd: Option<PathBuf>,
}

/// Everything needed to start one bridge.
#[derive(Debug, Clone)]
pub struct Launch {
    pub id: BridgeId,
    pub command: BridgeCommand,
    pub token: Token,
}

/// Grace periods and the restart schedule: SPEC §7.2's by default, shorter in tests.
#[derive(Debug, Clone)]
pub struct Timing {
    /// From SIGTERM to SIGKILL.
    pub grace: Duration,
    pub backoff: Backoff,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(10),
            backoff: Backoff::default(),
        }
    }
}

pub struct SupervisorConfig {
    /// `ARMAGEDDON_URL`, e.g. `http://127.0.0.1:47821`.
    pub daemon_url: String,
    /// The folder holding each bridge's state folder (`…/armageddon/bridges`).
    pub state_root: PathBuf,
    /// What bridges inherit of the daemon's environment:
    /// `armageddon_core::bridge_run::env::inherited(std::env::vars())`.
    pub inherited_env: Vec<(String, String)>,
    pub timing: Timing,
    pub clock: Arc<dyn Clock>,
}

/// Where a bridge's process stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    /// Just started on purpose; its process is about to be spawned. SPEC §7.4's
    /// `starting`, as is `Running` before a hello.
    Starting,
    Running {
        pid: u32,
        since: Timestamp,
    },
    /// It exited unasked, and will be started again at `next_try_at`.
    BackingOff {
        exit: ExitKind,
        delay: Duration,
        next_try_at: Timestamp,
    },
    Stopping,
    Stopped,
    /// It exited with 78 (`EX_CONFIG`) and won't be restarted until it's started
    /// again on purpose. `last_lines` is the end of its log.
    ConfigError {
        last_lines: Vec<LogLine>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitKind {
    Code(i32),
    Signal(i32),
    SpawnFailed(String),
}

impl fmt::Display for ExitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(c) => write!(f, "exited with code {c}"),
            Self::Signal(s) => write!(f, "killed by signal {s}"),
            Self::SpawnFailed(e) => write!(f, "couldn't start: {e}"),
        }
    }
}

/// The exit code that means "cannot run in this environment" (SPEC §7.2).
pub const EX_CONFIG: i32 = 78;

/// How many lines of the log `ConfigError` carries.
pub const LAST_LINES: usize = 20;

#[derive(Debug)]
pub enum SupervisorError {
    BadId(String),
    ReservedVariable(String),
    AlreadyRunning(BridgeId),
    /// A stop is under way: start it again once [`Supervisor::stop`] has returned.
    Stopping(BridgeId),
    Unknown(BridgeId),
    StateDir(io::Error),
}

impl fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadId(id) => write!(f, "not a bridge id: {id:?}"),
            Self::ReservedVariable(name) => write!(f, "{name} is set by the daemon"),
            Self::AlreadyRunning(id) => write!(f, "bridge {id} is already running"),
            Self::Stopping(id) => write!(f, "bridge {id} is still stopping"),
            Self::Unknown(id) => write!(f, "no bridge {id}"),
            Self::StateDir(e) => write!(f, "couldn't make the bridge's state folder: {e}"),
        }
    }
}

impl std::error::Error for SupervisorError {}

/// One bridge. Its run task lives until `done` turns true: the task's drop guard
/// sets it, whether the task returns, panics or is aborted. Until then the bridge
/// counts as running, however its stop is going, so a bridge never has two runs.
struct Entry {
    log: Arc<Mutex<LogRing>>,
    state: watch::Receiver<RunState>,
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
}

impl Entry {
    fn ended(&self) -> bool {
        *self.done.borrow()
    }
}

/// Runs the command-mode bridges. Cheap to share behind an `Arc`.
pub struct Supervisor {
    cfg: Arc<SupervisorConfig>,
    bridges: Mutex<HashMap<BridgeId, Entry>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Supervisor {
    pub fn new(cfg: SupervisorConfig) -> Self {
        Self {
            cfg: Arc::new(cfg),
            bridges: Mutex::new(HashMap::new()),
        }
    }

    /// Starts a bridge that isn't running. Its log carries on from any earlier run.
    pub fn start(&self, launch: Launch) -> Result<watch::Receiver<RunState>, SupervisorError> {
        if let Some((name, _)) = launch.command.env.iter().find(|(k, _)| is_reserved(k)) {
            return Err(SupervisorError::ReservedVariable(name.clone()));
        }
        let state_dir = self.cfg.state_root.join(launch.id.as_str());
        make_state_dir(&state_dir).map_err(SupervisorError::StateDir)?;

        let mut bridges = lock(&self.bridges);
        let log = match bridges.get(&launch.id) {
            Some(e) if !e.ended() && *e.stop.borrow() => {
                return Err(SupervisorError::Stopping(launch.id));
            }
            Some(e) if !e.ended() => return Err(SupervisorError::AlreadyRunning(launch.id)),
            Some(e) => e.log.clone(),
            None => Arc::new(Mutex::new(LogRing::default())),
        };
        let (state_tx, state_rx) = watch::channel(RunState::Starting);
        let (stop_tx, stop_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);
        let id = launch.id.clone();
        // The bridge's runs are tracked by `done`, not by the handle.
        drop(tokio::spawn(run::bridge(run::Run {
            cfg: self.cfg.clone(),
            launch,
            state_dir,
            log: log.clone(),
            state: state_tx,
            stop: stop_rx,
            _done: run::Done(done_tx),
        })));
        bridges.insert(
            id,
            Entry {
                log,
                state: state_rx.clone(),
                stop: stop_tx,
                done: done_rx,
            },
        );
        Ok(state_rx)
    }

    /// Stops a bridge and its children: SIGTERM, then SIGKILL after the grace
    /// period. Returns once its run has ended. Stopping a stopped bridge is fine, and
    /// several stops of one bridge all wait for the same end. Dropping this future
    /// midway leaves the stop going; the bridge counts as running until it ends.
    pub async fn stop(&self, id: &BridgeId) -> Result<(), SupervisorError> {
        let mut done = {
            let bridges = lock(&self.bridges);
            let entry = bridges
                .get(id)
                .ok_or_else(|| SupervisorError::Unknown(id.clone()))?;
            let _ = entry.stop.send(true);
            entry.done.clone()
        };
        // An error means the guard is gone, which also means the run has ended.
        let _ = done.wait_for(|ended| *ended).await;
        Ok(())
    }

    /// Stops a bridge and starts it again, with a new token or command if they
    /// changed. The restart schedule starts over.
    pub async fn restart(
        &self,
        launch: Launch,
    ) -> Result<watch::Receiver<RunState>, SupervisorError> {
        match self.stop(&launch.id).await {
            Ok(()) | Err(SupervisorError::Unknown(_)) => {}
            Err(e) => return Err(e),
        }
        self.start(launch)
    }

    /// Stops a bridge and forgets it, log included. If it is started again while
    /// this waits, that run is stopped too.
    pub async fn remove(&self, id: &BridgeId) {
        loop {
            if self.stop(id).await.is_err() {
                return; // unknown: nothing to remove
            }
            let mut bridges = lock(&self.bridges);
            if bridges.get(id).is_none_or(Entry::ended) {
                bridges.remove(id);
                return;
            }
        }
    }

    pub fn status(&self, id: &BridgeId) -> Option<RunState> {
        lock(&self.bridges)
            .get(id)
            .map(|e| e.state.borrow().clone())
    }

    /// The bridge's state as a channel that changes with it.
    pub fn watch(&self, id: &BridgeId) -> Option<watch::Receiver<RunState>> {
        lock(&self.bridges).get(id).map(|e| e.state.clone())
    }

    /// Up to `limit` log lines after `after_seq`, oldest first (`0`: from the oldest
    /// kept).
    pub fn log_since(&self, id: &BridgeId, after_seq: u64, limit: usize) -> Vec<LogLine> {
        let log = lock(&self.bridges).get(id).map(|e| e.log.clone());
        log.map(|l| lock(&l).since(after_seq, limit))
            .unwrap_or_default()
    }

    /// Stops every bridge, all at once.
    pub async fn shutdown(&self) {
        let runs: Vec<watch::Receiver<bool>> = {
            let bridges = lock(&self.bridges);
            bridges
                .values()
                .map(|e| {
                    let _ = e.stop.send(true);
                    e.done.clone()
                })
                .collect()
        };
        for mut done in runs {
            let _ = done.wait_for(|ended| *ended).await;
        }
    }
}

/// Creates the bridge's state folder with mode 0700, and puts an existing one back
/// to 0700.
fn make_state_dir(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}
