//! `armctl doctor --probe` stopped by a signal: it ends the claude it started, cleans up,
//! says what ran, and exits with 128 + the signal's number.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

#[allow(unsafe_code)]
fn signal(pid: u32, sig: libc::c_int) -> bool {
    // SAFETY: kill(2) takes no pointers; the pids here are of processes this test started.
    unsafe { libc::kill(pid as libc::pid_t, sig) == 0 }
}

fn alive(pid: u32) -> bool {
    signal(pid, 0)
}

/// Every file under `dir`, at any depth.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Ends what the test started if it fails part way: only pids not yet reaped or seen gone,
/// which no other process can have.
struct Reap(Vec<u32>);

impl Drop for Reap {
    fn drop(&mut self) {
        for p in &self.0 {
            signal(*p, libc::SIGKILL);
        }
    }
}

fn wait_for(limit: Duration, what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while !ok() {
        assert!(
            Instant::now() < until,
            "{what} didn't happen within {limit:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stopped_by(sig: libc::c_int, name: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let (home, data, log) = (base.join("claude"), base.join("data"), base.join("log"));
    fs::create_dir_all(&home).unwrap();
    let script = base.join("script.json");
    // Up, then hanging mid-turn; on SIGTERM it writes its transcript once more.
    fs::write(
        &script,
        json!({"flush_on_term_ms": 300, "turns": [[
            {"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION",
                      "tools": []}},
            "hang",
        ]]})
        .to_string(),
    )
    .unwrap();
    let mut armctl: Child = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(["doctor", "--probe", "--only", "mcp", "--claude"])
        .arg(env!("CARGO_BIN_EXE_armctl-fake-claude"))
        .arg("--data-dir")
        .arg(&data)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &base)
        .env("CLAUDE_CONFIG_DIR", &home)
        .env("FAKE_CLAUDE_LOG", &log)
        .env("FAKE_CLAUDE_SCRIPT", &script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reap = Reap(vec![armctl.id()]);
    let projects = home.join("projects");
    wait_for(Duration::from_secs(20), "the session's transcript", || {
        !files(&projects).is_empty()
    });
    let fake: u32 = fs::read_to_string(log.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    reap.0.push(fake);

    let t = Instant::now();
    assert!(signal(armctl.id(), sig));
    let mut status = None;
    wait_for(Duration::from_secs(10), "armctl's exit", || {
        status = armctl.try_wait().unwrap();
        status.is_some()
    });
    // Reaped: its number may be anyone's now.
    reap.0.retain(|p| *p != armctl.id());
    assert!(t.elapsed() < Duration::from_secs(10));
    let out = armctl.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(status.unwrap().code(), Some(128 + sig), "{stdout}");
    assert!(stdout.contains(&format!("by {name}")), "{stdout}");
    assert!(stdout.contains("cleanup                    ok"), "{stdout}");
    assert!(!alive(fake), "the fake claude is still running");
    // Gone, so its number may be anyone's now too.
    reap.0.clear();
    let probe = data.join("probe");
    assert!(
        files(&probe).is_empty() && fs::read_dir(&probe).unwrap().next().is_none(),
        "the run folder is still there"
    );
    assert_eq!(files(&projects), Vec::<PathBuf>::new(), "transcripts left");
}

#[test]
fn sigint_stops_the_probe_and_cleans_up() {
    stopped_by(libc::SIGINT, "SIGINT");
}

#[test]
fn sigterm_stops_the_probe_and_cleans_up() {
    stopped_by(libc::SIGTERM, "SIGTERM");
}

#[test]
fn a_signal_while_claude_reports_its_version_exits_130() {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let log = base.join("log");
    let mut armctl: Child = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(["doctor", "--probe", "--only", "mcp", "--claude"])
        .arg(env!("CARGO_BIN_EXE_armctl-fake-claude"))
        .arg("--data-dir")
        .arg(base.join("data"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &base)
        .env("FAKE_CLAUDE_LOG", &log)
        .env("FAKE_CLAUDE_VERSION_MS", "20000")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reap = Reap(vec![armctl.id()]);
    // The fake creates the file, then writes it: wait for a pid in it, not for the file.
    let mut version = None;
    wait_for(Duration::from_secs(20), "the version step", || {
        version = fs::read_to_string(log.join("version.pid"))
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok());
        version.is_some()
    });
    let version = version.unwrap();
    reap.0.push(version);
    assert!(signal(armctl.id(), libc::SIGINT));
    let mut status = None;
    wait_for(Duration::from_secs(10), "armctl's exit", || {
        status = armctl.try_wait().unwrap();
        status.is_some()
    });
    reap.0.retain(|p| *p != armctl.id());
    let out = armctl.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(status.unwrap().code(), Some(130), "{stdout}");
    assert!(
        stdout.contains("stopped                    by SIGINT"),
        "{stdout}"
    );
    wait_for(Duration::from_secs(5), "the version step's end", || {
        !alive(version)
    });
    reap.0.clear();
}
