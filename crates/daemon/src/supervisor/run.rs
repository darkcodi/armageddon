//! One bridge's life: start, read its streams, wait for it to exit, then restart it
//! after the backoff, stop it, or wait for the person after exit 78 or a failed spawn.

use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::bridge_run::log::{DaemonEvent, Masked, Stream};
use armageddon_core::secrets::SecretValue;
use armageddon_proto::local_api::bridges::{Exit, SpawnFailure, StopReason};
use jiff::SignedDuration;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::record::{self, Record};
use super::{EX_CONFIG, EX_TEMPFAIL, Launch, RunState, SupervisorConfig, group, read, started};

/// How long the readers may take to finish once the bridge's group is gone. Only a
/// child that left the group (setsid) can hold a stream open past it.
const READERS_GRACE: Duration = Duration::from_secs(1);

pub struct Run {
    pub process: Arc<Mutex<Option<super::Lifetime>>>,
    pub cfg: Arc<SupervisorConfig>,
    pub launch: Arc<Launch>,
    pub state_dir: PathBuf,
    pub log: Arc<Mutex<super::log::Log>>,
    pub state: watch::Sender<RunState>,
    /// Set once, with why, when the bridge is to stop.
    pub stop: watch::Receiver<Option<StopReason>>,
    /// Never read: held so that it drops with the run, however the run ends.
    pub _done: Done,
}

/// Says the run has ended when dropped: on return, on a panic, or on an abort.
pub struct Done(pub watch::Sender<bool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.retire_process();
    }
}

impl Run {
    fn retire_process(&self) {
        if let Some(run) = super::lock(&self.process).as_ref() {
            run.retire();
        }
    }

    /// Moves the bridge to `state`, and tells the local API.
    fn set_state(&self, state: RunState) {
        self.state.send_replace(state);
        self.cfg.changes.bridge(&self.launch.id);
    }

    fn event(&self, event: DaemonEvent) {
        self.event_at(self.cfg.clock.now(), event);
    }

    fn event_at(&self, at: jiff::Timestamp, event: DaemonEvent) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_event(at, event);
    }

    fn command(&self) -> Command {
        let l = &self.launch;
        let mut cmd = Command::new(&l.command.program);
        cmd.args(&l.command.args)
            .env_clear()
            .envs(self.cfg.inherited_env.iter().map(|(k, v)| (k, v)))
            .envs(l.command.env.iter().map(|(k, v)| (k, v)))
            .env("ARMAGEDDON_URL", &self.cfg.daemon_url)
            .env("ARMAGEDDON_BRIDGE_ID", l.id.as_str())
            .env("ARMAGEDDON_TOKEN", l.token.expose())
            .env("ARMAGEDDON_PROTOCOL", "1")
            .env("ARMAGEDDON_STATE_DIR", &self.state_dir)
            .current_dir(l.command.cwd.as_ref().unwrap_or(&self.state_dir))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(false);
        cmd
    }

    fn readers(&self, child: &mut Child) -> Vec<JoinHandle<()>> {
        let masked = Masked::new(
            Some(self.launch.token.expose()),
            self.launch.secrets.iter().map(SecretValue::expose),
        );
        let mut out = Vec::new();
        if let Some(s) = child.stdout.take() {
            out.push(tokio::spawn(read::lines(
                s,
                Stream::Stdout,
                masked.clone(),
                self.log.clone(),
                self.cfg.clock.clone(),
            )));
        }
        if let Some(s) = child.stderr.take() {
            out.push(tokio::spawn(read::lines(
                s,
                Stream::Stderr,
                masked,
                self.log.clone(),
                self.cfg.clock.clone(),
            )));
        }
        out
    }

    /// Records the bridge's process group, for the next run of the daemon should this one be
    /// killed (SPEC §7.2), on a blocking thread: the write is synced. Without a record, the
    /// bridge's lock on its folder is the backstop.
    async fn record(&self, pid: u32) {
        let dir = self.cfg.records.clone();
        let bridge = self.launch.id.clone();
        let written = tokio::task::spawn_blocking(move || {
            let start = started::start_time(pid)?;
            let boot = started::boot_id()?;
            record::write(
                &dir,
                &Record {
                    bridge,
                    pid,
                    start,
                    boot,
                },
            )
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        if let Err(e) = written {
            tracing::warn!(bridge = %self.launch.id, pid, error = %e,
                "the bridge's process couldn't be recorded: a daemon killed now would leave it");
        }
    }

    /// Its process is reaped and its group cleared: nothing of it is left to end.
    fn unrecord(&self) {
        if let Err(e) = record::remove(&self.cfg.records, &self.launch.id) {
            tracing::warn!(bridge = %self.launch.id, error = %e,
                "the bridge's process record couldn't be removed");
        }
    }

    fn stop_asked(&self) -> bool {
        self.stop.borrow().is_some()
    }

    fn stop_reason(&self) -> StopReason {
        self.stop.borrow().unwrap_or(StopReason::Shutdown)
    }
}

/// Waits for the readers to finish, so a bridge's last lines are in the log before
/// its exit is noted.
async fn finish(readers: Vec<JoinHandle<()>>) {
    for r in readers {
        let abort = r.abort_handle();
        if tokio::time::timeout(READERS_GRACE, r).await.is_err() {
            abort.abort();
        }
    }
}

fn exit_of(status: &ExitStatus) -> Exit {
    match (status.code(), status.signal()) {
        (Some(code), _) => Exit::Code { code },
        (None, Some(signal)) => Exit::Signal { signal },
        (None, None) => Exit::Code { code: -1 },
    }
}

/// What a failed spawn is, by the OS's error.
fn spawn_failure(error: &std::io::Error) -> SpawnFailure {
    match error.kind() {
        std::io::ErrorKind::NotFound => SpawnFailure::NotFound,
        std::io::ErrorKind::PermissionDenied => SpawnFailure::PermissionDenied,
        _ => SpawnFailure::Other,
    }
}

/// The pid the bridge's lock on its state folder names (SPEC §7.2): its first bytes, trimmed.
/// The file is the bridge's, so it is read as anything else it writes: bounded, never following
/// symlinks and never blocking on a bridge-planted FIFO.
fn holder(state_dir: &std::path::Path) -> Option<u32> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state_dir.join("lock"))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(32).read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

fn ran_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// How one process of the bridge ended.
enum End {
    /// It exited unasked.
    Exited(Exit),
    /// It never started; it waits for the person (local_api's `restart_at: None`).
    SpawnFailed(SpawnFailure),
    /// It was stopped.
    Stopped,
}

pub async fn bridge(mut run: Run) {
    let mut backoff: Backoff = run.cfg.timing.backoff.clone();
    let grace = run.cfg.timing.grace;
    loop {
        if run.stop_asked() {
            break;
        }
        let started = Instant::now();
        let started_at = run.cfg.clock.now();
        let end = match run.command().spawn() {
            Err(e) => {
                let failure = spawn_failure(&e);
                run.event(DaemonEvent::SpawnFailed {
                    failure,
                    os_error: e.to_string(),
                });
                End::SpawnFailed(failure)
            }
            // No pid means already reaped, which can't happen before it's waited on.
            Ok(child) if child.id().is_none() => {
                run.event(DaemonEvent::SpawnFailed {
                    failure: SpawnFailure::Other,
                    os_error: "the process had no id".to_owned(),
                });
                End::SpawnFailed(SpawnFailure::Other)
            }
            Ok(mut child) => {
                let pid = child.id().unwrap_or_default();
                run.record(pid).await;
                run.set_state(RunState::Running {
                    pid,
                    since: started_at,
                });
                run.event(DaemonEvent::Started);
                let readers = run.readers(&mut child);

                let exited = tokio::select! {
                    status = child.wait() => Some(status),
                    _ = run.stop.wait_for(Option::is_some) => None,
                };
                run.retire_process();
                match exited {
                    None => {
                        run.set_state(RunState::Stopping);
                        run.event(DaemonEvent::Stopping {
                            reason: run.stop_reason(),
                        });
                        let (status, killed) = group::terminate(pid, &mut child, grace).await;
                        run.unrecord();
                        if killed {
                            run.event(DaemonEvent::Killed {
                                after_seconds: u32::try_from(grace.as_secs()).unwrap_or(u32::MAX),
                            });
                        }
                        finish(readers).await;
                        if let Ok(status) = status {
                            run.event(DaemonEvent::Exited {
                                exit: exit_of(&status),
                                ran_ms: ran_ms(started),
                            });
                        }
                        End::Stopped
                    }
                    Some(status) => {
                        // An exit nobody asked for: whatever the bridge left in its group
                        // goes before anything restarts.
                        group::clear(pid, grace).await;
                        run.unrecord();
                        finish(readers).await;
                        match status {
                            Ok(status) => {
                                let exit = exit_of(&status);
                                if exit == (Exit::Code { code: EX_TEMPFAIL }) {
                                    let state_dir = run.state_dir.clone();
                                    let held_by =
                                        tokio::task::spawn_blocking(move || holder(&state_dir))
                                            .await
                                            .ok()
                                            .flatten();
                                    run.event(DaemonEvent::StateDirHeld { holder: held_by });
                                }
                                run.event(DaemonEvent::Exited {
                                    exit,
                                    ran_ms: ran_ms(started),
                                });
                                End::Exited(exit)
                            }
                            Err(e) => {
                                run.event(DaemonEvent::SpawnFailed {
                                    failure: SpawnFailure::Other,
                                    os_error: e.to_string(),
                                });
                                End::SpawnFailed(SpawnFailure::Other)
                            }
                        }
                    }
                }
            }
        };
        let ended_at = run.cfg.clock.now();

        let exit = match end {
            End::Stopped => break,
            // Exit 78 (SPEC §7.2) and a failed spawn wait for the person.
            End::SpawnFailed(failure) => {
                run.set_state(RunState::Exited {
                    exit: Exit::SpawnFailed { failure },
                    started_at,
                    ended_at,
                    restart_at: None,
                });
                return;
            }
            End::Exited(exit @ Exit::Code { code: EX_CONFIG }) => {
                run.set_state(RunState::Exited {
                    exit,
                    started_at,
                    ended_at,
                    restart_at: None,
                });
                return;
            }
            End::Exited(exit) => exit,
        };

        let delay = backoff.after_exit(started.elapsed());
        let restart_at = SignedDuration::try_from(delay)
            .ok()
            .and_then(|d| ended_at.checked_add(d).ok())
            .unwrap_or(ended_at);
        // Anchor the announcement to the same instant as the restart deadline.
        run.event_at(
            ended_at,
            DaemonEvent::RestartScheduled {
                at: restart_at.into(),
            },
        );
        run.set_state(RunState::Exited {
            exit,
            started_at,
            ended_at,
            restart_at: Some(restart_at),
        });
        let stopped = tokio::select! {
            _ = tokio::time::sleep(delay) => false,
            _ = run.stop.wait_for(Option::is_some) => true,
        };
        if stopped {
            run.event(DaemonEvent::Stopping {
                reason: run.stop_reason(),
            });
            break;
        }
        // A registry change can permanently retire this launch while
        // it is backing off. Only a new supervisor launch can replace it.
        let mut process = super::lock(&run.process);
        if process.is_none() {
            break;
        }
        *process = Some(super::Lifetime::new());
    }
    run.set_state(RunState::Stopped);
}
