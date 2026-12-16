//! What the peer check concludes in each case S4 asks about. Each test builds its
//! own directory with the daemon, the app and armctl side by side, as installed.
//!
//! Run with `cargo test --release -- --nocapture --test-threads 1` to see the figures.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::Value;

struct Setup {
    dir: tempfile::TempDir,
    socket: PathBuf,
    daemon: Child,
}

impl Setup {
    fn new(daemon_args: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        for name in ["armageddond", "armageddon", "armctl"] {
            let src = match name {
                "armageddond" => env!("CARGO_BIN_EXE_armageddond"),
                "armageddon" => env!("CARGO_BIN_EXE_armageddon"),
                _ => env!("CARGO_BIN_EXE_armctl"),
            };
            fs::copy(src, bin.join(name)).unwrap();
        }
        let socket = dir.path().join("run/api.sock");
        let mut daemon = Command::new(bin.join("armageddond"))
            .arg("--socket")
            .arg(&socket)
            .args(daemon_args)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut first)
            .unwrap();
        assert!(first.starts_with("listening"), "{first}");
        Self {
            dir,
            socket,
            daemon,
        }
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.dir.path().join("bin").join(name)
    }

    fn run(&self, exe: &Path, env: &[(&str, &str)], extra: &[&str]) -> Value {
        let out = Command::new(exe)
            .arg("--socket")
            .arg(&self.socket)
            .args(extra)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn caps(v: &Value) -> Vec<String> {
    v["hello"]["caps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_owned())
        .collect()
}

fn decided(v: &Value) -> bool {
    v["decide"]["decided"] == Value::Bool(true)
}

#[test]
fn the_app_gets_decide_and_armctl_does_not() {
    let s = Setup::new(&[]);
    let app = s.run(&s.bin("armageddon"), &[], &[]);
    assert_eq!(caps(&app), ["read", "operate", "decide"]);
    assert!(decided(&app));
    let ctl = s.run(&s.bin("armctl"), &[], &[]);
    assert_eq!(caps(&ctl), ["read", "operate"]);
    assert!(!decided(&ctl));
    assert_eq!(ctl["decide"]["error"], "forbidden");
}

#[test]
fn a_renamed_copy_is_other() {
    let s = Setup::new(&[]);
    let copy = s.bin("armageddon-copy");
    fs::copy(s.bin("armageddon"), &copy).unwrap();
    let v = s.run(&copy, &[], &[]);
    assert_eq!(v["hello"]["peer"]["by_path"], "other");
    assert_eq!(v["hello"]["peer"]["by_inode"], "other");
    assert!(!decided(&v));

    // Same name, another directory.
    let elsewhere = s.dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::copy(s.bin("armageddon"), elsewhere.join("armageddon")).unwrap();
    let v = s.run(&elsewhere.join("armageddon"), &[], &[]);
    assert_eq!(v["hello"]["peer"]["by_path"], "other");
    assert_eq!(v["hello"]["peer"]["by_inode"], "other");
}

#[test]
fn a_hard_link_fools_the_inode_check_but_not_the_path_check() {
    let s = Setup::new(&[]);
    let link = s.dir.path().join("innocent");
    fs::hard_link(s.bin("armageddon"), &link).unwrap();
    let v = s.run(&link, &[], &[]);
    assert_eq!(v["hello"]["peer"]["exe"], link.to_str().unwrap());
    assert_eq!(v["hello"]["peer"]["by_path"], "other");
    assert_eq!(v["hello"]["peer"]["by_inode"], "app");
}

/// An installer that replaces the binary (unlink or rename over it) while the app
/// runs: by path, the running app is refused `decide` until it restarts; by inode,
/// the *new* app is refused until the daemon restarts (or re-stats).
#[test]
fn a_running_app_whose_binary_was_replaced_is_refused() {
    for how in ["rename", "remove"] {
        let s = Setup::new(&[]);
        let mut app = Command::new(s.bin("armageddon"))
            .arg("--socket")
            .arg(&s.socket)
            .arg("--stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = app.stdin.take().unwrap();
        let mut output = BufReader::new(app.stdout.take().unwrap());
        let mut connect = || {
            writeln!(input, "connect").unwrap();
            let mut l = String::new();
            output.read_line(&mut l).unwrap();
            serde_json::from_str::<Value>(&l).unwrap()
        };
        assert!(decided(&connect()));

        let fresh = s.dir.path().join("armageddon.new");
        fs::copy(env!("CARGO_BIN_EXE_armageddon"), &fresh).unwrap();
        if how == "remove" {
            fs::remove_file(s.bin("armageddon")).unwrap();
        }
        fs::rename(&fresh, s.bin("armageddon")).unwrap();

        let v = connect();
        let exe = v["hello"]["peer"]["exe"].as_str().unwrap().to_owned();
        eprintln!("{how}: the running app's exe reads {exe:?}");
        assert!(exe.ends_with(" (deleted)"));
        assert_eq!(v["hello"]["peer"]["by_path"], "other");
        // It still runs the inode the daemon recorded at its start.
        assert_eq!(v["hello"]["peer"]["by_inode"], "app");
        assert!(!decided(&v));
        drop(input);
        app.wait().unwrap();

        // Restarted from the new binary: the daemon still knows the old inode, so
        // the path check passes and the inode check fails until the daemon restarts.
        let v = s.run(&s.bin("armageddon"), &[], &[]);
        eprintln!(
            "{how}: restarted app by_path {} by_inode {}",
            v["hello"]["peer"]["by_path"], v["hello"]["peer"]["by_inode"]
        );
        assert_eq!(v["hello"]["peer"]["by_path"], "app");
        assert_eq!(v["hello"]["peer"]["by_inode"], "other");
    }
}

/// The attacker connects, hands the connection to a helper, then execs the app.
fn exec_attack(s: &Setup, wait_ms: &str) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_attacker"))
        .arg("--socket")
        .arg(&s.socket)
        .arg("--app")
        .arg(s.bin("armageddon"))
        .arg("--helper")
        .arg(s.bin("armctl"))
        .args(["--wait-ms", wait_ms])
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn the_exec_attack_wins_when_the_check_waits_for_hello() {
    let s = Setup::new(&["--check-at", "hello"]);
    let v = exec_attack(&s, "100");
    assert_eq!(v["hello"]["peer"]["by_path"], "app");
    assert!(decided(&v), "{v}");
}

#[test]
fn the_exec_attack_loses_against_a_check_at_accept_unless_accept_is_slow() {
    let s = Setup::new(&[]);
    let trials = 50;
    let wins = (0..trials)
        .filter(|_| decided(&exec_attack(&s, "20")))
        .count();
    eprintln!("check at accept: the exec attack won {wins} of {trials}");
    assert!(wins < trials);

    let slow = Setup::new(&["--check-delay-ms", "50"]);
    let v = exec_attack(&slow, "100");
    assert!(decided(&v), "a daemon 50 ms slow to look is fooled: {v}");
}

#[test]
fn ld_preload_into_the_real_app_passes_and_shows_in_environ() {
    let s = Setup::new(&[]);
    let v = s.run(&s.bin("armageddon"), &[("LD_PRELOAD", "libm.so.6")], &[]);
    assert!(decided(&v));
    // (cargo test also sets LD_LIBRARY_PATH.)
    assert!(
        v["hello"]["peer"]["loader_env"]
            .as_array()
            .unwrap()
            .contains(&"LD_PRELOAD".into())
    );
}

#[test]
fn an_app_that_is_not_dumpable_hides_its_exe() {
    let s = Setup::new(&[]);
    let v = s.run(&s.bin("armageddon"), &[], &["--nodump"]);
    eprintln!("non-dumpable app: {}", v["hello"]["peer"]);
    assert!(v["hello"]["peer"]["exe"].is_null());
    assert!(!decided(&v));
}

#[test]
fn the_check_costs_microseconds() {
    let s = Setup::new(&[]);
    let mut costs: Vec<u64> = (0..2000)
        .map(|_| {
            let line = s4_api::hello_and_decide(UnixStream::connect(&s.socket).unwrap()).unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            v["hello"]["peer"]["cost_ns"].as_u64().unwrap()
        })
        .collect();
    costs.sort_unstable();
    eprintln!(
        "peer check over 2000 connections: p50 {} µs, p99 {} µs, max {} µs",
        costs[1000] / 1000,
        costs[1980] / 1000,
        costs[1999] / 1000
    );
    std::thread::sleep(Duration::from_millis(1));
}
