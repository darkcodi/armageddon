//! `armctl service` against a stand-in service manager: a script that records its arguments.
//! No test runs the real `systemctl --user` or `launchctl`, or writes outside its own folder:
//! armctl runs with a cleared environment, HOME in that folder, a PATH holding only the
//! stand-ins, and the hidden flags pointing there too.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use armageddon_core::secrets::MemorySecrets;
use armageddond::daemon::{Config, Daemon, Tuning};
use armageddond::timer::SystemTimer;
use serde_json::Value;

const UNIT: &str = "armageddond.service";
const LABEL: &str = "armageddon.daemon";

#[derive(Clone, Copy, PartialEq)]
enum Os {
    Linux,
    Macos,
}

impl Os {
    fn flag(self) -> &'static str {
        match self {
            Os::Linux => "linux",
            Os::Macos => "macos",
        }
    }

    fn manager(self) -> &'static str {
        match self {
            Os::Linux => "systemctl",
            Os::Macos => "launchctl",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Os::Linux => UNIT,
            Os::Macos => LABEL,
        }
    }

    fn file_name(self) -> String {
        match self {
            Os::Linux => UNIT.to_owned(),
            Os::Macos => format!("{LABEL}.plist"),
        }
    }
}

/// A folder holding HOME, the service's folder, the stand-in managers and two daemons.
struct Place {
    root: tempfile::TempDir,
    os: Os,
}

impl Place {
    fn new(os: Os) -> Self {
        let root = tempfile::tempdir().unwrap();
        let place = Self { root, os };
        for folder in ["home", "bin", "services", "one", "two"] {
            std::fs::create_dir(place.path(folder)).unwrap();
        }
        for name in ["systemctl", "launchctl"] {
            let script = format!(
                r#"#!/bin/sh
PATH=/usr/bin:/bin
printf '%s\n' "$*" >> '{calls}'
code=$(sed -n "s|^$*=||p" '{fail}' 2>/dev/null)
if [ -n "$code" ]; then echo "it failed" >&2; exit "$code"; fi
case "$*" in
  "print-disabled "*) if [ -f '{disabled}' ]; then cat '{disabled}'; else echo 'disabled services = {{}}'; fi; exit 0 ;;
  "--user daemon-reload") if [ -f '{loaded}' ]; then cp '{loaded}' '{state}'; fi ;;
  "--user enable armageddond.service") if [ -f '{enabled}' ]; then cp '{enabled}' '{state}'; fi ;;
  "--user show "*) cat '{state}' 2>/dev/null; if grep -qs '^LoadState=not-found$' '{state}'; then exit 4; fi; exit 0 ;;
  "print "*) if [ -f '{state}' ]; then cat '{state}'; exit 0; fi
    echo 'Could not find service' >&2; exit 113 ;;
esac
exit 0
"#,
                calls = place.calls_file().display(),
                state = place.path("state").display(),
                disabled = place.path("disabled").display(),
                loaded = place.path("loaded").display(),
                enabled = place.path("enabled").display(),
                fail = place.path("fail").display(),
            );
            executable(&place.path("bin").join(name), &script);
        }
        for daemon in ["one", "two"] {
            executable(&place.daemon(daemon), "#!/bin/sh\nexit 0\n");
        }
        place
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.root.path().join(rest)
    }

    fn home(&self) -> PathBuf {
        self.path("home")
    }

    fn calls_file(&self) -> PathBuf {
        self.path("calls")
    }

    fn daemon(&self, which: &str) -> PathBuf {
        self.path(which).join("armageddond")
    }

    fn file(&self) -> PathBuf {
        self.path("services").join(self.os.file_name())
    }

    /// What the stand-in manager was asked, a line each.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.calls_file())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The manager exits `code` when asked `args`.
    fn fail(&self, args: &str, code: i32) {
        std::fs::write(self.path("fail"), format!("{args}={code}\n")).unwrap();
    }

    /// What the manager says when asked how the service is.
    fn set_state(&self, text: &str) {
        std::fs::write(self.path("state"), text).unwrap();
    }

    /// `armctl service <args>` with the daemon in folder `daemon` as the binary beside it.
    fn armctl(&self, daemon: &str, args: &[&str]) -> Output {
        self.armctl_at(&self.daemon(daemon), args)
    }

    fn armctl_at(&self, daemon: &Path, args: &[&str]) -> Output {
        self.command(daemon, args).output().unwrap()
    }

    fn command(&self, daemon: &Path, args: &[&str]) -> Command {
        let bin = self.path("bin");
        let mut command = Command::new(env!("CARGO_BIN_EXE_armctl"));
        if args.contains(&"start") || args.contains(&"--if-missing") {
            command.arg("--socket").arg(self.path("s"));
        }
        command
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", &bin)
            .arg("service")
            .args(args)
            .args(["--os", self.os.flag()])
            .arg("--service-dir")
            .arg(self.path("services"))
            .arg("--manager")
            .arg(bin.join(self.os.manager()))
            .arg("--daemon")
            .arg(daemon);
        command
    }

    fn ok(&self, daemon: &str, args: &[&str]) -> String {
        let output = self.armctl(daemon, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    fn status(&self, socket: &Path, json: bool) -> String {
        let socket = socket.display().to_string();
        let mut args = vec!["status", "--socket", &socket];
        if json {
            args.push("--json");
        }
        self.ok("one", &args)
    }

    /// Where status says the daemon's log is.
    fn log_pointer(&self) -> String {
        match self.os {
            Os::Linux => format!("`journalctl --user -u {UNIT}`"),
            Os::Macos => format!(
                "`{}`",
                self.home()
                    .join("Library/Application Support/Armageddon/logs/armageddond.log")
                    .display()
            ),
        }
    }

    /// The daemon's default data folder, as the service runs it.
    fn data(&self) -> PathBuf {
        self.home().join(match self.os {
            Os::Linux => ".local/share/armageddon",
            Os::Macos => "Library/Application Support/Armageddon",
        })
    }

    /// Its config.toml, where the daemon reads it.
    fn config(&self) -> PathBuf {
        match self.os {
            Os::Linux => self.home().join(".config/armageddon/config.toml"),
            Os::Macos => self.data().join("config.toml"),
        }
    }

    /// The daemon's note of why its last start failed.
    fn exit_note(&self, text: &str) {
        let file = self.data().join("logs/armageddond.exit");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    /// The first line status prints.
    fn service_line(&self) -> String {
        let plain = self.status(&self.path("nobody.sock"), false);
        plain.lines().next().unwrap().to_owned()
    }

    /// What installing the same file again asks the manager, in order, when the service
    /// `runs` or isn't loaded.
    fn ensures(&self, runs: bool) -> Vec<String> {
        match self.os {
            Os::Linux => vec![
                format!("--user show {UNIT} --property=ActiveState --property=ExecMainStatus"),
                "--user daemon-reload".to_owned(),
                format!("--user enable --now {UNIT}"),
            ],
            Os::Macos => {
                let mut calls = vec![format!("print gui/{}/{LABEL}", uid())];
                if !runs {
                    calls.push(format!("bootstrap gui/{} {}", uid(), self.file().display()));
                }
                calls.push(format!("kickstart gui/{}/{LABEL}", uid()));
                calls
            }
        }
    }

    /// What installing anew asks the manager, in order.
    fn installs(&self) -> Vec<String> {
        match self.os {
            Os::Linux => vec![
                "--user daemon-reload".to_owned(),
                format!("--user enable --now {UNIT}"),
            ],
            Os::Macos => vec![
                format!("bootstrap gui/{} {}", uid(), self.file().display()),
                format!("kickstart gui/{}/{LABEL}", uid()),
            ],
        }
    }
}

/// What the manager says of a running service.
fn running(os: Os) -> &'static str {
    match os {
        Os::Linux => "ExecMainStatus=0\nActiveState=active\n",
        Os::Macos => {
            "gui/501/armageddon.daemon = {\n\tstate = running\n\tlast exit code = (never exited)\n}\n"
        }
    }
}

/// What the manager says of a service that stopped, having last exited `code`.
fn stopped(os: Os, code: i32) -> String {
    match os {
        Os::Linux => format!("ExecMainStatus={code}\nActiveState=failed\n"),
        Os::Macos => format!(
            "gui/501/armageddon.daemon = {{\n\tstate = not running\n\tlast exit code = {code}: X\n}}\n"
        ),
    }
}

fn note(exit: u8, why: &str) -> String {
    serde_json::json!({"exit": exit, "why": why, "at": "2026-12-16T10:00:00Z"}).to_string()
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// This account's uid, as launchctl's domain names it: the owner of a file it made.
fn uid() -> u32 {
    let probe = tempfile::NamedTempFile::new().unwrap();
    probe.as_file().metadata().unwrap().uid()
}

fn mtime(path: &Path) -> (i64, i64) {
    let meta = std::fs::metadata(path).unwrap();
    (meta.mtime(), meta.mtime_nsec())
}

#[test]
fn install_writes_its_file_then_starts_it_and_the_same_again_writes_and_restarts_nothing() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        let said = place.ok("one", &["install"]);
        let file = std::fs::read_to_string(place.file()).unwrap();
        let marker = "armageddon-service: written by `armctl service install`";
        let daemon = place.daemon("one").canonicalize().unwrap();
        match os {
            Os::Linux => {
                assert!(
                    file.lines()
                        .next()
                        .unwrap()
                        .starts_with(&format!("# {marker}"))
                );
                let exec = format!("ExecStart=\"{}\"", daemon.display());
                assert!(file.lines().any(|l| l == exec), "{file}");
                assert!(file.lines().any(|l| l == "RestartPreventExitStatus=78 69"));
                assert!(file.lines().any(|l| l == "Restart=on-failure"));
                assert!(file.lines().any(|l| l == "Type=notify"));
                assert!(!file.contains("Environment"), "{file}");
                assert!(said.contains("while you're logged in"), "{said}");
                assert!(said.contains("loginctl enable-linger"), "{said}");
            }
            Os::Macos => {
                assert!(
                    file.lines()
                        .nth(2)
                        .unwrap()
                        .starts_with(&format!("<!-- {marker}"))
                );
                let program = format!("\t\t<string>{}</string>", daemon.display());
                assert!(file.lines().any(|l| l == program), "{file}");
                assert!(!file.contains("EnvironmentVariables"), "{file}");
                let support = place.home().join("Library/Application Support/Armageddon");
                for folder in [support.clone(), support.join("logs")] {
                    let mode = std::fs::metadata(&folder).unwrap().mode() & 0o777;
                    assert_eq!(mode, 0o700, "{}", folder.display());
                }
            }
        }
        assert_eq!(
            std::fs::metadata(place.file()).unwrap().mode() & 0o777,
            0o644
        );
        assert_eq!(place.calls(), place.installs());
        let written = mtime(&place.file());
        place.set_state(running(os));
        let said = place.ok("one", &["install"]);
        assert!(
            said.contains(&format!("{} is installed and running", os.name())),
            "{said}"
        );
        let again: Vec<String> = place.calls().split_off(place.installs().len());
        assert_eq!(
            again,
            place.ensures(true),
            "made sure it runs, and restarted nothing"
        );
        assert_eq!(mtime(&place.file()), written, "wrote nothing");
    }
}

#[test]
fn an_install_that_failed_to_start_it_starts_it_when_run_again() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        let start = place.installs().last().unwrap().clone();
        place.fail(&start, 1);
        assert_eq!(place.armctl("one", &["install"]).status.code(), Some(1));
        std::fs::remove_file(place.path("fail")).unwrap();
        let before = place.calls().len();
        let written = mtime(&place.file());
        let said = place.ok("one", &["install"]);
        assert!(
            said.contains(&format!("{} was stopped, and is started", os.name())),
            "{said}"
        );
        let after: Vec<String> = place.calls().split_off(before);
        assert_eq!(after, place.ensures(false), "{}", os.flag());
        assert!(after.contains(&start));
        assert_eq!(mtime(&place.file()), written, "wrote nothing");
    }
}

#[test]
fn a_new_daemon_path_rewrites_the_file_and_restarts_the_service() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        place.ok("one", &["install"]);
        let said = place.ok("two", &["install"]);
        assert!(said.contains("updated, and restarted"), "{said}");
        let file = std::fs::read_to_string(place.file()).unwrap();
        let two = place.daemon("two").canonicalize().unwrap();
        assert!(file.contains(&two.display().to_string()), "{file}");
        let one = place.daemon("one").canonicalize().unwrap();
        assert!(!file.contains(&one.display().to_string()), "{file}");
        let mut calls = place.installs();
        calls.extend(match os {
            Os::Linux => vec![
                "--user daemon-reload".to_owned(),
                format!("--user enable {UNIT}"),
                format!("--user restart {UNIT}"),
            ],
            Os::Macos => {
                let mut again = vec![format!("bootout gui/{}/{LABEL}", uid())];
                again.extend(place.installs());
                again
            }
        });
        assert_eq!(place.calls(), calls);
    }
}

#[test]
fn a_file_armctl_didn_t_write_is_left_as_it_is() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        place.ok("one", &["install"]);
        let ours = std::fs::read_to_string(place.file()).unwrap();
        let lines: Vec<&str> = ours.lines().collect();
        let marker_at = if os == Os::Linux { 0 } else { 2 };
        let marker = *lines.get(marker_at).unwrap();
        let theirs = [
            // Someone's own file.
            ours.replace(marker, "# someone's own"),
            // Ours, with the marker a line further down.
            ours.replace(marker, &format!("\n{marker}")),
        ];
        for foreign in theirs {
            std::fs::write(place.file(), &foreign).unwrap();
            let calls = place.calls();
            for action in ["install", "uninstall"] {
                let output = place.armctl("two", &[action]);
                assert_eq!(output.status.code(), Some(1), "{action}");
                let said = text(&output.stderr);
                assert!(
                    said.contains(&place.file().display().to_string())
                        && said.contains("wasn't written by armctl"),
                    "{action}: {said}"
                );
                assert_eq!(std::fs::read_to_string(place.file()).unwrap(), foreign);
                assert_eq!(place.calls(), calls, "{action} called nothing");
            }
        }
    }
}

#[test]
fn uninstall_stops_disables_and_removes_and_leaves_the_data_alone() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        let data = place.home().join(match os {
            Os::Linux => ".local/share/armageddon",
            Os::Macos => "Library/Application Support/Armageddon",
        });
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("armageddon.db"), "the person's").unwrap();
        place.ok("one", &["install"]);
        let installed = place.calls();
        let said = place.ok("one", &["uninstall"]);
        assert!(said.contains("stopped and removed"), "{said}");
        assert!(!place.file().exists());
        let calls: Vec<String> = place.calls().split_off(installed.len());
        let expected = match os {
            Os::Linux => vec![
                format!("--user stop {UNIT}"),
                format!("--user disable {UNIT}"),
                "--user daemon-reload".to_owned(),
            ],
            Os::Macos => vec![format!("bootout gui/{}/{LABEL}", uid())],
        };
        assert_eq!(calls, expected);
        assert_eq!(
            std::fs::read_to_string(data.join("armageddon.db")).unwrap(),
            "the person's"
        );
        if os == Os::Macos {
            assert!(data.join("logs").is_dir());
        }
        // Not installed: says so, calls nothing.
        let said = place.ok("one", &["uninstall"]);
        assert!(said.contains("isn't installed"), "{said}");
        assert_eq!(place.calls().len(), installed.len() + expected.len());
    }
}

#[test]
fn a_manager_call_that_fails_is_named_and_a_unit_systemd_doesn_t_know_is_stopped_already() {
    let place = Place::new(Os::Linux);
    place.fail(&format!("--user enable --now {UNIT}"), 1);
    let output = place.armctl("one", &["install"]);
    assert_eq!(output.status.code(), Some(1));
    let said = text(&output.stderr);
    let manager = place.path("bin/systemctl");
    assert!(
        said.contains(&format!(
            "`{} --user enable --now {UNIT}` failed",
            manager.display()
        )) && said.contains("it failed")
            && said.contains("`armctl service install` tries again")
            && !said.contains("uninstall"),
        "{said}"
    );
    // systemd doesn't know the unit (5): it isn't running, so uninstall goes on.
    place.fail(&format!("--user stop {UNIT}"), 5);
    place.ok("one", &["uninstall"]);
    assert!(!place.file().exists());
    // Any other failure stops it, and the file stays.
    place.ok("one", &["install"]);
    place.fail(&format!("--user stop {UNIT}"), 1);
    assert_eq!(place.armctl("one", &["uninstall"]).status.code(), Some(1));
    assert!(place.file().exists());
}

/// A daemon in-process on a socket of its own.
fn in_process(
    root: &Path,
) -> (
    tokio::runtime::Runtime,
    armageddond::daemon::Running,
    PathBuf,
) {
    let run = root.join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = run.join("api.sock");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let running = runtime
        .block_on(Daemon::start(Config {
            data_dir: root.join("data"),
            socket: socket.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
            secrets: Arc::new(MemorySecrets::new()),
            timer: Arc::new(SystemTimer),
            app_path: None,
            tuning: Tuning::default(),
        }))
        .unwrap();
    (runtime, running, socket)
}

#[test]
fn status_says_whether_it_is_installed_and_running_and_the_socket_answers() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        let name = if os == Os::Linux {
            UNIT.to_owned()
        } else {
            LABEL.to_owned()
        };
        let nobody = place.path("nobody.sock");
        // Not installed.
        let plain = place.status(&nobody, false);
        assert_eq!(
            plain,
            format!(
                "service  not installed ({name}): `armctl service install` sets it up\n\
                 socket   doesn't answer ({})\n",
                nobody.display()
            )
        );
        let json: Value = serde_json::from_str(&place.status(&nobody, true)).unwrap();
        assert_eq!(json["installed"], false);
        assert_eq!(json["state"], "not installed");
        assert_eq!(json["answers"], false);
        // Installed, stopped by a config it can't use.
        place.ok("one", &["install"]);
        place.set_state(match os {
            Os::Linux => "ExecMainStatus=78\nActiveState=failed\n",
            Os::Macos => "gui/501/armageddon.daemon = {\n\tstate = not running\n\tlast exit code = 78: EX_CONFIG\n}\n",
        });
        let plain = place.status(&nobody, false);
        let daemon = place.daemon("one").canonicalize().unwrap();
        assert_eq!(
            plain,
            format!(
                "service  installed, stopped: it exited 78, a configuration it can't use ({name}): \
                 {} says why. Mend it, then `armctl service install`\n\
                 file     {}\n\
                 daemon   {}\n\
                 socket   doesn't answer ({})\n",
                place.log_pointer(),
                place.file().display(),
                daemon.display(),
                nobody.display()
            )
        );
        let json: Value = serde_json::from_str(&place.status(&nobody, true)).unwrap();
        assert_eq!(json["state"], "stopped");
        assert_eq!(json["last_exit"], 78);
        assert_eq!(json["meaning"], "a configuration it can't use");
        assert_eq!(json["why"], Value::Null);
        assert_eq!(
            json["next"],
            format!(
                "{} says why. Mend it, then `armctl service install`",
                place.log_pointer()
            )
        );
        // Running, its socket answering.
        place.set_state(match os {
            Os::Linux => "ExecMainStatus=0\nActiveState=active\n",
            Os::Macos => "gui/501/armageddon.daemon = {\n\tstate = running\n\tlast exit code = (never exited)\n}\n",
        });
        let (runtime, running, socket) = in_process(place.root.path());
        let plain = place.status(&socket, false);
        assert!(
            plain.starts_with(&format!("service  installed, running ({name})\n")),
            "{plain}"
        );
        assert!(
            plain.ends_with(&format!("socket   answers ({})\n", socket.display())),
            "{plain}"
        );
        let json: Value = serde_json::from_str(&place.status(&socket, true)).unwrap();
        assert_eq!(json["next"], Value::Null);
        assert_eq!(json["installed"], true);
        assert_eq!(json["ours"], true);
        assert_eq!(json["name"], name.as_str());
        assert_eq!(json["file"], place.file().display().to_string());
        assert_eq!(json["daemon"], daemon.display().to_string());
        assert_eq!(json["daemon_exists"], true);
        assert_eq!(json["state"], "running");
        assert_eq!(json["last_exit"], Value::Null);
        assert_eq!(json["answers"], true);
        runtime.block_on(running.stop());
        // The binary moved away since install.
        std::fs::remove_file(&daemon).unwrap();
        let plain = place.status(&socket, false);
        assert!(
            plain.contains(&format!(
                "daemon   {} isn't there any more: `armctl service install` points the service at \
                 the one beside armctl\n",
                daemon.display()
            )),
            "{plain}"
        );
        let json: Value = serde_json::from_str(&place.status(&socket, true)).unwrap();
        assert_eq!(json["daemon_exists"], false);
    }
}

#[test]
fn the_unit_passes_systemd_analyze_verify() {
    let Ok(analyze) = which("systemd-analyze") else {
        eprintln!("no systemd-analyze here: skipped");
        return;
    };
    let place = Place::new(Os::Linux);
    // A path with what a unit must escape (`%`), or must leave as it is (`$`).
    let odd = place.path("a b 100% $HOME;&");
    std::fs::create_dir(&odd).unwrap();
    let daemon = odd.join("armageddond");
    executable(&daemon, "#!/bin/sh\nexit 0\n");
    let output = place.armctl_at(&daemon, &["install"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let file = std::fs::read_to_string(place.file()).unwrap();
    assert!(file.contains("100%% $HOME;&"), "{file}");
    // It reads the file alone and installs nothing.
    let output = Command::new(analyze)
        .arg("verify")
        .arg(place.file())
        .env("HOME", place.home())
        .output()
        .unwrap();
    let said = text(&output.stderr);
    assert!(output.status.success(), "{said}");
    assert!(!said.contains(UNIT), "{said}");
}

fn which(name: &str) -> Result<PathBuf, ()> {
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|folder| folder.join(name))
        .find(|path| path.is_file())
        .ok_or(())
}

#[test]
fn status_says_what_helps_next_for_each_way_it_stopped() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        place.ok("one", &["install"]);
        let name = os.name();
        let log = place.log_pointer();
        // 69, with no config.toml: the default port.
        place.set_state(&stopped(os, 69));
        assert_eq!(
            place.service_line(),
            format!(
                "service  installed, stopped: it exited 69, another daemon has its data folder or \
                 socket, or port 47821 is taken ({name}): {log} says which. Once it's free, \
                 `armctl service install`"
            )
        );
        // The port config.toml names.
        std::fs::create_dir_all(place.config().parent().unwrap()).unwrap();
        std::fs::write(place.config(), "port = 47999\n").unwrap();
        let line = place.service_line();
        assert!(line.contains("or port 47999 is taken"), "{line}");
        // A config.toml it can't read: no port named.
        std::fs::write(place.config(), "colour = 1\n").unwrap();
        let line = place.service_line();
        assert!(line.contains("or its port is taken"), "{line}");
        let json: Value = serde_json::from_str(&place.status(&place.path("x"), true)).unwrap();
        assert_eq!(
            json["next"],
            format!("{log} says which. Once it's free, `armctl service install`")
        );
        // 203: systemd's own, on Linux.
        place.set_state(&stopped(os, 203));
        let line = place.service_line();
        match os {
            Os::Linux => assert_eq!(
                line,
                format!(
                    "service  installed, stopped: it exited 203, systemd couldn't run the program \
                     ({name}); `armctl service install` points it at the daemon beside armctl"
                )
            ),
            Os::Macos => assert_eq!(
                line,
                format!(
                    "service  installed, stopped: it exited 203 ({name}); `armctl service \
                     install` starts it"
                )
            ),
        }
        // 70: starting it again may help.
        place.set_state(&stopped(os, 70));
        let line = place.service_line();
        assert!(
            line.ends_with("; `armctl service install` starts it"),
            "{line}"
        );
    }
}

#[test]
fn status_gives_the_daemon_s_own_reason_from_its_exit_file_cleaned_and_masked() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        place.ok("one", &["install"]);
        let name = os.name();
        let token = armageddon_core::token::Token::generate().unwrap();
        let why = format!(
            "/x/config.toml: `colour` isn't a key it knows\u{1b}[2J\nnext {}{}",
            token.expose(),
            "y".repeat(400)
        );
        place.exit_note(&note(78, &why));
        // How the service records the stop: the same 78 under systemd; under launchd the 0 the
        // daemon chose.
        place.set_state(&stopped(os, if os == Os::Linux { 78 } else { 0 }));
        let line = place.service_line();
        assert!(
            line.starts_with(&format!(
                "service  installed, stopped: it exited 78, a configuration it can't use ({name}): \
                 /x/config.toml: `colour` isn't a key it knows"
            )),
            "{line}"
        );
        assert!(
            line.ends_with(". Mend it, then `armctl service install`"),
            "{line}"
        );
        assert!(!line.contains('\u{1b}'), "{line:?}");
        assert!(!line.contains(token.expose()), "{line}");
        assert!(line.contains("armb_[redacted]"), "{line}");
        let json: Value = serde_json::from_str(&place.status(&place.path("x"), true)).unwrap();
        assert_eq!(json["last_exit"], 78);
        let shown = json["why"].as_str().unwrap();
        assert!(shown.chars().count() <= 300, "{shown}");
        assert!(!shown.contains(token.expose()), "{shown}");
        // 69 from the file.
        place.exit_note(&note(
            69,
            "another daemon is running: /d/armageddon.lock is held",
        ));
        place.set_state(&stopped(os, if os == Os::Linux { 69 } else { 0 }));
        assert_eq!(
            place.service_line(),
            format!(
                "service  installed, stopped: it exited 69, another daemon has its data folder or \
                 socket, or port 47821 is taken ({name}): another daemon is running: \
                 /d/armageddon.lock is held. Once it's free, `armctl service install`"
            )
        );
        // Half written, a field missing, or not 78 or 69: as if there were none.
        for broken in [
            r#"{"exit":78,"why":"half"#.to_owned(),
            r#"{"exit":78,"at":"2026-12-16T10:00:00Z"}"#.to_owned(),
            note(70, "x"),
        ] {
            place.exit_note(&broken);
            place.set_state(&stopped(os, if os == Os::Linux { 78 } else { 0 }));
            let line = place.service_line();
            match os {
                Os::Linux => assert!(
                    line.ends_with(&format!(
                        "({name}): {} says why. Mend it, then `armctl service install`",
                        place.log_pointer()
                    )),
                    "{broken}: {line}"
                ),
                // launchd's 0 with no note: a stop, nothing more.
                Os::Macos => assert_eq!(
                    line,
                    format!(
                        "service  installed, stopped ({name}); `armctl service install` starts it"
                    ),
                    "{broken}"
                ),
            }
        }
    }
}

#[test]
fn an_exit_file_from_an_earlier_failure_is_never_the_reason_for_a_later_stop() {
    for os in [Os::Linux, Os::Macos] {
        let place = Place::new(os);
        place.ok("one", &["install"]);
        let name = os.name();
        place.exit_note(&note(78, "/x/config.toml: `colour` isn't a key it knows"));
        let plain_stop =
            format!("service  installed, stopped ({name}); `armctl service install` starts it");
        // Stopped by a signal since: systemd's 0, or launchd's word for the signal.
        place.set_state(&match os {
            Os::Linux => "ExecMainStatus=0\nActiveState=inactive\n".to_owned(),
            Os::Macos => stopped(os, 15),
        });
        let line = place.service_line();
        assert!(!line.contains("colour"), "{line}");
        if os == Os::Linux {
            assert_eq!(line, plain_stop);
        }
        // Another failure since, of another code: its own words, not the file's.
        place.set_state(&match os {
            Os::Linux => stopped(os, 69),
            Os::Macos => stopped(os, 70),
        });
        let line = place.service_line();
        assert!(!line.contains("colour"), "{line}");
        // Running: no reason, no step.
        place.set_state(running(os));
        let line = place.service_line();
        assert_eq!(line, format!("service  installed, running ({name})"));
        // Started again since, its last exit the file's own: systemd starting it after the 78,
        // or launchd running it after the 0.
        place.set_state(match os {
            Os::Linux => "ExecMainStatus=78\nActiveState=activating\n",
            Os::Macos => {
                "gui/501/armageddon.daemon = {\n\tstate = running\n\tlast exit code = 0\n}\n"
            }
        });
        let line = place.service_line();
        let state = if os == Os::Linux {
            "starting"
        } else {
            "running"
        };
        assert_eq!(line, format!("service  installed, {state} ({name})"));
        // Uninstalled: not installed, and nothing of the file.
        place.ok("one", &["uninstall"]);
        place.set_state(&stopped(os, if os == Os::Linux { 78 } else { 0 }));
        let line = place.service_line();
        assert_eq!(
            line,
            format!("service  not installed ({name}): `armctl service install` sets it up")
        );
    }
}

const INSTALL: &[&str] = &["install", "--if-missing"];

impl Place {
    fn matching(&self) -> String {
        match self.os {
            Os::Linux => format!(
                "LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={}\nDropInPaths=\nNeedDaemonReload=no\n",
                self.file().display()
            ),
            Os::Macos => format!(
                "path = {}\nprogram = {}\nstate = not running\n",
                self.file().display(),
                self.daemon("one").display()
            ),
        }
    }

    fn prepare(&self) {
        if self.os == Os::Linux {
            self.set_state(
                "LoadState=not-found\nActiveState=inactive\nFragmentPath=\nDropInPaths=\n",
            );
            std::fs::write(
                self.path("loaded"),
                self.matching().replace("=enabled", "=disabled"),
            )
            .unwrap();
            std::fs::write(self.path("enabled"), self.matching()).unwrap();
        }
    }

    fn start_call(&self) -> String {
        match self.os {
            Os::Linux => format!("--user start {UNIT}"),
            Os::Macos => format!("kickstart gui/{}/{LABEL}", uid()),
        }
    }

    fn changes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|s| !s.starts_with("--user show ") && !s.starts_with("print"))
            .collect()
    }
}

#[test]
fn guarded_app_offers_setup_only_when_missing_or_disabled() {
    use std::process::Stdio;
    for os in [Os::Linux, Os::Macos] {
        let p = Place::new(os);
        let request = || {
            let mut child = p
                .command(&p.daemon("one"), &["start", "--from-app"])
                .stdin(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let _connected = child.stdin.take().unwrap();
            child.wait().unwrap().code()
        };
        assert_eq!(request(), Some(3));
        p.prepare();
        p.ok("one", INSTALL);
        p.set_state("unrecognized");
        assert_eq!(request(), Some(1));
        p.set_state(&p.matching());
        assert_eq!(request(), Some(0));
        if os == Os::Linux {
            p.set_state(&p.matching().replace("=enabled", "=disabled"));
        } else {
            std::fs::remove_file(p.path("state")).unwrap();
        }
        assert_eq!(request(), Some(3));
    }
}

#[test]
fn guarded_start_only_starts_the_matching_enabled_service() {
    for os in [Os::Linux, Os::Macos] {
        let p = Place::new(os);
        p.prepare();
        assert!(!p.armctl("one", &["start"]).status.success());
        assert!(!p.file().exists());
        assert!(p.calls().is_empty());
        p.ok("one", INSTALL);
        let expected = match os {
            Os::Linux => vec![
                "--user daemon-reload".to_string(),
                format!("--user enable {UNIT}"),
                p.start_call(),
            ],
            Os::Macos => vec![format!("bootstrap gui/{} {}", uid(), p.file().display())],
        };
        assert_eq!(p.changes(), expected);
        let before = mtime(&p.file());
        p.set_state(&p.matching());
        p.ok("one", &["start"]);
        let mut all = expected.clone();
        all.push(p.start_call());
        assert_eq!(p.changes(), all);
        let running = p
            .matching()
            .replace("inactive", "active")
            .replace("not running", "running");
        p.set_state(&running);
        p.ok("one", &["start"]);
        p.ok("one", INSTALL);
        assert_eq!(p.changes(), all);
        assert_eq!(before, mtime(&p.file()));
    }
}

#[test]
fn guarded_install_recovers_after_a_partial_install_only_with_new_consent() {
    for os in [Os::Linux, Os::Macos] {
        let p = Place::new(os);
        p.prepare();
        let operation = match os {
            Os::Linux => format!("--user enable {UNIT}"),
            Os::Macos => format!("bootstrap gui/{} {}", uid(), p.file().display()),
        };
        p.fail(&operation, 1);
        assert!(!p.armctl("one", INSTALL).status.success());
        let original = mtime(&p.file());
        let changes = p.changes();
        assert_eq!(changes.last(), Some(&operation));
        assert!(!p.armctl("one", &["start"]).status.success());
        assert_eq!(p.changes(), changes);
        std::fs::write(p.path("fail"), "").unwrap();
        p.ok("one", INSTALL);
        assert_eq!(p.changes().iter().filter(|c| **c == operation).count(), 2);
        assert_eq!(mtime(&p.file()), original);
    }
}

#[test]
fn guarded_service_refuses_other_files_links_and_manager_overrides() {
    for os in [Os::Linux, Os::Macos] {
        let p = Place::new(os);
        p.ok("one", &["install"]);
        let changes = p.changes();
        let original = std::fs::read(p.file()).unwrap();
        p.set_state(&p.matching());
        for args in [INSTALL, &["start"]] {
            assert!(!p.armctl("two", args).status.success());
        }
        for state in [
            String::new(),
            p.matching().replace(p.file().to_str().unwrap(), "/other"),
            p.matching()
                .replace("DropInPaths=", "DropInPaths=/other")
                .replace("program = ", "program = /other"),
            p.matching()
                .replace("NeedDaemonReload=no", "NeedDaemonReload=yes")
                .replace("not running", "unknown"),
        ] {
            p.set_state(&state);
            for args in [INSTALL, &["start"]] {
                assert!(!p.armctl("one", args).status.success(), "{state}");
            }
        }
        p.set_state(&p.matching());
        if os == Os::Macos {
            std::fs::write(
                p.path("disabled"),
                "disabled services = {\n \"armageddon.daemon\" => disabled\n}",
            )
            .unwrap();
            assert!(!p.armctl("one", &["start"]).status.success());
            std::fs::remove_file(p.path("disabled")).unwrap();
        }
        assert_eq!(std::fs::read(p.file()).unwrap(), original);
        std::fs::rename(p.file(), p.path("other")).unwrap();
        std::os::unix::fs::symlink(p.path("other"), p.file()).unwrap();
        assert!(!p.armctl("one", &["start"]).status.success());
        assert!(!p.armctl("one", INSTALL).status.success());
        assert!(p.file().is_symlink());
        std::fs::remove_file(p.file()).unwrap();
        std::fs::write(p.file(), "private").unwrap();
        assert!(!p.armctl("one", INSTALL).status.success());
        assert_eq!(std::fs::read(p.file()).unwrap(), b"private");
        assert_eq!(p.changes(), changes);
    }
}

#[test]
fn guarded_service_leaves_an_answering_manual_daemon_alone() {
    for os in [Os::Linux, Os::Macos] {
        let p = Place::new(os);
        let _listener = std::os::unix::net::UnixListener::bind(p.path("s")).unwrap();
        p.ok("one", &["start"]);
        p.ok("one", INSTALL);
        assert!(p.calls().is_empty());
        assert!(!p.file().exists());
    }
}

#[test]
fn guarded_start_cancels_a_held_manager_when_the_app_disappears() {
    use std::io::Read as _;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let p = Place::new(Os::Linux);
    p.ok("one", &["install"]);
    let path = p.path("bin/systemctl");
    let mut cmd = p.command(&p.daemon("one"), &["start", "--from-app"]);
    // A pipe inherited by the stand-in tells the test exactly when the query started.
    let (mut read, write) = std::os::unix::net::UnixStream::pair().unwrap();
    read.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;
    let fd = write.as_raw_fd();
    #[allow(unsafe_code)]
    // SAFETY: the socket is held until spawn completes, dup2 is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(fd, 9) < 0 || libc::fcntl(9, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    executable(&path, "#!/bin/sh\nprintf x >&9\nexec /bin/sleep 20\n");
    let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
    drop(write);
    read.read_exact(&mut [0]).unwrap();
    let since = Instant::now();
    drop(child.stdin.take());
    assert!(!child.wait().unwrap().success());
    assert_eq!(
        read.read(&mut [0]).unwrap(),
        0,
        "manager must have exited too"
    );
    assert!(since.elapsed() < Duration::from_secs(3));
}
