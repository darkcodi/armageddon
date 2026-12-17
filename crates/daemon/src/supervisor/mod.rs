//! The supervisor for command-mode bridges (SPEC §7.2): starts each bridge's
//! program, keeps its log, restarts it with backoff, and stops it with its children.
//!
//! The bridge registry ([`crate::registry`]) drives it through [`Supervisor`]: start, stop,
//! restart, remove, status and the log. Each bridge's [`RunState`] is also a `watch` channel,
//! and one of the facts `armageddon_core::bridge_state` makes SPEC §7.4's states from.
//!
//! The log holds the bridge's lines, each with its level, and the supervisor's own as typed
//! events the app words (local_api's `DaemonEvent`): started, stopping and why, killed, exited
//! and how long it ran, a restart scheduled, a spawn that failed with the OS's words.

use crate::dispatch::Lifetime;

mod group;
mod leftovers;
mod log;
mod read;
mod record;
mod run;
mod started;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::bridge_run::env::is_reserved;
use armageddon_core::bridge_run::log::LogLine;
use armageddon_core::clock::Clock;
use armageddon_core::secrets::SecretValue;
use armageddon_core::token::{Token, mask_all};
use armageddon_proto::local_api::bridges::{DaemonEvent, Exit, StopReason};
use jiff::Timestamp;
use tokio::sync::watch;

use crate::changes::Changes;
use log::Log;
pub use log::LogSubscription;

/// A bridge's id, SPEC §6.3: `[a-z0-9][a-z0-9-]{0,39}`. It names the bridge's state
/// folder, and the grammar keeps it from ever being `..` or holding a `/`.
pub use armageddon_proto::BridgeId;

/// How a bridge is started, as registered (SPEC §7.1).
#[derive(Clone)]
pub struct BridgeCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Extra variables, secret ones among them. None may be named `ARMAGEDDON_*`.
    pub env: Vec<(String, String)>,
    /// The working folder; the bridge's state folder if `None`.
    pub cwd: Option<PathBuf>,
}

/// The variables' names only: some values are secrets from the keyring.
impl std::fmt::Debug for BridgeCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.env.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("BridgeCommand")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env", &names)
            .field("cwd", &self.cwd)
            .finish()
    }
}

/// Everything needed to start one bridge.
#[derive(Debug, Clone)]
pub struct Launch {
    pub id: BridgeId,
    pub command: BridgeCommand,
    pub token: Token,
    /// The values of `command`'s secret variables: masked in its log as its token is.
    pub secrets: Vec<SecretValue>,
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
    /// Where each running bridge's process group is recorded (`…/armageddon/run/groups`), for
    /// [`Supervisor::end_leftovers`].
    pub records: PathBuf,
    /// What bridges inherit of the daemon's environment:
    /// `armageddon_core::bridge_run::env::inherited(std::env::vars())`.
    pub inherited_env: Vec<(String, String)>,
    pub timing: Timing,
    pub clock: Arc<dyn Clock>,
    /// Told of every change of a bridge's [`RunState`].
    pub changes: Arc<Changes>,
}

/// Where a bridge's process stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    /// Asked to start; its process is about to be spawned.
    Starting {
        since: Timestamp,
    },
    Running {
        pid: u32,
        since: Timestamp,
    },
    /// Its process ended unasked. It starts again at `restart_at`; with `None` (exit 78, a
    /// failed spawn) it waits until it is started again on purpose.
    Exited {
        exit: Exit,
        started_at: Timestamp,
        ended_at: Timestamp,
        restart_at: Option<Timestamp>,
    },
    Stopping,
    Stopped,
}

/// The exit code that means "cannot run in this environment" (SPEC §7.2).
pub const EX_CONFIG: i32 = 78;

/// The exit code that means "another copy holds my state folder" (SPEC §7.2). It restarts
/// after the backoff, as any exit.
pub const EX_TEMPFAIL: i32 = 75;

/// How many lines of the log an exited bridge's status carries (local_api's `last_lines`).
pub const LAST_LINES: usize = 20;

#[derive(Debug)]
pub enum SupervisorError {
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
    launch: Weak<Launch>,
    process: Arc<Mutex<Option<Lifetime>>>,
    state: watch::Receiver<RunState>,
    stop: watch::Sender<Option<StopReason>>,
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
    /// Each bridge's log, from its first run or its first subscriber, until it is removed.
    logs: Mutex<HashMap<BridgeId, Arc<Mutex<Log>>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Supervisor {
    pub fn new(cfg: SupervisorConfig) -> Self {
        Self {
            cfg: Arc::new(cfg),
            bridges: Mutex::new(HashMap::new()),
            logs: Mutex::new(HashMap::new()),
        }
    }

    /// The bridge's log, made if it has none yet.
    fn log_of(&self, id: &BridgeId) -> Arc<Mutex<Log>> {
        lock(&self.logs).entry(id.clone()).or_default().clone()
    }

    /// Writes the daemon's own line into a bridge's log, a URL bridge's too: what `bridges.log`
    /// and the `bridge_log:<id>` topic read.
    ///
    /// Every daemon line written here is masked, as the ring's doc promises: its free text,
    /// which can quote a bridge, goes through [`masked_line`](crate::log::masked_line), so it
    /// is cleaned, masked and kept within its 300 characters whoever made the event.
    pub fn log_event(&self, id: &BridgeId, event: DaemonEvent) {
        let event = match event {
            DaemonEvent::Anomaly { key, what } => DaemonEvent::Anomaly {
                key,
                what: crate::log::masked_line(&what),
            },
            DaemonEvent::SettingsSecretDropped { fields, more } => {
                let named = |field: &String| {
                    use armageddon_proto::limits::MAX_LABEL_CHARS;
                    use armageddon_proto::text::cleaned;
                    cleaned(&mask_all(&cleaned(field, MAX_LABEL_CHARS)), MAX_LABEL_CHARS)
                };
                DaemonEvent::SettingsSecretDropped {
                    fields: fields
                        .iter()
                        .take(armageddon_proto::text::MAX_NAMED)
                        .map(named)
                        .collect(),
                    more,
                }
            }
            DaemonEvent::SpawnFailed { failure, os_error } => DaemonEvent::SpawnFailed {
                failure,
                os_error: mask_all(&os_error).into_owned(),
            },
            event @ (DaemonEvent::Started
            | DaemonEvent::Stopping { .. }
            | DaemonEvent::Killed { .. }
            | DaemonEvent::Exited { .. }
            | DaemonEvent::RestartScheduled { .. }
            | DaemonEvent::LeftoverEnded { .. }
            | DaemonEvent::StateDirHeld { .. }) => event,
        };
        let at = self.cfg.clock.now();
        lock(&self.log_of(id)).push_event(at, event);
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
            Some(e) if !e.ended() && e.stop.borrow().is_some() => {
                return Err(SupervisorError::Stopping(launch.id));
            }
            Some(e) if !e.ended() => return Err(SupervisorError::AlreadyRunning(launch.id)),
            _ => self.log_of(&launch.id),
        };
        let (state_tx, state_rx) = watch::channel(RunState::Starting {
            since: self.cfg.clock.now(),
        });
        let (stop_tx, stop_rx) = watch::channel(None);
        let (done_tx, done_rx) = watch::channel(false);
        let id = launch.id.clone();
        let launch = Arc::new(launch);
        let process = Arc::new(Mutex::new(Some(Lifetime::new())));
        // The bridge's runs are tracked by `done`, not by the handle.
        drop(tokio::spawn(run::bridge(run::Run {
            process: process.clone(),
            cfg: self.cfg.clone(),
            launch: launch.clone(),
            state_dir,
            log,
            state: state_tx,
            stop: stop_rx,
            _done: run::Done(done_tx),
        })));
        bridges.insert(
            id.clone(),
            Entry {
                launch: Arc::downgrade(&launch),
                process,
                state: state_rx.clone(),
                stop: stop_tx,
                done: done_rx,
            },
        );
        drop(bridges);
        self.cfg.changes.bridge(&id);
        Ok(state_rx)
    }

    /// Stops a bridge and its children, for `reason`: SIGTERM, then SIGKILL after the grace
    /// period. Returns once its run has ended. Stopping a stopped bridge is fine, and
    /// several stops of one bridge all wait for the same end; the first one's reason is the
    /// one logged. Dropping this future midway leaves the stop going; the bridge counts as
    /// running until it ends.
    pub async fn stop(&self, id: &BridgeId, reason: StopReason) -> Result<(), SupervisorError> {
        let mut done = {
            let bridges = lock(&self.bridges);
            let entry = bridges
                .get(id)
                .ok_or_else(|| SupervisorError::Unknown(id.clone()))?;
            if let Some(run) = lock(&entry.process).take() {
                run.retire();
            }
            entry.stop.send_if_modified(|asked| {
                let first = asked.is_none();
                if first {
                    *asked = Some(reason);
                }
                first
            });
            entry.done.clone()
        };
        // An error means the guard is gone, which also means the run has ended.
        let _ = done.wait_for(|ended| *ended).await;
        Ok(())
    }

    /// Stops a bridge, for `reason`, and starts it again, with a new token or command if they
    /// changed. The restart schedule starts over.
    pub async fn restart(
        &self,
        launch: Launch,
        reason: StopReason,
    ) -> Result<watch::Receiver<RunState>, SupervisorError> {
        match self.stop(&launch.id, reason).await {
            Ok(()) | Err(SupervisorError::Unknown(_)) => {}
            Err(e) => return Err(e),
        }
        self.start(launch)
    }

    /// Stops a bridge and forgets it, log included. If it is started again while
    /// this waits, that run is stopped too.
    pub async fn remove(&self, id: &BridgeId) {
        loop {
            if self.stop(id, StopReason::Removed).await.is_err() {
                return; // unknown: nothing to remove
            }
            let mut bridges = lock(&self.bridges);
            if bridges.get(id).is_none_or(Entry::ended) {
                bridges.remove(id);
                // Its log's subscribers see their topic end.
                lock(&self.logs).remove(id);
                drop(bridges);
                self.cfg.changes.bridge(id);
                return;
            }
        }
    }

    pub fn status(&self, id: &BridgeId) -> Option<RunState> {
        lock(&self.bridges)
            .get(id)
            .map(|e| e.state.borrow().clone())
    }

    /// Compare decoded fields against current launch values without reading
    /// the keyring or keeping a credential cache. Drop the supervisor lock
    /// before scanning. Short values match a whole field or a delimited
    /// literal, never a common character inside an unrelated word.
    pub(crate) fn live_secret_check(&self) -> impl Fn(&str) -> bool + use<> {
        let runs: Vec<_> = lock(&self.bridges)
            .values()
            .filter(|entry| !entry.ended())
            .filter_map(|entry| entry.launch.upgrade())
            .filter(|launch| !launch.secrets.is_empty())
            .collect();
        move |field| {
            runs.iter().any(|launch| {
                launch.secrets.iter().any(|value| {
                    let secret = value.expose();
                    match secret.len() {
                        0 => false,
                        1..8 => field.match_indices(secret).any(|(at, _)| {
                            let word = |c: char| c.is_alphanumeric() || c == '_';
                            !field.get(..at).is_some_and(|s| s.ends_with(word))
                                && !field
                                    .get(at + secret.len()..)
                                    .is_some_and(|s| s.starts_with(word))
                        }),
                        _ => field.contains(secret),
                    }
                })
            })
        }
    }

    /// Identity of the current spawn attempt. The child can say hello
    /// before its pid has been recorded. An automatic restart has a new
    /// lifetime even with the same pid and clock reading.
    pub(crate) fn process(&self, id: &BridgeId) -> Option<Lifetime> {
        let bridges = lock(&self.bridges);
        let entry = bridges.get(id)?;
        lock(&entry.process).clone()
    }

    pub(crate) fn retire_process(&self, id: &BridgeId) {
        if let Some(entry) = lock(&self.bridges).get(id)
            && let Some(run) = lock(&entry.process).take()
        {
            run.retire();
        }
    }

    /// The bridge's state as a channel that changes with it.
    pub fn watch(&self, id: &BridgeId) -> Option<watch::Receiver<RunState>> {
        lock(&self.bridges).get(id).map(|e| e.state.clone())
    }

    /// The newest `n` log lines, oldest first.
    pub fn tail(&self, id: &BridgeId, n: usize) -> Vec<LogLine> {
        let log = lock(&self.logs).get(id).cloned();
        log.map(|l| lock(&l).ring().tail(n)).unwrap_or_default()
    }

    /// Up to `limit` log lines after `after_seq`, oldest first (`0`: from the oldest
    /// kept).
    pub fn log_since(&self, id: &BridgeId, after_seq: u64, limit: usize) -> Vec<LogLine> {
        let log = lock(&self.logs).get(id).cloned();
        log.map(|l| lock(&l).ring().since(after_seq, limit))
            .unwrap_or_default()
    }

    /// Up to `limit` of the newest lines before `before` (`None`: the newest), oldest first, and
    /// whether older ones are kept.
    pub fn log_before(
        &self,
        id: &BridgeId,
        before: Option<u64>,
        limit: usize,
    ) -> (Vec<LogLine>, bool) {
        let log = lock(&self.logs).get(id).cloned();
        log.map(|l| lock(&l).ring().before(before, limit))
            .unwrap_or_default()
    }

    /// The `seq` of the bridge's newest log line, kept or not; 0 before its first.
    pub fn log_seq(&self, id: &BridgeId) -> u64 {
        let log = lock(&self.logs).get(id).cloned();
        log.map_or(0, |l| lock(&l).ring().last_seq())
    }

    /// The newest `n` lines of the bridge's log and every line after them, for its
    /// `bridge_log:<id>` topic. A bridge that hasn't run yet has an empty log, which its first
    /// run writes to.
    pub fn subscribe_log(&self, id: &BridgeId, n: usize, capacity: usize) -> LogSubscription {
        let log = self.log_of(id);
        lock(&log).subscribe(n, capacity)
    }

    /// Stops every bridge, all at once.
    pub async fn shutdown(&self) {
        let runs: Vec<watch::Receiver<bool>> = {
            let bridges = lock(&self.bridges);
            bridges
                .values()
                .map(|e| {
                    e.stop.send_if_modified(|asked| {
                        let first = asked.is_none();
                        if first {
                            *asked = Some(StopReason::Shutdown);
                        }
                        first
                    });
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
/// to 0700. A symlink in its place is refused: the bridge would write wherever it
/// points, and the chmod would land on its target.
fn make_state_dir(dir: &Path) -> io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(dir)
        && !meta.is_dir()
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is not a folder", dir.display()),
        ));
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}
