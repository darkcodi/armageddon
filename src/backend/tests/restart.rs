//! The coordinator in a process of its own: how it ends, and what the next start finds.
use super::{offline::until, *};
use rustix::process::{Pid, Signal, kill_process, kill_process_group, test_kill_process};
use std::{
    fs::{self, File, TryLockError},
    io::{BufRead, BufReader, Lines},
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command as Program, ExitStatus, Stdio},
};

const BRIDGE: &str = "test-bridge-command";
const MODE: &str = "ARMAGEDDON_TEST_APP";
// Whatever runs the tests may ignore some signals itself, as a background job does.
const START: &str = "
import os, signal, sys
for number in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
    signal.signal(number, signal.SIG_DFL)
if os.environ['ARMAGEDDON_TEST_APP'] == 'nohup':
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
os.execv(sys.argv[1], sys.argv[1:])
";

const AGENT: &str = r##"#!/usr/bin/env python3
import os, pathlib, sys, time
if "--version" in sys.argv:
    print("2.1.354 (Claude Code)")
    sys.exit()
settings = sys.argv[sys.argv.index("--mcp-config") + 1]
(pathlib.Path.home() / "started").write_text(f"{os.getpid()} {settings}\n")
time.sleep(60)
"##;

fn token() {
    let token = protocol::token().unwrap();
    let entry = bridges::entry(bridges::SERVICE, BRIDGE).unwrap();
    entry.set_password(&token).unwrap();
}
/// A profile with one bridge that hasn't run yet.
fn profile(mode: BridgeMode) -> tempfile::TempDir {
    let exe = std::env::current_exe().unwrap();
    let bridge = "--exact backend::protocol::tests::command_child";
    profile_with(mode, format!("'{}' {bridge}", exe.display()))
}
fn profile_with(mode: BridgeMode, address: String) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, old) = Store::open(dir.path()).unwrap();
    let mut state = old.clone();
    let id = state.id();
    state.connections.push(Connection {
        id,
        name: "Rooms".into(),
        source: Source::Protocol,
        credential: BRIDGE.into(),
        address,
        enabled: true,
        revision: 1,
        interval: 5,
        wire: Some(Box::new(Registration {
            mode,
            ..Default::default()
        })),
        ..Default::default()
    });
    store.commit(&old, &state).unwrap();
    dir
}
/// What a closing terminal sends. macOS doesn't tell whether an app without one, like the app in
/// these tests, was started with `nohup`, so there the signal keeps its usual effect.
fn hang_up() -> Option<(Signal, i32)> {
    cfg!(target_os = "linux").then_some((Signal::HUP, 129))
}
fn online(s: &State) -> bool {
    s.connections[0].wire.as_ref().unwrap().online
}

/// The app as far as it goes without a window. Like behind a hidden one, no frame is ever drawn.
#[test]
fn app() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    if mode == "late" {
        let (_running, ended) = tokio::sync::oneshot::channel();
        signals::watch(Arc::default(), ended, Duration::from_millis(100));
        println!("ready");
        loop {
            thread::park();
        }
    }
    token();
    let opened = Backend::start(Context::default());
    if mode == "closed" {
        // The window says why.
        assert!(opened.is_err());
        println!("ready");
        loop {
            thread::park();
        }
    }
    let (backend, _) = opened.unwrap();
    until(&backend, online);
    if mode == "agent" {
        let work = Command::Create {
            name: "Work".into(),
            first: "Look at it".into(),
        };
        assert!(backend.submit(work).is_ok());
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        eventually("no agent", || {
            fs::read_to_string(home.join("started")).is_ok_and(|t| t.ends_with('\n'))
        });
    }
    // Something can hold up the coordinator, like a credential store waiting for a password.
    let view = backend.update.clone();
    let stuck = ["slow", "stuck"].contains(&mode.as_str());
    let stuck = stuck.then(|| view.latest.lock().unwrap());
    let last = Command::Create {
        name: "Written last".into(),
        first: String::new(),
    };
    assert!(backend.submit(last).is_ok());
    println!("ready");
    while stuck.is_none() || !backend.closing.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(10));
    }
    println!("closing");
    if mode == "slow" {
        thread::sleep(Duration::from_millis(300));
        drop(stuck);
    }
    loop {
        thread::park();
    }
}

struct App {
    process: Child,
    output: Lines<BufReader<ChildStdout>>,
    dir: PathBuf,
}
impl App {
    fn open(dir: &Path, mode: &str) -> Self {
        // Nothing of the developer's account, like in `isolated_cli`.
        let home = dir.join("home");
        fs::create_dir(&home).unwrap();
        fs::write(home.join("claude"), AGENT).unwrap();
        fs::set_permissions(home.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        let mut process = Program::new("python3")
            .args(["-I", "-c", START])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "backend::tests::restart::app", "--nocapture"])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
            .env("HOME", home)
            .env(MODE, mode)
            .env("ARMAGEDDON_PROFILE", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = BufReader::new(process.stdout.take().unwrap()).lines();
        let mut app = Self {
            process,
            output,
            dir: dir.into(),
        };
        app.says("ready");
        app
    }
    fn says(&mut self, word: &str) {
        let mut lines = self.output.by_ref().map_while(Result::ok);
        assert!(
            lines.any(|l| l.contains(word)),
            "the app ended before it was {word}"
        );
    }
    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.process), signal).unwrap();
    }
    fn ended(&mut self) -> ExitStatus {
        let mut status = None;
        eventually("the app goes on", || {
            status = self.process.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }
    /// It stopped its bridge, saved everything and let the profile go.
    fn ended_well(&mut self, code: i32) {
        let status = self.ended();
        assert!(!self.bridge_runs(), "the bridge goes on after {status}");
        assert_eq!(status.code(), Some(code));
        let (_, state) = Store::open(&self.dir).unwrap();
        assert_eq!(state.streams.last().unwrap().name, "Written last");
    }
    fn bridge_runs(&self) -> bool {
        // A bridge holds its folder for as long as it lives.
        let lock = File::open(self.lock()).unwrap();
        matches!(lock.try_lock(), Err(TryLockError::WouldBlock))
    }
    fn lock(&self) -> PathBuf {
        self.dir.join("bridges").join(BRIDGE).join("lock")
    }
}
impl Drop for App {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        if self.lock().exists() && self.bridge_runs() {
            let pid = fs::read_to_string(self.lock()).unwrap();
            let pid = Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}
fn eventually(otherwise: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < end, "{otherwise}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn every_bridge_works_again_after_the_app_was_killed() {
    token();
    let custom = BridgeMode::Command;
    let built_in = BridgeMode::Builtin(Source::GitLab);
    for (mode, recorded) in [(custom, true), (custom, false), (built_in, true)] {
        let dir = profile(mode);
        let mut app = App::open(dir.path(), "");
        app.signal(Signal::KILL);
        app.ended();
        assert!(mode != custom || app.bridge_runs(), "nothing is left");
        if !recorded {
            // Earlier builds didn't write it down.
            fs::remove_dir_all(dir.path().join("processes")).unwrap();
        }
        let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
        until(&backend, |s| {
            let status = &s.connections[0].status;
            assert!(!status.contains("exited"), "{status}");
            online(s)
        });
    }
}

#[test]
fn a_copy_of_a_profile_leaves_the_bridges_of_the_running_app_alone() {
    token();
    let dir = profile(BridgeMode::Command);
    let app = App::open(dir.path(), "");
    let bridge = fs::read_to_string(app.lock()).unwrap();
    let copies = tempfile::tempdir().unwrap();
    let copy = copies.path().join("profile");
    // Nothing is half written while the app stands still.
    app.signal(Signal::STOP);
    let copied = Program::new("cp")
        .arg("-R")
        .args([dir.path(), &copy])
        .status();
    app.signal(Signal::CONT);
    assert!(copied.unwrap().success());
    let (backend, _) = Backend::open(Context::default(), &copy).unwrap();
    until(&backend, online);
    assert!(app.bridge_runs(), "the bridge was ended");
    assert_eq!(fs::read_to_string(app.lock()).unwrap(), bridge);
}

#[test]
fn a_built_in_bridge_ends_with_the_app() {
    let dir = profile(BridgeMode::Builtin(Source::GitLab));
    let mut app = App::open(dir.path(), "");
    assert!(app.bridge_runs());
    app.signal(Signal::KILL);
    app.ended();
    eventually("the bridge goes on", || !app.bridge_runs());
}

#[test]
fn ctrl_c_a_closed_terminal_and_kill_end_the_app_like_closing_its_window() {
    let signals = [(Signal::INT, 130), (Signal::TERM, 143)];
    for (signal, status) in signals.into_iter().chain(hang_up()) {
        let dir = profile(BridgeMode::Command);
        let mut app = App::open(dir.path(), "");
        app.signal(signal);
        app.ended_well(status);
    }
}

#[test]
fn ctrl_c_also_ends_an_app_whose_workspace_does_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let lock = File::create(dir.path().join("workspace.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut app = App::open(dir.path(), "closed");
    app.signal(Signal::INT);
    let status = app.ended();
    let by_signal = status.signal() == Some(libc::SIGINT);
    assert!(by_signal || status.code() == Some(130), "{status}");
}

#[test]
fn a_closing_terminal_or_a_logout_can_send_several_signals() {
    let dir = profile(BridgeMode::Command);
    let mut app = App::open(dir.path(), "slow");
    app.signal(Signal::TERM);
    app.says("closing");
    app.signal(hang_up().map_or(Signal::TERM, |(signal, _)| signal));
    app.signal(Signal::TERM);
    app.ended_well(143);
}

#[test]
fn a_second_ctrl_c_ends_the_app_at_once() {
    let dir = profile(BridgeMode::Command);
    let mut app = App::open(dir.path(), "stuck");
    app.signal(Signal::INT);
    app.says("closing");
    let at = Instant::now();
    app.signal(Signal::INT);
    assert_eq!(app.ended().code(), Some(130));
    assert!(at.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_coordinator_that_never_ends_does_not_keep_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path(), "late");
    app.signal(Signal::TERM);
    assert_eq!(app.ended().code(), Some(143));
}

#[test]
fn an_app_started_with_nohup_outlives_its_terminal() {
    let dir = profile(BridgeMode::Command);
    let mut app = App::open(dir.path(), "nohup");
    app.signal(Signal::HUP);
    app.signal(Signal::TERM);
    // The first signal decides.
    assert_eq!(app.ended().code(), Some(143));
}

#[test]
fn another_copy_of_a_bridge_is_not_a_matter_of_its_configuration() {
    token();
    let dir = profile_with(BridgeMode::Command, "/bin/sh -c 'exit 75'".into());
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    until(&backend, |s| {
        s.connections[0].status == "Another copy of this bridge is still running."
    });
}

// Its process and its settings, which can hold keys of the person's own tools.
#[test]
fn an_agent_at_work_ends_with_the_app() {
    let dir = profile(BridgeMode::Command);
    let mut app = App::open(dir.path(), "agent");
    let said = fs::read_to_string(dir.path().join("home/started")).unwrap();
    let (agent, settings) = said.trim().split_once(' ').unwrap();
    let agent = Pid::from_raw(agent.parse().unwrap()).unwrap();
    let folder = Path::new(settings).ancestors().nth(2).unwrap();
    assert!(
        folder.starts_with("/tmp/") && folder.join("settings").exists(),
        "{folder:?}"
    );
    assert!(test_kill_process(agent).is_ok() && Path::new(settings).exists());
    app.signal(Signal::TERM);
    app.ended_well(143);
    assert!(!folder.exists(), "{folder:?}");
    eventually("the agent goes on", || test_kill_process(agent).is_err());
}
