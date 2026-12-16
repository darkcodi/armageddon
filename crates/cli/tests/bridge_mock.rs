//! `armctl bridge mock` as the daemon runs a bridge: under `ARMAGEDDON_*`, it says hello,
//! plays its history and scans, takes a queued outcome, and a `SIGTERM` ends it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use armageddon_bridge::testing::{FakeDaemon, TOKEN};
use serde_json::{Value, json};

const DANA: &str = "slack:msg:C0123:1734259200.000100";
const WITHIN: Duration = Duration::from_secs(30);

#[allow(unsafe_code)]
fn terminate(child: &Child) {
    // SAFETY: kill(2) takes no pointers; the pid is of the child this test started.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
}

/// The mock, killed if the test fails part way.
struct Running(Option<Child>);

impl Running {
    fn start(daemon: &FakeDaemon, dir: &Path, args: &[&str]) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_armctl"))
            .args(["bridge", "mock"])
            .args(args)
            .env("ARMAGEDDON_URL", &daemon.url)
            .env("ARMAGEDDON_BRIDGE_ID", "echo")
            .env("ARMAGEDDON_TOKEN", TOKEN)
            .env("ARMAGEDDON_PROTOCOL", "1")
            .env("ARMAGEDDON_STATE_DIR", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self(Some(child))
    }

    /// Sends `SIGTERM` and waits for the exit, at most 10 s (SPEC §7.2).
    fn stop(mut self) -> Output {
        let child = self.0.take().unwrap();
        terminate(&child);
        finish(child, Duration::from_secs(10))
    }

    /// Waits for it to end by itself.
    fn ended(mut self) -> Output {
        finish(self.0.take().unwrap(), WITHIN)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn finish(mut child: Child, within: Duration) -> Output {
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > within {
            let _ = child.kill();
            panic!("still running after {within:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn items(daemon: &FakeDaemon, path: &str, field: &str) -> Vec<Value> {
    daemon
        .of(path)
        .iter()
        .flat_map(|s| s.body[field].as_array().cloned().unwrap_or_default())
        .collect()
}

fn history(daemon: &FakeDaemon) -> Vec<Value> {
    items(daemon, "/v1/scans", "scans")
        .into_iter()
        .filter(|r| r["scan_id"].as_str().unwrap().starts_with('h'))
        .collect()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WITHIN, "waited for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn at(value: &Value) -> jiff::Timestamp {
    value.as_str().unwrap().parse().unwrap()
}

/// On the system clock the story is moved to now; a queued outcome is taken; `SIGTERM` ends
/// it.
#[tokio::test(flavor = "multi_thread")]
async fn the_mock_runs_as_a_bridge_until_sigterm() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let queued = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(["bridge", "mock-next", "--state-dir"])
        .arg(dir.path())
        .args(["message.reply", "failed:upstream_error:Slack answered 500"])
        .output()
        .unwrap();
    assert!(queued.status.success(), "{queued:?}");

    let started = jiff::Timestamp::now();
    let mock = Running::start(&daemon, dir.path(), &["--scenario", "slack"]);
    until("the history", || history(&daemon).len() == 96).await;
    let hello = daemon.of("/v1/hello").remove(0).body;
    assert_eq!(hello["bridge"]["name"], "slack-bridge");
    // Dana's 10:00 is 1 h 24 min before the story's now, which is the start.
    let dana = items(&daemon, "/v1/events", "events")
        .into_iter()
        .find(|e| e["id"] == DANA)
        .unwrap();
    let before = started.duration_since(at(&dana["occurred_at"]));
    assert!(
        (before.as_secs() - 84 * 60).abs() < 60,
        "{} before the start",
        before.as_secs()
    );

    let url = hello["base_url"].as_str().unwrap();
    let body = json!({
        "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C0001",
        "kind": "message.reply",
        "payload": {"in": DANA, "text": "On it"},
        "preconditions": {},
        "deadline": "2099-01-01T00:00:00Z"
    });
    let answer = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{url}/v1/actions"))
        .bearer_auth(TOKEN)
        .body(serde_json::to_vec(&body).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status().as_u16(), 202);
    until("the outcome", || !daemon.outcomes().is_empty()).await;
    let outcome = &daemon.outcomes()[0];
    assert_eq!(outcome["status"], "failed", "{outcome}");
    assert_eq!(outcome["error"]["message"], "Slack answered 500");

    let output = mock.stop();
    assert!(output.status.success(), "{output:?}");
}

/// With `--now`, the story is played at its own times; and `--now` again on that folder is
/// refused, in words, as what a restart can't mend.
#[tokio::test(flavor = "multi_thread")]
async fn with_now_the_story_plays_at_its_times_on_a_fresh_folder_only() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Running::start(
        &daemon,
        dir.path(),
        &["--scenario", "slack", "--now", "11:24"],
    );
    until("the history", || history(&daemon).len() == 96).await;
    let dana = items(&daemon, "/v1/events", "events")
        .into_iter()
        .find(|e| e["id"] == DANA)
        .unwrap();
    assert_eq!(dana["occurred_at"], "2026-12-15T10:00:00Z");
    assert!(
        history(&daemon)
            .iter()
            .any(|r| r["window"]["to"] == "2026-12-15T11:23:00Z")
    );
    assert!(mock.stop().status.success());

    let again = Running::start(
        &daemon,
        dir.path(),
        &["--scenario", "slack", "--now", "11:24"],
    )
    .ended();
    assert_eq!(again.status.code(), Some(78), "{again:?}");
    let said = String::from_utf8_lossy(&again.stderr);
    assert!(
        said.contains("--now needs a fresh state folder; this one has a story at"),
        "{said}"
    );
}

/// An unknown scenario is refused with the built-in names.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_scenario_is_refused_with_the_names_there_are() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let refused = Running::start(&daemon, dir.path(), &["--scenario", "nope"]).ended();
    assert_eq!(refused.status.code(), Some(78));
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("slack, confluence"), "{said}");
    assert!(daemon.seen().is_empty());
}

/// An outcome for an action the scenario doesn't declare would never be used: refused, with
/// the kinds it has.
#[tokio::test(flavor = "multi_thread")]
async fn an_outcome_for_an_undeclared_kind_is_refused() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let args = [
        "--scenario",
        "slack",
        "--outcome",
        "message.rpely=failed:upstream_error",
    ];
    let refused = Running::start(&daemon, dir.path(), &args).ended();
    assert_eq!(refused.status.code(), Some(78), "{refused:?}");
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(
        said.contains("--outcome message.rpely: the scenario declares no such action; it has message.reply, message.react"),
        "{said}"
    );
    assert!(daemon.seen().is_empty());
}
