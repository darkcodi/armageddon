//! v0.3.0 ran its daemon as a systemd user unit or a launchd agent. While it
//! runs it keeps the workspace locked, and it would be back at every login.
use crate::runtime::pump;
use std::{
    fs, os::unix::fs::MetadataExt, path::PathBuf, process::Command, sync::atomic::AtomicBool,
    time::Duration,
};

const UNIT: &str = "armageddond.service";
const LABEL: &str = "armageddon.daemon";
// armctl marked the files it wrote, a unit in its first line and an agent in
// its third. Any other file is the person's own.
const MARKER: &str = "armageddon-service: written by `armctl service install`, which may rewrite or remove it. Settings go in config.toml.";

#[derive(Clone)]
pub struct Service {
    /// systemctl or launchctl.
    pub manager: PathBuf,
    pub file: PathBuf,
    /// launchd's name for the agent. systemd's unit needs none.
    pub agent: Option<String>,
    /// How long it may take to stop.
    pub patience: Duration,
}

impl Service {
    pub fn host() -> Option<Self> {
        let folder = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let home = folder("HOME")?;
        let patience = Duration::from_secs(30);
        if cfg!(target_os = "macos") {
            let uid = fs::metadata(&home).ok()?.uid();
            return Some(Self {
                manager: "/bin/launchctl".into(),
                file: home.join(format!("Library/LaunchAgents/{LABEL}.plist")),
                agent: Some(format!("gui/{uid}/{LABEL}")),
                patience,
            });
        }
        let config = folder("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        Some(Self {
            manager: "/usr/bin/systemctl".into(),
            file: config.join("systemd/user").join(UNIT),
            agent: None,
            patience,
        })
    }

    fn call(&self, args: &[&str], cancel: &AtomicBool) -> Result<String, String> {
        let mut out = vec![];
        let scope = self.agent.is_none().then_some("--user");
        pump(
            Command::new(&self.manager).args(scope).args(args),
            &[],
            cancel,
            self.patience,
            256 * 1024,
            |chunk| {
                out.extend_from_slice(chunk);
                Ok(())
            },
        )?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Whether the manager runs the daemon, and not a terminal.
    pub fn running(&self, cancel: &AtomicBool) -> bool {
        let state = match &self.agent {
            Some(agent) => self.call(&["print", agent], cancel),
            None => self.call(&["show", UNIT, "--property=ActiveState"], cancel),
        };
        state.is_ok_and(|text| {
            text.lines().any(|line| {
                matches!(
                    line.trim(),
                    "state = running"
                        | "ActiveState=active"
                        | "ActiveState=activating"
                        | "ActiveState=reloading"
                        | "ActiveState=deactivating"
                )
            })
        })
    }

    /// Stops the daemon and keeps it from starting at login. Its lock on the
    /// workspace tells when it's gone, whatever the manager answers here.
    pub fn stop(&self, cancel: &AtomicBool) -> Result<(), String> {
        let ours = fs::read_to_string(&self.file).is_ok_and(|text| {
            if self.agent.is_some() {
                text.lines().nth(2) == Some(&format!("<!-- {MARKER} -->"))
            } else {
                text.lines().next() == Some(&format!("# {MARKER}"))
            }
        });
        let _ = match &self.agent {
            Some(agent) => self.call(&["bootout", agent], cancel),
            None => self.call(&["stop", UNIT], cancel),
        };
        // launchd forgets an agent with its file. systemd also keeps a link to it.
        let target = self.agent.as_deref().unwrap_or(UNIT);
        let off =
            !(ours && self.agent.is_some()) && self.call(&["disable", target], cancel).is_ok();
        let done = if ours {
            fs::remove_file(&self.file).is_ok()
        } else {
            off || !self.file.exists()
        };
        if ours && self.agent.is_none() {
            let _ = self.call(&["daemon-reload"], cancel);
        }
        if done {
            return Ok(());
        }
        Err(format!(
            "v0.3.0 may start again at login. Run “{} disable {target}”, then try again.",
            self.tool()
        ))
    }

    /// What to do when it didn't stop.
    pub fn advice(&self) -> String {
        let stop = match &self.agent {
            Some(agent) => format!("bootout {agent}"),
            None => format!("stop {UNIT}"),
        };
        format!(
            "v0.3.0 didn’t stop. Run “{} {stop}” in a terminal, then try again.",
            self.tool()
        )
    }

    fn tool(&self) -> &'static str {
        if self.agent.is_some() {
            "launchctl"
        } else {
            "systemctl --user"
        }
    }
}
