//! One copy holds a bridge's state folder (SPEC §7.2): the test binary runs itself as a bridge
//! (`sdk::run`) on one folder, then as a second copy, which exits `75` having changed nothing,
//! then, once the first is killed, as a third, which takes the folder.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{
    self, Bridge, Configured, Ctx, Describe, EX_TEMPFAIL, Settings, VAR_BRIDGE_ID, VAR_PROTOCOL,
    VAR_STATE_DIR, VAR_TOKEN, VAR_URL,
};
use support::*;

const CHILD: &str = "ARMAGEDDON_TEST_SDK_LOCK_CHILD";
const WITHIN: Duration = Duration::from_secs(30);

/// The child: once configured, pushes an event every 100 ms, for a minute at most.
struct Ticker;

static TICKING: AtomicBool = AtomicBool::new(false);

impl Bridge for Ticker {
    fn describe(&self) -> Describe {
        Describe::new("Ticker", "1.0.0", "echo").event_kinds(["message.channel"])
    }

    async fn configure(&self, _settings: &Settings, ctx: &Ctx) -> Configured {
        if !TICKING.swap(true, Ordering::SeqCst) {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                for n in 1..=600 {
                    let _ = ctx.push_events(vec![event(n)]).await;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            });
        }
        Configured::needs_settings("Nothing to set")
    }
}

/// The child's half; passes at once in the parent.
#[test]
fn child_bridge() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let code = runtime.block_on(sdk::run(Ticker));
    let number = (0..=255u8)
        .find(|n| ExitCode::from(*n) == code)
        .unwrap_or(1);
    #[allow(clippy::exit)] // The child ends as `sdk::run` said, with its exit code.
    std::process::exit(i32::from(number));
}

/// A bridge process the test started, killed by its PID if the test ends first.
struct Bridged {
    child: Child,
    stderr: Arc<Mutex<Vec<String>>>,
}

impl Drop for Bridged {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Bridged {
    fn start(daemon: &FakeDaemon, dir: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child_bridge", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env(VAR_URL, &daemon.url)
            .env(VAR_BRIDGE_ID, "echo")
            .env(VAR_TOKEN, TOKEN)
            .env(VAR_PROTOCOL, "1")
            .env(VAR_STATE_DIR, dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let err = child.stderr.take().unwrap();
        let lines = stderr.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines() {
                let Ok(line) = line else { break };
                lines.lock().unwrap().push(line);
            }
        });
        Self { child, stderr }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Its exit code, once it has exited, within the deadline.
    async fn exit_code(&mut self) -> Option<i32> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(
                start.elapsed() < WITHIN,
                "the child didn't exit; its stderr: {:?}",
                self.stderr.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Sends `signal` to `pid`, a process this test started.
fn signal(pid: u32, signal: &str) {
    let sent = Command::new("kill")
        .args([format!("-{signal}"), pid.to_string()])
        .status()
        .unwrap();
    assert!(sent.success(), "kill -{signal} {pid}");
}

/// Waits until the folder's lock names `pid`: its content, not its existence.
async fn held_by(dir: &Path, pid: u32) {
    let start = Instant::now();
    let want = format!("{pid}\n");
    while std::fs::read_to_string(dir.join("lock")).ok().as_deref() != Some(want.as_str()) {
        assert!(start.elapsed() < WITHIN, "the lock never named {pid}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Every file under `dir`, with its bytes, in path order.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                out.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn a_second_copy_on_the_folder_exits_75_having_changed_nothing() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();

    let first = Bridged::start(&daemon, dir.path());
    held_by(dir.path(), first.pid()).await;
    daemon
        .wait_for(WITHIN, |seen| seen.iter().any(|s| s.path == "/v1/events"))
        .await;

    // The first, stopped, writes nothing while the second tries.
    signal(first.pid(), "STOP");
    let before = files(dir.path());
    assert!(before.len() > 1, "{before:?}");
    let mut second = Bridged::start(&daemon, dir.path());
    assert_eq!(second.exit_code().await, Some(i32::from(EX_TEMPFAIL)));
    // Its line, once the reader has it: the stream ended with the exit, so nothing follows.
    let start = Instant::now();
    while second.stderr.lock().unwrap().is_empty() {
        assert!(start.elapsed() < WITHIN, "the second copy said nothing");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *second.stderr.lock().unwrap(),
        [format!(
            "error another copy holds the state folder {} (pid {})",
            dir.path().display(),
            first.pid()
        )]
    );
    assert_eq!(
        files(dir.path()),
        before,
        "the second copy changed the folder"
    );

    // The first goes on.
    signal(first.pid(), "CONT");
    let pushed = daemon.event_ids().len();
    daemon
        .wait_for(WITHIN, |seen| {
            seen.iter()
                .filter(|s| s.path == "/v1/events")
                .flat_map(Seen::event_ids)
                .count()
                > pushed
        })
        .await;

    // Killed, it lets the folder go: a third copy takes it, and says hello.
    let mut first = first;
    first.child.kill().unwrap();
    first.child.wait().unwrap();
    let hellos = daemon.of("/v1/hello").len();
    let mut third = Bridged::start(&daemon, dir.path());
    held_by(dir.path(), third.pid()).await;
    daemon
        .wait_for(WITHIN, |seen| {
            seen.iter().filter(|s| s.path == "/v1/hello").count() > hellos
        })
        .await;
    assert!(
        third.child.try_wait().unwrap().is_none(),
        "{:?}",
        third.stderr
    );
}
