//! The bridge under check, when the checker starts it (`--command`): its environment, its log,
//! and its end.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};

/// The bridge's process. It is ended when dropped, if the checker hasn't ended it.
pub(crate) struct Started {
    child: Option<Child>,
}

impl Started {
    /// Starts `command` (a program and its arguments) as the daemon would (SPEC §7.2): from an
    /// empty environment, with what the daemon passes of its own and then SPEC's five
    /// `ARMAGEDDON_*`, its output in `log`.
    pub(crate) fn start(
        command: &[String],
        daemon: &str,
        token: &str,
        state_dir: &Path,
        log: &Path,
    ) -> std::io::Result<Self> {
        let Some((program, args)) = command.split_first() else {
            return Err(std::io::Error::other("--command is empty"));
        };
        let out = std::fs::File::create(log)?;
        let err = out.try_clone()?;
        // The daemon's own rule. A variable that isn't text is passed by no one.
        let inherited = armageddon_core::bridge_run::env::inherited(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        );
        let child = Command::new(program)
            .args(args)
            .env_clear()
            .envs(inherited)
            .env("ARMAGEDDON_URL", daemon)
            .env("ARMAGEDDON_BRIDGE_ID", "check")
            .env("ARMAGEDDON_TOKEN", token)
            .env("ARMAGEDDON_PROTOCOL", "1")
            .env("ARMAGEDDON_STATE_DIR", state_dir)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self { child: Some(child) })
    }

    /// Whether it has ended by itself, and how.
    pub(crate) fn ended(&mut self) -> Option<std::process::ExitStatus> {
        self.child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
    }

    /// `SIGTERM`, then `SIGKILL` after 5 s (SPEC §7.2's grace is 10 s; the checker has no
    /// state of the bridge's to keep).
    pub(crate) async fn stop(mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Some(pid) = child.id() {
            terminate(pid);
        }
        if tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

#[allow(unsafe_code)]
fn terminate(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: kill(2) takes no pointers; the pid is of the child this checker started and
    // still holds, so it can't have been reused.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
}
