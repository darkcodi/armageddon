//! `armctl bridge mock` as the daemon runs a bridge: under `ARMAGEDDON_*`, it says hello,
//! plays its history and scans, takes a queued outcome, and a `SIGTERM` ends it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use armageddon_bridge::testing::{FakeDaemon, Reply, TOKEN};
use serde_json::{Value, json};

#[path = "../../daemon/tests/common/port.rs"]
mod port;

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
struct Running<'a> {
    child: Option<Child>,
    daemon: &'a FakeDaemon,
    dir: &'a Path,
}

impl<'a> Running<'a> {
    fn start(daemon: &'a FakeDaemon, dir: &'a Path, args: &[&str]) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_armctl"))
            .args(["bridge", "mock"])
            .args(args)
            // The tests run in parallel, each with a daemon runtime and a
            // separate mock runtime. Bound both without serializing the tests.
            .env("TOKIO_WORKER_THREADS", "2")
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
        Self {
            child: Some(child),
            daemon,
            dir,
        }
    }

    /// History is queued on disk before hello. Report sizes and counts only.
    /// Never include the environment, paths, child output or request contents.
    fn progress(&self) -> String {
        let queued_bytes: u64 = std::fs::read_dir(self.dir.join("outbox"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "seg"))
            .filter_map(|entry| entry.metadata().ok())
            .map(|meta| meta.len())
            .sum();
        format!(
            "outbox_bytes={queued_bytes} hellos={} history={} events={} outcomes={}",
            self.daemon.of("/v1/hello").len(),
            history(self.daemon).len(),
            self.daemon.event_ids().len(),
            self.daemon.outcomes().len()
        )
    }

    async fn until(&mut self, what: &str, mut done: impl FnMut() -> bool) -> Result<(), String> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                let output = self.child.take().unwrap().wait_with_output().unwrap();
                return Err(format!(
                    "mock exited ({status}, {}) waiting for {what} after {:?}, {}",
                    exit_reason(&output.stderr),
                    start.elapsed(),
                    self.progress()
                ));
            }
            if done() {
                return Ok(());
            }
            if start.elapsed() >= WITHIN {
                return Err(format!(
                    "mock still running after {WITHIN:?} waiting for {what}, {}",
                    self.progress()
                ));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Sends `SIGTERM` and waits for the exit, at most 10 s (SPEC §7.2).
    fn stop(mut self) -> Output {
        let child = self.child.take().unwrap();
        terminate(&child);
        finish(child, Duration::from_secs(10))
    }

    /// Waits for it to end by itself.
    fn ended(mut self) -> Output {
        finish(self.child.take().unwrap(), WITHIN)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn exit_reason(stderr: &[u8]) -> &'static str {
    let log = String::from_utf8_lossy(stderr);
    if log.contains("error can't serve on 127.0.0.1:") {
        "bind failure"
    } else if log.contains("the runtime can't start") || log.contains("spawn worker thread") {
        "runtime failure"
    } else if log.contains("panicked at") {
        "panic"
    } else {
        "other exit"
    }
}

fn finish(mut child: Child, within: Duration) -> Output {
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > within {
            let _ = child.kill();
            let _ = child.wait();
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

fn at(value: &Value) -> jiff::Timestamp {
    value.as_str().unwrap().parse().unwrap()
}

fn mock_next(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(["bridge", "mock-next", "--state-dir"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap()
}

/// On the system clock the story is moved to now; a queued outcome is taken; `SIGTERM` ends
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mock_runs_as_a_bridge_until_sigterm() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = jiff::Timestamp::now();
    let mut mock = Running::start(&daemon, dir.path(), &["--scenario", "slack"]);
    mock.until("the history", || history(&daemon).len() == 120)
        .await
        .unwrap();
    let queued = mock_next(
        dir.path(),
        &["message.reply", "failed:upstream_error:Slack answered 500"],
    );
    assert!(queued.status.success(), "{queued:?}");
    assert_eq!(
        String::from_utf8_lossy(&queued.stdout),
        "message.reply's next call fails with upstream_error\n",
        "what was queued, so a typo shows"
    );
    let hello = daemon.of("/v1/hello").remove(0).body;
    assert_eq!(hello["bridge"]["name"], "slack-bridge");
    // Dana's 09:21 is 2 h 3 min before the story's now, which is the start.
    let dana = items(&daemon, "/v1/events", "events")
        .into_iter()
        .find(|e| e["id"] == DANA)
        .unwrap();
    let before = started.duration_since(at(&dana["occurred_at"]));
    assert!(
        (before.as_secs() - 123 * 60).abs() < 60,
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
    mock.until("the outcome", || !daemon.outcomes().is_empty())
        .await
        .unwrap();
    let outcome = &daemon.outcomes()[0];
    assert_eq!(outcome["status"], "failed", "{outcome}");
    assert_eq!(outcome["error"]["message"], "Slack answered 500");

    let output = mock.stop();
    assert!(output.status.success(), "{output:?}");
}

/// What M4-e2e does from its own process while `armctl bridge mock` runs: it queues the next
/// outcome and reads the execution count in the state folder, and a reply that succeeded comes
/// back at the next scan as the account's own message, whose id is the receipt's ref (SPEC
/// §21.3). The scenario is slack's with #team-payments scanned every 2 s, so the next scan
/// comes soon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_process_queues_and_counts_and_a_reply_comes_back_as_mine() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let scenario = dir.path().join("slack-fast.toml");
    let slack = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/scenarios/slack.toml"),
    )
    .unwrap();
    let fast = slack.replacen(
        "label = \"#team-payments\"\nkind = \"channel\"\nevery = \"1m\"",
        "label = \"#team-payments\"\nkind = \"channel\"\nevery = \"2s\"",
        1,
    );
    assert_ne!(
        fast, slack,
        "the scope's interval is in the scenario as written"
    );
    std::fs::write(&scenario, fast).unwrap();
    let mut mock = Running::start(&daemon, &state, &["--scenario", scenario.to_str().unwrap()]);
    mock.until("hello", || !daemon.of("/v1/hello").is_empty())
        .await
        .unwrap();

    armageddon_mock::queue(
        &state,
        "message.reply",
        &armageddon_mock::Outcome::Succeeded,
    )
    .unwrap();
    let key = "act_01JFAX3K6Q0W8M9V2B7N4C0002";
    let url = daemon.of("/v1/hello").remove(0).body["base_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({
        "idempotency_key": key,
        "kind": "message.reply",
        "payload": {"in": DANA, "text": "Looking now", "text_format": "plain"},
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
    mock.until("the outcome", || !daemon.outcomes().is_empty())
        .await
        .unwrap();
    let outcome = daemon.outcomes().remove(0);
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    let made = outcome["receipt"]["ref"].as_str().unwrap().to_owned();
    let counted = armageddon_mock::executions(&state).unwrap();
    assert_eq!(counted.get(key), Some(&1), "{counted:?}");

    let mut found = None;
    mock.until("the reply at the next scan", || {
        found = items(&daemon, "/v1/events", "events")
            .into_iter()
            .find(|e| e["id"] == made.as_str());
        found.is_some()
    })
    .await
    .unwrap();
    let found = found.unwrap();
    assert_eq!(found["kind"], "message.thread_reply");
    assert_eq!(found["scope"], "channel:C0123");
    assert_eq!(found["actor"]["is_me"], true, "{found}");
    assert_eq!(found["text"], "Looking now");
    assert_eq!(
        armageddon_mock::executions(&state).unwrap().get(key),
        Some(&1)
    );

    let output = mock.stop();
    assert!(output.status.success(), "{output:?}");
}

/// The help names what a test in another process reads and writes in the state folder.
#[test]
fn the_help_names_the_mocks_files() {
    let help = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(["bridge", "mock", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success(), "{help:?}");
    let help = String::from_utf8_lossy(&help.stdout);
    for named in ["mock/", "executions.json", "next/<kind>/", "mock-next"] {
        assert!(help.contains(named), "{named} in {help}");
    }
}

/// With `--now`, the story is played at its own times; and `--now` again on that folder is
/// refused, in words, as what a restart can't mend.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_now_the_story_plays_at_its_times_on_a_fresh_folder_only() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mut mock = Running::start(
        &daemon,
        dir.path(),
        &["--scenario", "slack", "--now", "11:24"],
    );
    mock.until("the history", || history(&daemon).len() == 120)
        .await
        .unwrap();
    let dana = items(&daemon, "/v1/events", "events")
        .into_iter()
        .find(|e| e["id"] == DANA)
        .unwrap();
    assert_eq!(dana["occurred_at"], "2026-12-15T09:21:00Z");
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

/// An unknown scenario is refused with the built-in names, once; a mistake in a file is about
/// that file, with no names, and the parser's lines stay lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_scenario_is_refused_with_the_names_there_are() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let refused = Running::start(&daemon, dir.path(), &["--scenario", "nope"]).ended();
    assert_eq!(refused.status.code(), Some(78));
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        "error there is no scenario nope: the built-in ones are slack, jira, gitlab, splunk, \
         confluence\n"
    );

    let slack = include_str!("../../../fixtures/scenarios/slack.toml");
    let file = dir.path().join("colour.toml");
    std::fs::write(
        &file,
        slack.replacen("[bridge]\n", "[bridge]\ncolour = \"blue\"\n", 1),
    )
    .unwrap();
    let refused =
        Running::start(&daemon, dir.path(), &["--scenario", file.to_str().unwrap()]).ended();
    assert_eq!(refused.status.code(), Some(78));
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        "error bridge.colour: unknown field; it has name, version, system, account, \
         event_kinds, requests\n"
    );

    std::fs::write(&file, slack.replacen("now = ", "now = = ", 1)).unwrap();
    let refused =
        Running::start(&daemon, dir.path(), &["--scenario", file.to_str().unwrap()]).ended();
    assert_eq!(refused.status.code(), Some(78));
    let said = String::from_utf8_lossy(&refused.stderr);
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.len() > 2, "{said}");
    assert!(
        lines.iter().all(|l| l.starts_with("error ")),
        "each a line of the log: {said}"
    );
    assert!(!said.contains("built-in"), "{said}");
    assert!(daemon.seen().is_empty());
}

/// A state folder keeps its story: another scenario there is refused, with where the story is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_scenario_on_a_folder_with_a_story_is_refused() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mut mock = Running::start(&daemon, dir.path(), &["--scenario", "slack"]);
    mock.until("the history", || history(&daemon).len() == 120)
        .await
        .unwrap();
    assert!(mock.stop().status.success());

    let other = FakeDaemon::accepting().await;
    let refused = Running::start(&other, dir.path(), &["--scenario", "confluence"]).ended();
    assert_eq!(refused.status.code(), Some(78), "{refused:?}");
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        format!(
            "error --scenario confluence: this state folder has the story of slack at {}: play \
             that scenario, or use a fresh folder\n",
            dir.path().join("mock").display()
        )
    );
    assert!(other.seen().is_empty());
}

/// A scenario file's story is named by its file: changed since it started, or another
/// scenario playing there. The same text at another path is the same story (QA 158338f/01).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scenario_files_story_is_named_by_its_file() {
    let scratch = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(scratch.path()).unwrap();
    let mine = root.join("mine.toml");
    let slack = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/scenarios/slack.toml"),
    )
    .unwrap();
    std::fs::write(&mine, &slack).unwrap();
    let state = root.join("state");
    let daemon = FakeDaemon::accepting().await;
    let mut first = Running::start(&daemon, &state, &["--scenario", mine.to_str().unwrap()]);
    first
        .until("hello", || !daemon.of("/v1/hello").is_empty())
        .await
        .unwrap();
    assert!(first.stop().status.success());
    let at = state.join("mock");
    let refused_with = |args: &[&str]| {
        let other = unreached_daemon();
        let out = Running::start(&other, &state, args).ended();
        assert_eq!(out.status.code(), Some(78), "{out:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };

    // The same text at another path: the same story.
    let copy = root.join("copy.toml");
    std::fs::write(&copy, &slack).unwrap();
    let mut again = Running::start(&daemon, &state, &["--scenario", copy.to_str().unwrap()]);
    again
        .until("a second hello", || daemon.of("/v1/hello").len() >= 2)
        .await
        .unwrap();
    assert!(again.stop().status.success());

    std::fs::write(&mine, slack.replace("1.4.2", "9.9.9")).unwrap();
    assert_eq!(
        refused_with(&["--scenario", mine.to_str().unwrap()]),
        format!(
            "error --scenario {}: this state folder has the story of {} as it was when it \
             started; the file has changed since: use a fresh folder\n",
            mine.display(),
            mine.display()
        )
    );
    let file_story = format!(
        "this state folder has the story of a scenario file ({}) at {}: play that file, or use \
         a fresh folder\n",
        mine.display(),
        at.display()
    );
    assert_eq!(
        refused_with(&["--scenario", "slack"]),
        format!("error --scenario slack: {file_story}")
    );
    let other = root.join("other.toml");
    std::fs::write(&other, slack.replace("1.4.2", "2.0.0")).unwrap();
    assert_eq!(
        refused_with(&["--scenario", other.to_str().unwrap()]),
        format!("error --scenario {}: {file_story}", other.display())
    );

    // A folder from before the path was kept.
    let world = at.join("world.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&world).unwrap()).unwrap();
    assert_eq!(saved["path"], json!(mine.to_str().unwrap()));
    saved.as_object_mut().unwrap().remove("path");
    std::fs::write(&world, serde_json::to_vec(&saved).unwrap()).unwrap();
    assert_eq!(
        refused_with(&["--scenario", "slack"]),
        format!(
            "error --scenario slack: this state folder has the story of a scenario file at {}: \
             play that file, or use a fresh folder\n",
            at.display()
        )
    );
}

/// Starting settings the scenario's own checks refuse stop the mock with 78, naming the value;
/// nothing is written and no hello is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_settings_the_mock_refuses_stop_it() {
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("zero.toml");
    let slack = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/scenarios/slack.toml"),
    )
    .unwrap();
    let start = "interval_minutes = 5,";
    assert!(slack.contains(start));
    std::fs::write(&file, slack.replace(start, "interval_minutes = 0,")).unwrap();
    let daemon = FakeDaemon::accepting().await;
    let state = scratch.path().join("state");
    let out = Running::start(&daemon, &state, &["--scenario", file.to_str().unwrap()]).ended();
    assert_eq!(out.status.code(), Some(78), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "error the starting settings are refused: interval_minutes: at least 1\n"
    );
    assert!(!state.join("settings.json").exists());
    assert!(daemon.seen().is_empty());
}

/// A daemon nothing should reach: a refused mock ends before it says hello.
fn unreached_daemon() -> FakeDaemon {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(FakeDaemon::accepting())
    })
}

/// mock-next where no mock has run is refused, and makes nothing.
#[test]
fn mock_next_where_no_mock_has_run_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let nope = dir.path().join("nope-dir");
    let refused = mock_next(&nope, &["message.reply", "succeeded"]);
    assert_eq!(refused.status.code(), Some(78), "{refused:?}");
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        format!(
            "armctl: no mock has run in {}: start it first, or check --state-dir\n",
            nope.display()
        )
    );
    assert!(!nope.exists());
    let refused = mock_next(dir.path(), &["message.reply", "succeeded"]);
    assert_eq!(refused.status.code(), Some(78));
    assert!(!dir.path().join("mock").exists());
}

/// test.echo is the SDK's: an outcome for it is refused in those words, whatever its SPEC.
#[test]
fn an_outcome_for_test_echo_is_refused_as_the_sdks() {
    for spec in ["succeeded", "failed:x"] {
        let refused = Command::new(env!("CARGO_BIN_EXE_armctl"))
            .args(["bridge", "mock", "--scenario", "slack", "--outcome"])
            .arg(format!("test.echo={spec}"))
            .output()
            .unwrap();
        assert!(!refused.status.success());
        let said = String::from_utf8_lossy(&refused.stderr);
        assert!(
            said.contains("test.echo always succeeds: the SDK performs it, not the mock"),
            "{said}"
        );
    }
}

/// `--port` serves on that port, as a URL-mode bridge does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_port_it_serves_there() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let port = port::free_port();
    let mut mock = Running::start(
        &daemon,
        dir.path(),
        &["--scenario", "slack", "--port", &port.to_string()],
    );
    mock.until("hello", || !daemon.of("/v1/hello").is_empty())
        .await
        .unwrap();
    let hello = daemon.of("/v1/hello").remove(0).body;
    assert_eq!(hello["base_url"], format!("http://127.0.0.1:{port}"));
    assert!(mock.stop().status.success());
}

/// With nothing on its way (the daemon isn't taking its history), a `SIGTERM` ends the mock at
/// once; what it holds waits for the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mock_with_nothing_on_its_way_ends_at_once_on_sigterm() {
    let daemon = FakeDaemon::start(|_, _| Reply::Error(503, "unavailable", None)).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mock = Running::start(&daemon, dir.path(), &["--scenario", "slack"]);
    mock.until("hello", || daemon.of("/v1/hello").len() >= 2)
        .await
        .unwrap();
    let stopping = Instant::now();
    assert!(mock.stop().status.success());
    // With something on its way it would drain for up to SHUTDOWN_DRAIN (8 s).
    assert!(
        stopping.elapsed() < Duration::from_secs(4),
        "{:?}",
        stopping.elapsed()
    );
}

/// An outcome for an action the scenario doesn't declare would never be used: refused, with
/// the kinds it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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
        said.contains("--outcome message.rpely: the scenario declares no such action; it has message.reply, message.send, message.react"),
        "{said}"
    );
    assert!(daemon.seen().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn occupied_port_reports_the_bind_exit_instead_of_waiting_for_hello() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port().to_string();
    let mut mock = Running::start(
        &daemon,
        dir.path(),
        &["--scenario", "slack", "--port", &port],
    );
    let error = mock
        .until("hello", || !daemon.of("/v1/hello").is_empty())
        .await
        .unwrap_err();
    assert!(error.contains("bind failure"), "{error}");
    assert!(error.contains("waiting for hello"), "{error}");
    assert!(
        error.ends_with("hellos=0 history=0 events=0 outcomes=0"),
        "{error}"
    );
    assert!(daemon.seen().is_empty());
    assert!(!error.contains(TOKEN));
    assert!(!error.contains(dir.path().to_str().unwrap()));
    assert!(!error.contains("127.0.0.1"));
}

#[test]
fn only_fixed_categories_leave_the_child_log() {
    for (line, reason) in [
        ("error the runtime can't start", "runtime failure"),
        ("OS can't spawn worker thread", "runtime failure"),
        ("thread panicked at", "panic"),
        ("unknown message", "other exit"),
    ] {
        assert_eq!(exit_reason(format!("{line} {TOKEN}").as_bytes()), reason);
    }
}
