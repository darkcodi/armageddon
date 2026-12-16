//! One bridge's life: start, read its streams, wait for it to exit, then restart it
//! after the backoff, stop it, or give up on exit 78.

use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::bridge_run::log::{LogRing, Stream};
use jiff::SignedDuration;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{EX_CONFIG, ExitKind, LAST_LINES, Launch, RunState, SupervisorConfig, group, read};

/// How long the readers may take to finish once the bridge's group is gone. Only a
/// child that left the group (setsid) can hold a stream open past it.
const READERS_GRACE: Duration = Duration::from_secs(1);

pub struct Run {
    pub cfg: Arc<SupervisorConfig>,
    pub launch: Launch,
    pub state_dir: PathBuf,
    pub log: Arc<Mutex<LogRing>>,
    pub state: watch::Sender<RunState>,
    pub stop: watch::Receiver<bool>,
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

impl Run {
    fn note(&self, text: String) {
        let at = self.cfg.clock.now();
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(at, Stream::Daemon, text, false);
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
        let token = self.launch.token.expose().to_owned();
        let mut out = Vec::new();
        if let Some(s) = child.stdout.take() {
            out.push(tokio::spawn(read::lines(
                s,
                Stream::Stdout,
                token.clone(),
                self.log.clone(),
                self.cfg.clock.clone(),
            )));
        }
        if let Some(s) = child.stderr.take() {
            out.push(tokio::spawn(read::lines(
                s,
                Stream::Stderr,
                token,
                self.log.clone(),
                self.cfg.clock.clone(),
            )));
        }
        out
    }

    fn stop_asked(&self) -> bool {
        *self.stop.borrow()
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

fn exit_kind(status: &ExitStatus) -> ExitKind {
    match (status.code(), status.signal()) {
        (Some(c), _) => ExitKind::Code(c),
        (None, Some(s)) => ExitKind::Signal(s),
        (None, None) => ExitKind::Code(-1),
    }
}

pub async fn bridge(mut run: Run) {
    let mut backoff: Backoff = run.cfg.timing.backoff.clone();
    let grace = run.cfg.timing.grace;
    loop {
        if run.stop_asked() {
            break;
        }
        let started = Instant::now();
        let exit = match run.command().spawn() {
            Err(e) => ExitKind::SpawnFailed(e.to_string()),
            // No pid means already reaped, which can't happen before it's waited on.
            Ok(child) if child.id().is_none() => ExitKind::SpawnFailed("no pid".to_owned()),
            Ok(mut child) => {
                let pid = child.id().unwrap_or_default();
                run.state.send_replace(RunState::Running {
                    pid,
                    since: run.cfg.clock.now(),
                });
                run.note(format!("started (pid {pid})"));
                let readers = run.readers(&mut child);

                let exited = tokio::select! {
                    status = child.wait() => Some(status),
                    _ = run.stop.wait_for(|s| *s) => None,
                };
                let Some(status) = exited else {
                    run.state.send_replace(RunState::Stopping);
                    let _ = group::terminate(pid, &mut child, grace).await;
                    finish(readers).await;
                    break;
                };
                // An exit nobody asked for: whatever the bridge left in its group goes
                // before anything restarts.
                group::clear(pid, grace).await;
                finish(readers).await;
                match status {
                    Ok(s) => exit_kind(&s),
                    Err(e) => ExitKind::SpawnFailed(e.to_string()),
                }
            }
        };

        if exit == ExitKind::Code(EX_CONFIG) {
            run.note(format!(
                "exited with code {EX_CONFIG}: can't run in this environment; not restarting"
            ));
            let last_lines = run
                .log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .tail(LAST_LINES);
            run.state.send_replace(RunState::ConfigError { last_lines });
            return;
        }

        let delay = backoff.after_exit(started.elapsed());
        let next_try_at = SignedDuration::try_from(delay)
            .ok()
            .and_then(|d| run.cfg.clock.now().checked_add(d).ok())
            .unwrap_or_else(|| run.cfg.clock.now());
        run.note(format!("{exit}; next try in {}", human(delay)));
        run.state.send_replace(RunState::BackingOff {
            exit,
            delay,
            next_try_at,
        });
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = run.stop.wait_for(|s| *s) => break,
        }
    }
    run.note("stopped".to_owned());
    run.state.send_replace(RunState::Stopped);
}

/// "4 s", "5 min", "250 ms".
fn human(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms.is_multiple_of(60_000) {
        format!("{} min", ms / 60_000)
    } else {
        format!("{} s", d.as_secs())
    }
}
