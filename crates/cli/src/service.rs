//! `armctl service`: the daemon as the person's own service (plan §3.2), a systemd user unit on
//! Linux and a launchd agent on macOS.
//!
//! - **install** writes the file, then has the service manager start it. The same file again
//!   writes nothing and restarts nothing, but starts a service that isn't running (an install
//!   whose manager failed, a service stopped since); a new binary path rewrites it and restarts
//!   the service. A file at that path
//!   without armctl's marker is never overwritten.
//! - **uninstall** stops it and removes the file. The data folder, the socket and the keyring
//!   are left alone.
//! - **status** says whether it's installed and running, what it runs, and whether the socket
//!   answers. Stopped, it says what to do next: a 78 or a 69 is mended first (its reason from
//!   the daemon's exit file when there's one, else where its log is), then installed again.
//!
//! The service runs the `armageddond` beside armctl, by its real path, with no flags (config.toml
//! says the rest) and no environment beyond the service manager's. On Linux it runs while you're
//! logged in; armctl never turns on lingering, which is the person's call.
//!
//! Hidden flags put it elsewhere for tests: `--service-dir`, `--manager` (a stand-in for
//! systemctl or launchctl), `--daemon` and `--os`.

mod start;

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};

use armageddon_proto::local_api::paths::{self, LABEL, Os, UNIT};
use armageddond::config;
use armageddond::daemon::{DEFAULT_DAEMON_PORT, default_data_dir_on};
use armageddond::service_exit::{self, ExitNote};
use serde::Serialize;

use crate::client::{Client, Target, print_json};

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    action: Action,
    #[command(flatten)]
    place: Place,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// Write the service's file and start it: at each login from now on.
    Install {
        /// Only create a missing file or finish setting up an identical one. Never replace or restart.
        #[arg(long)]
        if_missing: bool,
    },
    /// Start an enabled service that matches this installation, without changing it.
    Start,
    /// Stop the service and remove its file. The data, the socket and the keyring stay.
    Uninstall,
    /// Whether it's installed and running, what it runs, and whether the socket answers.
    Status {
        #[command(flatten)]
        target: Target,
    },
}

/// Where the service goes: the host's, unless a test says otherwise.
#[derive(Debug, clap::Args)]
struct Place {
    /// The app holds stdin open for the duration of a guarded start.
    #[arg(long, hide = true, global = true)]
    from_app: bool,
    /// The folder the service's file is in.
    #[arg(long, hide = true, global = true, value_name = "FOLDER")]
    service_dir: Option<PathBuf>,
    /// The service manager: systemctl or launchctl.
    #[arg(long, hide = true, global = true, value_name = "PROGRAM")]
    manager: Option<PathBuf>,
    /// The daemon the service runs.
    #[arg(long, hide = true, global = true, value_name = "PATH")]
    daemon: Option<PathBuf>,
    /// The system whose service manager this is.
    #[arg(long, hide = true, global = true, value_enum)]
    os: Option<System>,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum System {
    Linux,
    Macos,
}

pub fn run(args: Args, before: &Target) -> ExitCode {
    if matches!(
        args.action,
        Action::Start | Action::Install { if_missing: true }
    ) {
        return start::run(
            &args.place,
            before.socket.clone(),
            matches!(args.action, Action::Install { .. }),
        );
    }
    let done = Service::new(&args.place).and_then(|service| match args.action {
        Action::Install { if_missing: false } if !args.place.from_app => {
            service.install(args.place.daemon)
        }
        Action::Install { .. } | Action::Start => Err("expected a guarded start".into()),
        Action::Uninstall => service.uninstall(),
        Action::Status { target } => {
            service.status(&target.or(before));
            Ok(())
        }
    });
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("armctl: {why}");
            ExitCode::from(1)
        }
    }
}

/// The first line of a unit armctl wrote, and the third of a plist (after the XML declaration
/// and the DOCTYPE).
const MARKER: &str = "armageddon-service: written by `armctl service install`, which may \
                      rewrite or remove it. Settings go in config.toml.";

/// Where a launchd agent's stderr goes: the daemon's `log::AGENT_LOG` under its default data
/// folder, which the daemon keeps within 8 MiB.
const AGENT_LOG: &str = "Library/Application Support/Armageddon/logs/armageddond.log";

struct Service {
    os: Os,
    file: PathBuf,
    manager: PathBuf,
    home: Option<PathBuf>,
}

impl Service {
    fn new(place: &Place) -> Result<Self, String> {
        let os = match place.os {
            Some(System::Linux) => Os::Linux,
            Some(System::Macos) => Os::MacOs,
            None => Os::HOST,
        };
        let var = |name: &str| std::env::var_os(name);
        let file = match &place.service_dir {
            Some(folder) => folder.join(file_name(os)),
            None => paths::service_file(os, var)
                .map_err(|e| format!("no folder for the service: {e}"))?,
        };
        let manager = place.manager.clone().unwrap_or_else(|| {
            PathBuf::from(match os {
                Os::Linux => "systemctl",
                Os::MacOs => "launchctl",
            })
        });
        let home = var("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
        Ok(Self {
            os,
            file,
            manager,
            home,
        })
    }

    /// The unit's name or the agent's label.
    fn name(&self) -> &'static str {
        match self.os {
            Os::Linux => UNIT,
            Os::MacOs => LABEL,
        }
    }

    fn install(&self, daemon: Option<PathBuf>) -> Result<(), String> {
        let daemon = daemon_path(daemon)?;
        let text = match self.os {
            Os::Linux => unit(&daemon)?,
            Os::MacOs => plist(&daemon, &self.agent_log()?),
        };
        let before = self.read()?;
        let change = match &before {
            None => Change::New,
            Some(old) if !ours(self.os, old) => return Err(self.not_ours()),
            Some(old) if *old == text => Change::Same,
            Some(_) => Change::Rewritten,
        };
        if change != Change::Same {
            if self.os == Os::MacOs {
                let log = self.agent_log()?;
                if let Some(folder) = log.parent() {
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(folder)
                        .map_err(|e| format!("couldn't make {}: {e}", folder.display()))?;
                }
            }
            write(&self.file, &text)?;
        }
        // The same file still makes sure the service is on and running: an install whose
        // manager failed after the write, or a service stopped since, is started.
        let was = (change == Change::Same).then(|| self.state().0);
        let name = self.name();
        let file = self.file.display().to_string();
        match (self.os, change) {
            (Os::Linux, Change::New | Change::Same) => {
                self.call(&["--user", "daemon-reload"], &[])?;
                self.call(&["--user", "enable", "--now", name], &[])?;
            }
            (Os::Linux, Change::Rewritten) => {
                self.call(&["--user", "daemon-reload"], &[])?;
                self.call(&["--user", "enable", name], &[])?;
                self.call(&["--user", "restart", name], &[])?;
            }
            (Os::MacOs, change) => {
                let loaded = match change {
                    Change::New => false,
                    // launchd reads a plist again only at bootstrap.
                    Change::Rewritten => {
                        self.call(&["bootout", &self.target()], NOT_LOADED)?;
                        false
                    }
                    Change::Same => was.as_deref() != Some("not loaded"),
                };
                if !loaded {
                    self.call(&["bootstrap", &self.domain(), &file], &[])?;
                }
                // Without -k: a daemon that runs isn't restarted.
                self.call(&["kickstart", &self.target()], &[])?;
            }
        }
        let did = match (change, was.as_deref()) {
            (Change::New, _) => "installed",
            (Change::Rewritten, _) => "updated, and restarted",
            (Change::Same, Some("running")) => "is installed and running",
            (Change::Same, _) => "was stopped, and is started",
        };
        outln!("{name} {did}: it runs {}", daemon.display());
        if self.os == Os::Linux {
            outln!(
                "It runs while you're logged in. `loginctl enable-linger` keeps it running after \
                 you log out."
            );
        }
        Ok(())
    }

    fn uninstall(&self) -> Result<(), String> {
        match self.read()? {
            None => {
                outln!("{} isn't installed", self.name());
                return Ok(());
            }
            Some(old) if !ours(self.os, &old) => return Err(self.not_ours()),
            Some(_) => {}
        }
        let name = self.name();
        match self.os {
            Os::Linux => {
                // 5: systemd doesn't know the unit, so it isn't running.
                self.call(&["--user", "stop", name], &[5])?;
                self.call(&["--user", "disable", name], &[])?;
                self.remove()?;
                self.call(&["--user", "daemon-reload"], &[])?;
            }
            Os::MacOs => {
                self.call(&["bootout", &self.target()], NOT_LOADED)?;
                self.remove()?;
            }
        }
        outln!(
            "{name} stopped and removed. The data folder, the socket's folder and the keyring are \
             as they were."
        );
        Ok(())
    }

    fn status(&self, target: &Target) {
        let report = self.report(target);
        if target.json {
            match serde_json::to_value(&report) {
                Ok(value) => print_json(&value),
                Err(e) => eprintln!("armctl: {e}"),
            }
            return;
        }
        for line in report.lines() {
            outln!("{line}");
        }
    }

    fn report(&self, target: &Target) -> Report {
        let text = self.read().ok().flatten();
        let ours = text.as_deref().is_some_and(|t| ours(self.os, t));
        let daemon = text
            .as_deref()
            .filter(|_| ours)
            .and_then(|t| daemon_in(self.os, t));
        let (state, raw) = if text.is_some() {
            self.state()
        } else {
            ("not installed".to_owned(), None)
        };
        let stopped = state == "stopped";
        // The daemon's own reason, when the file is for how it last stopped: under systemd the
        // same exit; under launchd an exit 0 the daemon chose after a 78 or a 69.
        let note = ours.then(|| self.exit_note()).flatten().filter(|note| {
            stopped
                && match self.os {
                    Os::Linux => raw == Some(i32::from(note.exit)),
                    Os::MacOs => raw == Some(0),
                }
        });
        let last_exit = match &note {
            Some(note) => Some(i32::from(note.exit)),
            None => raw.filter(|code| *code != 0 && stopped),
        };
        let why = note.map(|note| {
            let masked = armageddon_core::token::mask_all(&note.why).into_owned();
            armageddon_proto::text::cleaned(&masked, armageddon_proto::limits::MAX_MESSAGE_CHARS)
        });
        let meaning = last_exit.and_then(|code| self.meaning(code));
        let next = match last_exit {
            _ if !matches!(state.as_str(), "stopped" | "not loaded") || !ours => None,
            Some(78) => Some(format!(
                "{}. Mend it, then `armctl service install`",
                why.clone()
                    .unwrap_or_else(|| format!("{} says why", self.log_pointer(text.as_deref())))
            )),
            Some(69) => Some(format!(
                "{}. Once it's free, `armctl service install`",
                why.clone()
                    .unwrap_or_else(|| format!("{} says which", self.log_pointer(text.as_deref())))
            )),
            Some(203) if self.os == Os::Linux => {
                Some("`armctl service install` points it at the daemon beside armctl".to_owned())
            }
            _ => Some("`armctl service install` starts it".to_owned()),
        };
        let socket = match &target.socket {
            Some(socket) => Some(socket.clone()),
            None => paths::host_socket().ok(),
        };
        let answers = socket
            .as_deref()
            .is_some_and(|s| Client::connect(s).is_ok());
        Report {
            name: self.name(),
            file: self.file.display().to_string(),
            installed: text.is_some(),
            ours,
            daemon_exists: daemon.as_deref().map(Path::exists),
            daemon: daemon.map(|d| d.display().to_string()),
            state,
            last_exit,
            meaning,
            why,
            next,
            socket: socket.map(|s| s.display().to_string()),
            answers,
        }
    }

    /// The daemon's note of why its last start failed, if it left one.
    fn exit_note(&self) -> Option<ExitNote> {
        let data = default_data_dir_on(self.os, |name| std::env::var_os(name))?;
        service_exit::read(&service_exit::file_in(&data))
    }

    /// Where the daemon's log is: the journal, or the file the plist names.
    fn log_pointer(&self, text: Option<&str>) -> String {
        match self.os {
            Os::Linux => format!("`journalctl --user -u {UNIT}`"),
            Os::MacOs => text
                .and_then(log_in)
                .or_else(|| self.agent_log().ok())
                .map_or_else(
                    || "its log".to_owned(),
                    |log| format!("`{}`", log.display()),
                ),
        }
    }

    /// What the daemon's exit code means (its `--help` lists them), or systemd's own.
    fn meaning(&self, code: i32) -> Option<String> {
        Some(match code {
            64 => "its flags are wrong".to_owned(),
            69 => match self.port() {
                Some(port) => {
                    format!("another daemon has its data folder or socket, or port {port} is taken")
                }
                None => {
                    "another daemon has its data folder or socket, or its port is taken".to_owned()
                }
            },
            70 => "something else went wrong (its log says what)".to_owned(),
            78 => "a configuration it can't use".to_owned(),
            // systemd's EXIT_EXEC.
            203 if self.os == Os::Linux => "systemd couldn't run the program".to_owned(),
            _ => return None,
        })
    }

    /// The port the daemon takes, from its config.toml as it reads it; `None` if that can't be
    /// read.
    fn port(&self) -> Option<u16> {
        let var = |name: &str| std::env::var_os(name);
        let file = match config::default_file(self.os, var) {
            Some(file) => config::read(&file, false, self.home.as_deref()).ok()?,
            None => config::FileConfig::default(),
        };
        Some(file.port.unwrap_or(DEFAULT_DAEMON_PORT))
    }

    /// What the service manager says: running, stopped and how it last exited (as it says,
    /// 0 included), and so on.
    fn state(&self) -> (String, Option<i32>) {
        let unknown = || ("unknown".to_owned(), None);
        match self.os {
            Os::Linux => {
                let args = [
                    "--user",
                    "show",
                    UNIT,
                    "--property=ActiveState",
                    "--property=ExecMainStatus",
                ];
                let Ok(output) = self.output(&args) else {
                    return unknown();
                };
                let text = String::from_utf8_lossy(&output.stdout);
                let field = |name: &str| {
                    text.lines()
                        .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                        .map(str::trim)
                };
                let state = match field("ActiveState") {
                    Some("active") => "running",
                    Some("activating" | "reloading") => "starting",
                    Some("deactivating") => "stopping",
                    Some("inactive" | "failed") => "stopped",
                    _ => return unknown(),
                };
                let code = field("ExecMainStatus").and_then(|c| c.parse().ok());
                (state.to_owned(), code)
            }
            Os::MacOs => {
                let Ok(output) = self.output(&["print", &self.target()]) else {
                    return unknown();
                };
                if !output.status.success() {
                    return ("not loaded".to_owned(), None);
                }
                let text = String::from_utf8_lossy(&output.stdout);
                let field = |name: &str| {
                    text.lines()
                        .find_map(|l| l.trim().strip_prefix(name)?.trim().strip_prefix('='))
                        .map(str::trim)
                };
                let state = match field("state") {
                    Some("running") => "running",
                    Some(_) => "stopped",
                    None => return unknown(),
                };
                let code = field("last exit code")
                    .and_then(|c| c.split(|ch: char| !ch.is_ascii_digit()).next())
                    .and_then(|c| c.parse().ok());
                (state.to_owned(), code)
            }
        }
    }

    /// The file's text; `None` if there's none.
    fn read(&self) -> Result<Option<String>, String> {
        match std::fs::read(&self.file) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("couldn't read {}: {e}", self.file.display())),
        }
    }

    fn remove(&self) -> Result<(), String> {
        std::fs::remove_file(&self.file)
            .map_err(|e| format!("couldn't remove {}: {e}", self.file.display()))
    }

    fn not_ours(&self) -> String {
        format!(
            "{} wasn't written by armctl, so it's left as it is",
            self.file.display()
        )
    }

    fn agent_log(&self) -> Result<PathBuf, String> {
        self.home
            .as_ref()
            .map(|home| home.join(AGENT_LOG))
            .ok_or_else(|| "HOME isn't set to an absolute path".to_owned())
    }

    /// launchd's domain for this account's agents.
    fn domain(&self) -> String {
        format!("gui/{}", uid())
    }

    /// The agent in that domain.
    fn target(&self) -> String {
        format!("gui/{}/{LABEL}", uid())
    }

    fn output(&self, args: &[&str]) -> io::Result<Output> {
        Command::new(&self.manager)
            .args(args)
            .stdin(Stdio::null())
            .output()
    }

    /// Runs the service manager; an exit code in `fine` is as good as 0.
    fn call(&self, args: &[&str], fine: &[i32]) -> Result<(), String> {
        let command = format!("{} {}", self.manager.display(), args.join(" "));
        let output = self
            .output(args)
            .map_err(|e| format!("couldn't run `{command}`: {e}"))?;
        let code = output.status.code();
        if output.status.success() || code.is_some_and(|c| fine.contains(&c)) {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        let mut why = format!("`{command}` failed ({}", output.status);
        if !said.trim().is_empty() {
            why.push_str(": ");
            why.push_str(said.trim());
        }
        why.push_str(&format!(
            "). The file is at {}; `armctl service install` tries again.",
            self.file.display()
        ));
        Err(why)
    }
}

/// What install does to the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    New,
    Same,
    Rewritten,
}

/// launchctl's codes for a service that isn't loaded: "No such process", "Could not find
/// service".
const NOT_LOADED: &[i32] = &[3, 113];

/// What `armctl service status` says, plain or as JSON.
#[derive(Debug, Serialize)]
struct Report {
    /// The unit's name or the agent's label.
    name: &'static str,
    file: String,
    installed: bool,
    /// The file has armctl's marker.
    ours: bool,
    /// The binary the file runs, read back from it.
    daemon: Option<String>,
    daemon_exists: Option<bool>,
    /// running, starting, stopping, stopped, not loaded, not installed or unknown.
    state: String,
    /// How it last exited, when it's stopped and that wasn't 0 (or, under launchd, the 78 or
    /// 69 the daemon's exit file holds).
    last_exit: Option<i32>,
    meaning: Option<String>,
    /// The daemon's own reason, from its exit file: cleaned, tokens masked.
    why: Option<String>,
    /// What to do next, when it isn't running.
    next: Option<String>,
    socket: Option<String>,
    answers: bool,
}

impl Report {
    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let service = if !self.installed {
            format!(
                "not installed ({}): `armctl service install` sets it up",
                self.name
            )
        } else if !self.ours {
            format!("{} has a file armctl didn't write", self.name)
        } else {
            let exit = match (self.last_exit, &self.meaning) {
                (Some(code), Some(meaning)) => format!(": it exited {code}, {meaning}"),
                (Some(code), None) => format!(": it exited {code}"),
                _ => String::new(),
            };
            // A reason follows a colon; a plain step, a semicolon.
            let next = match &self.next {
                Some(next) if matches!(self.last_exit, Some(69 | 78)) => format!(": {next}"),
                Some(next) => format!("; {next}"),
                None => String::new(),
            };
            format!("installed, {}{exit} ({}){next}", self.state, self.name)
        };
        lines.push(format!("service  {service}"));
        if self.installed {
            lines.push(format!("file     {}", self.file));
        }
        if let Some(daemon) = &self.daemon {
            lines.push(match self.daemon_exists {
                Some(false) => format!(
                    "daemon   {daemon} isn't there any more: `armctl service install` points the \
                     service at the one beside armctl"
                ),
                _ => format!("daemon   {daemon}"),
            });
        }
        lines.push(match (&self.socket, self.answers) {
            (Some(socket), true) => format!("socket   answers ({socket})"),
            (Some(socket), false) => format!("socket   doesn't answer ({socket})"),
            (None, _) => "socket   none: XDG_RUNTIME_DIR isn't set".to_owned(),
        });
        lines
    }
}

fn file_name(os: Os) -> String {
    match os {
        Os::Linux => UNIT.to_owned(),
        Os::MacOs => format!("{LABEL}.plist"),
    }
}

/// The daemon the service runs, by its real path: `given`, or the `armageddond` beside armctl.
fn daemon_path(given: Option<PathBuf>) -> Result<PathBuf, String> {
    let path = match given {
        Some(path) => path,
        None => std::env::current_exe()
            .map_err(|e| format!("couldn't find armctl's own path: {e}"))?
            .with_file_name("armageddond"),
    };
    let real = path
        .canonicalize()
        .map_err(|e| format!("no daemon at {}: {e}", path.display()))?;
    if !real.is_file() {
        return Err(format!("{} isn't a program", real.display()));
    }
    Ok(real)
}

fn ours(os: Os, text: &str) -> bool {
    let (line, marker) = match os {
        Os::Linux => (0, format!("# {MARKER}")),
        Os::MacOs => (2, format!("<!-- {MARKER} -->")),
    };
    text.lines().nth(line) == Some(marker.as_str())
}

/// The systemd user unit. systemd needs no environment of the person's: the user manager gives
/// HOME, XDG_RUNTIME_DIR and the session bus the keyring needs.
fn unit(daemon: &Path) -> Result<String, String> {
    let path = daemon
        .to_str()
        .filter(|p| {
            !p.chars()
                .any(|c| c.is_control() || matches!(c, '"' | '\'' | '\\'))
        })
        .ok_or_else(|| {
            format!(
                "systemd won't run {}: a program's path can't have a quote, a backslash or a \
                 control character, or be other than UTF-8",
                daemon.display()
            )
        })?;
    Ok(format!(
        "# {MARKER}
[Unit]
Description=Armageddon daemon

[Service]
Type=notify
ExecStart={}
Restart=on-failure
RestartSec=5
# 78: a configuration it can't use; 69: another daemon has its folder, socket or port.
RestartPreventExitStatus=78 69

[Install]
WantedBy=default.target
",
        unit_word(path)
    ))
}

/// A program's path as `ExecStart=`'s first word: quoted, for spaces, with its specifiers' `%`
/// doubled. systemd expands no variable there, so a `$` stays as it is.
fn unit_word(path: &str) -> String {
    format!("\"{}\"", path.replace('%', "%%"))
}

/// The launchd agent. launchd's `KeepAlive` can't tell one exit code from another, so the
/// daemon, run as this agent, exits 0 after a 78 or a 69 and leaves why in its exit file, which
/// `armctl service status` reads. A start that fails otherwise is tried again every
/// `ThrottleInterval`, 30 s, not 10.
fn plist(daemon: &Path, log: &Path) -> String {
    let daemon = xml(&daemon.display().to_string());
    let log = xml(&log.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- {MARKER} -->
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{daemon}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ThrottleInterval</key>
	<integer>30</integer>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn unxml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The log a plist armctl wrote names.
fn log_in(text: &str) -> Option<PathBuf> {
    let (_, after) = text.split_once("<key>StandardErrorPath</key>")?;
    let (_, after) = after.split_once("<string>")?;
    let (path, _) = after.split_once("</string>")?;
    Some(PathBuf::from(unxml(path)))
}

/// The binary a file armctl wrote runs.
fn daemon_in(os: Os, text: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => {
            let word = text.lines().find_map(|l| l.strip_prefix("ExecStart="))?;
            let (path, _) = word.strip_prefix('"')?.split_once('"')?;
            Some(PathBuf::from(path.replace("%%", "%")))
        }
        Os::MacOs => {
            let (_, after) = text.split_once("<key>ProgramArguments</key>")?;
            let (_, after) = after.split_once("<string>")?;
            let (path, _) = after.split_once("</string>")?;
            Some(PathBuf::from(unxml(path)))
        }
    }
}

/// Writes `text` to `file` whole or not at all: a temporary file beside it, then a rename.
fn write(file: &Path, text: &str) -> Result<(), String> {
    let failed = |e: io::Error| format!("couldn't write {}: {e}", file.display());
    let folder = file
        .parent()
        .ok_or_else(|| format!("{} has no folder", file.display()))?;
    std::fs::create_dir_all(folder).map_err(failed)?;
    let mut name = OsString::from(".");
    name.push(file.file_name().unwrap_or_default());
    name.push(".armctl");
    let temporary = folder.join(name);
    std::fs::write(&temporary, text).map_err(failed)?;
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o644)).map_err(failed)?;
    std::fs::rename(&temporary, file).map_err(failed)
}

fn uid() -> u32 {
    #[allow(unsafe_code)]
    // SAFETY: getuid has no preconditions and can't fail.
    unsafe {
        libc::getuid()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAEMON: &str = "/Applications/Armageddon.app/Contents/MacOS/armageddond";

    #[test]
    fn the_plist_is_its_golden() {
        let text = plist(
            Path::new(DAEMON),
            &Path::new("/Users/person").join(AGENT_LOG),
        );
        assert_eq!(
            text,
            include_str!("../../../fixtures/service/armageddon.daemon.plist")
        );
        assert!(ours(Os::MacOs, &text));
        assert_eq!(daemon_in(Os::MacOs, &text).unwrap(), Path::new(DAEMON));
    }

    #[test]
    fn the_unit_is_its_golden() {
        let text = unit(Path::new("/opt/armageddon/bin/armageddond")).unwrap();
        assert_eq!(
            text,
            include_str!("../../../fixtures/service/armageddond.service")
        );
        assert!(ours(Os::Linux, &text));
    }

    #[test]
    fn a_path_reads_back_as_it_was_written() {
        for path in [
            "/home/a b/armageddond",
            "/home/100%%/$HOME/;&<>/armageddond",
        ] {
            let text = unit(Path::new(path)).unwrap();
            assert_eq!(
                daemon_in(Os::Linux, &text).unwrap(),
                Path::new(path),
                "{text}"
            );
        }
        for path in ["/a\nb", "/a\"b", "/a'b", "/a\\b"] {
            assert!(unit(Path::new(path)).is_err(), "{path}");
        }
        for path in [
            "/Users/a b/100%/$HOME/armageddond",
            "/Users/a & b/<c>/'d'/\"e\"/&amp;/armageddond",
        ] {
            let text = plist(Path::new(path), Path::new("/l"));
            assert_eq!(
                daemon_in(Os::MacOs, &text).unwrap(),
                Path::new(path),
                "{text}"
            );
        }
    }

    #[test]
    fn a_file_is_ours_only_with_its_marker_in_its_place() {
        let unit = unit(Path::new("/d")).unwrap();
        let plist = plist(Path::new("/d"), Path::new("/l"));
        // The marker moved down a line, or gone.
        let moved_unit = format!("\n{unit}");
        let lines: Vec<&str> = plist.lines().collect();
        let moved_plist = [lines.get(..2).unwrap(), &[""], lines.get(2..).unwrap()]
            .concat()
            .join("\n");
        let marker = lines.get(2).unwrap();
        let no_marker = plist.replace(marker, "<!-- something else -->");
        assert!(!ours(Os::Linux, &moved_unit));
        assert!(!ours(Os::MacOs, &moved_plist));
        assert!(!ours(Os::MacOs, &no_marker));
        assert!(!ours(Os::Linux, "[Unit]\nDescription=someone's\n"));
        // Each format's marker is only in its own place.
        assert!(!ours(Os::MacOs, &unit));
        assert!(!ours(Os::Linux, &plist));
    }
}
