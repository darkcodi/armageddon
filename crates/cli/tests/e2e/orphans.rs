//! One copy of each bridge, whatever ended the daemon (SPEC §7.2): a daemon SIGKILLed outside a
//! service manager leaves its command bridge running; the next daemon on that folder ends it
//! before it starts the bridge again, so one copy runs, and its pushes land.
//!
//! The daemons here are this binary run again (`killed::daemon_process`), so a SIGKILL takes
//! nothing in-process with it. The bridges' processes are found by their state folder in /proc:
//! Linux only, as the rest of e2e.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::harness::{Api, DEADLINE, alive, armctl, signal, time};
use crate::killed::Process;

/// Every live process, whoever its parent, whose `ARMAGEDDON_STATE_DIR` is `state`: the copies
/// of one bridge.
fn copies(state: &Path) -> Vec<u32> {
    let wanted = format!("ARMAGEDDON_STATE_DIR={}", state.display());
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|env| {
                env.split(|b| *b == 0)
                    .any(|var| String::from_utf8_lossy(var) == wanted)
            })
        })
        .filter(|pid| alive(*pid))
        .collect()
}

/// The pid the bridge's lock names: the file's content.
fn holder(state: &Path) -> Option<u32> {
    std::fs::read_to_string(state.join("lock"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Ends, by pid, every copy of the bridge still running when the test ends, however it ends:
/// processes this test's daemons started on its own folder.
struct Copies(PathBuf);

impl Drop for Copies {
    fn drop(&mut self) {
        for pid in copies(&self.0) {
            signal(pid, "KILL");
        }
    }
}

async fn waited<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = f().await {
            return value;
        }
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The bridge says hello as one copy, whose pid its lock names: that pid.
async fn one_copy(api: &mut Api, state: &Path) -> u32 {
    waited("one copy, said hello", async || {
        let bridge = api.ok("bridges.get", json!({"id": "slack"})).await;
        let pid = holder(state)?;
        (bridge["status"]["state"] == "ok" && copies(state) == [pid]).then_some(pid)
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_daemon_s_bridge_is_ended_by_the_next_and_one_copy_runs() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::set_permissions(&run, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let socket = run.join("api.sock");
    let state = root.path().join("data/bridges/slack");
    let _copies = Copies(state.clone());

    let mut first = Process::start(root.path());
    let mut api = Api::connect(&socket).await;
    api.ok(
        "bridges.register",
        json!({"id": "slack", "name": "Slack", "mode": {"mode": "command",
               "program": armctl(), "args": ["bridge", "mock", "--scenario", "slack"]}}),
    )
    .await;
    let left = one_copy(&mut api, &state).await;
    drop(api);

    // Killed: its bridge lives on.
    signal(first.proc.pid(), "KILL");
    first.proc.0.wait().unwrap();
    assert!(alive(left), "the bridge went with the daemon");

    let second_started = Timestamp::now();
    let second = Process::start(root.path());
    let mut api = Api::connect(&socket).await;
    waited("the left copy to end", async || {
        (!alive(left)).then_some(())
    })
    .await;
    let now = one_copy(&mut api, &state).await;
    assert_ne!(now, left);

    // What the copy sends lands.
    api.ok(
        "bridges.scan_now",
        json!({"id": "slack", "scopes": ["channel:C0123"]}),
    )
    .await;
    waited(
        "a scan report after the second daemon started",
        async || {
            let coverage = api.ok("coverage", json!({"bridge": "slack"})).await;
            let scopes = coverage["scopes"].as_array()?;
            let scope = scopes.iter().find(|s| s["scope"] == "channel:C0123")?;
            let received = time(&scope["last_report"]["received_at"])?;
            (received > second_started).then_some(())
        },
    )
    .await;
    let log = api
        .ok("bridges.log", json!({"id": "slack", "limit": 200}))
        .await;
    let said = |kind: &str| {
        log["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l: &Value| l["event"]["kind"] == kind)
    };
    assert!(said("leftover_ended"), "{log}");
    assert!(!said("state_dir_held"), "{log}");
    assert_eq!(copies(&state), [now]);

    // The second daemon goes when `second` drops (SIGKILL, as the first), and its bridge with
    // `_copies`, declared before it.
    drop(second);
}
