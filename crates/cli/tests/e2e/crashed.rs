//! The crash points (M4-executor): a daemon SIGKILLed at each step between an approval and its
//! outcome stored, then started again on the same folder and port, has the bridge carry out
//! the action exactly once and loses nothing approved.
//!
//! The daemon is this test binary run again as a process of its own ([`crash_daemon`]), stopped
//! for good at the step named in `ARMAGEDDON_DAEMON_PAUSE_AT` (armageddond's feature
//! `pause-points`, on in these tests only), and killed there. The bridge is the mock in URL
//! mode, a process of the test's, so it outlives the kill; its `executions.json` counts each
//! key it executes. Its outcome is held a few seconds where the step must come before it.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Instant;

use armageddon_core::store::PayloadCheck;
use armageddon_mock::{Outcome, executions, queue};
use armageddon_proto::local_api::dev::DevPropose;
use armageddon_proto::local_api::proposals::{Approve, Author, GetProposal, What};
use armageddon_proto::vocab::ActionKind;
use armageddon_proto::{BridgeId, Problem};
use armageddond::daemon::{Config, Daemon, Running, Tuning};
use armageddond::pause::{PAUSE_VAR, PausePoint};
use armageddond::timer::SystemTimer;
use serde_json::{Value, json};

use crate::harness::{Api, DEADLINE, Proc, UrlMock, free_port, register_url, signal};
use crate::killed::FileSecrets;

/// The test's folder, for [`crash_daemon`].
const ROOT: &str = "ARMAGEDDON_E2E_CRASH_ROOT";
/// The port it listens on.
const PORT: &str = "ARMAGEDDON_E2E_CRASH_PORT";
/// Set: it serves `dev.propose`.
const DEV: &str = "ARMAGEDDON_E2E_CRASH_DEV";
const READY: &str = "@@ready@@";
/// The mock's outcome, held so the step comes first.
const HOLD: &str = "hold:3";

struct Accept;

impl PayloadCheck for Accept {
    fn check(&self, _: &BridgeId, _: &ActionKind, _: &Value) -> Result<(), Vec<Problem>> {
        Ok(())
    }
}

/// The daemon, when this binary is run as one for a crash: it serves the folder `ROOT` on
/// `PORT`, prints `@@changed <key> <state>@@` for each proposal's change of state, and takes
/// `approve <bridge>` on stdin: a `message.send` proposed on that bridge, and approved.
/// Without the variables, as in any test run, it returns at once.
#[test]
#[ignore = "the daemon a crash test runs as a process of its own"]
fn crash_daemon() {
    let (Some(root), Some(port)) = (std::env::var_os(ROOT), std::env::var_os(PORT)) else {
        return;
    };
    let root = PathBuf::from(root);
    let port: u16 = port.to_str().unwrap().parse().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let config = Config {
            data_dir: root.join("data"),
            socket: root.join("run/api.sock"),
            listen: std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            secrets: Arc::new(FileSecrets::at(root.join("secrets.json"))),
            timer: Arc::new(SystemTimer),
            app_path: Some(std::env::current_exe().unwrap()),
            tuning: Tuning {
                dev: std::env::var_os(DEV).is_some(),
                ..Tuning::default()
            },
        };
        let running = Daemon::start(config).await.unwrap();
        let mut changes = running.executor().changes();
        tokio::spawn(async move {
            loop {
                match changes.recv().await {
                    Ok(change) => {
                        let to = serde_json::to_value(change.to).unwrap();
                        println!("@@changed {} {}@@", change.key, to.as_str().unwrap());
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        println!("@@lagged {n}@@");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        println!("{READY}");
        // Stdin's lines, read by a thread of their own.
        let (tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        while let Some(line) = lines.recv().await {
            if let Some(bridge) = line.strip_prefix("approve ") {
                approve(&running, bridge).await;
                println!("@@approved@@");
            }
        }
        std::future::pending::<()>().await;
    });
}

/// `message.send` to #team-payments, proposed on `bridge` and approved.
async fn approve(running: &Running, bridge: &str) {
    let now = jiff::Timestamp::now();
    let params: DevPropose = serde_json::from_value(json!({
        "key": "crash-1",
        "workstream": {"target": "none"},
        "bridge": bridge,
        "kind": "message.send",
        "payload": {"to": "slack:channel:C0123", "text": "a crash test"},
        "packet": {"why_now": "a crash test", "provenance": {"by": "dev"},
            "prepared_at": now.to_string()}
    }))
    .unwrap();
    let executor = running.executor().clone();
    let id = running
        .store()
        .call(move |s| {
            Ok(s.propose(&params, &Author::Dev, &Accept, now)
                .map(|(proposed, executed)| {
                    executor.carry(executed);
                    proposed
                }))
        })
        .await
        .unwrap()
        .unwrap()
        .proposal;
    let get = GetProposal { id: id.clone() };
    let proposal = running
        .store()
        .call(move |s| Ok(s.proposal(&get)))
        .await
        .unwrap()
        .unwrap();
    let What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let params = Approve {
        id,
        revision: brief.revision,
        payload_hash: proposal.payload_hash().unwrap().unwrap(),
    };
    running.executor().approve(params).await.unwrap();
}

/// This binary run as the crash daemon on `root` and `port`, paused at `point` if any.
struct CrashDaemon {
    proc: Proc,
    stdin: ChildStdin,
    lines: Receiver<String>,
    base: String,
}

impl CrashDaemon {
    fn start(root: &Path, port: u16, point: Option<PausePoint>) -> Self {
        Self::start_with(root, port, point, false)
    }

    /// With `dev`, it serves `dev.propose`.
    fn start_with(root: &Path, port: u16, point: Option<PausePoint>, dev: bool) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "crashed::crash_daemon",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env(ROOT, root)
            .env(PORT, port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(point) = point {
            command.env(PAUSE_VAR, point.name());
        }
        if dev {
            command.env(DEV, "1");
        }
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        // A reader thread, as a pipe has no timeout.
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut daemon = Self {
            proc: Proc(child),
            stdin,
            lines,
            base: format!("http://127.0.0.1:{port}"),
        };
        daemon.line(|l| l == READY, "the daemon serves");
        daemon
    }

    /// The first line `wanted` takes, within the deadline.
    fn line(&mut self, wanted: impl Fn(&str) -> bool, what: &str) -> String {
        let end = Instant::now() + DEADLINE;
        loop {
            match self
                .lines
                .recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                Ok(line) if wanted(&line) => return line,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => panic!("{what}: not within {DEADLINE:?}"),
                Err(RecvTimeoutError::Disconnected) => panic!("{what}: the daemon ended"),
            }
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn kill(mut self) {
        signal(self.proc.pid(), "KILL");
        let ended = self.proc.0.wait().unwrap();
        assert_eq!(ended.signal(), Some(9), "{ended:?}");
    }
}

/// Waits until the mock `id` has said hello: its scopes are the daemon's. Asked again after
/// each push on the `bridges` topic, or a lull of a second.
async fn said_hello(socket: &Path, id: &str) {
    let mut watch = Api::connect(socket).await;
    watch.ok("subscribe", json!({"topic": "bridges"})).await;
    let mut api = Api::connect(socket).await;
    let start = Instant::now();
    loop {
        let bridge = api.ok("bridges.get", json!({"id": id})).await;
        if bridge["hello"]["scopes"]
            .as_array()
            .is_some_and(|s| !s.is_empty())
        {
            return;
        }
        let left = DEADLINE.saturating_sub(start.elapsed());
        assert!(!left.is_zero(), "no hello from {id}: {bridge}");
        let _ = watch
            .push(left.min(std::time::Duration::from_secs(1)))
            .await;
    }
}

/// A crash test's folder, port and socket.
struct Crash {
    root: tempfile::TempDir,
    port: u16,
    socket: PathBuf,
}

impl Crash {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let socket = run.join("api.sock");
        Self {
            root,
            port: free_port(),
            socket,
        }
    }
}

/// The URL mock `mock` registered on `first` and said hello; its state folder. The mock lives
/// as long as what is returned.
async fn mock_on(crash: &Crash, first: &CrashDaemon) -> (PathBuf, Proc) {
    let mut api = Api::connect(&crash.socket).await;
    let (mock_port, token) = register_url(&mut api, "mock").await;
    let state = crash.root.path().join("url-bridges/mock");
    std::fs::create_dir_all(&state).unwrap();
    let mock = UrlMock {
        id: "mock".into(),
        scenario: "slack".into(),
        port: mock_port,
        token,
        state: state.clone(),
    };
    let mock = mock.spawn(&first.base);
    said_hello(&crash.socket, "mock").await;
    (state, mock)
}

/// Approves an action, kills the daemon at `point`, starts it again, and checks the mock
/// executed the action once and the daemon has it done.
async fn crash_at(point: PausePoint) {
    crash_ending(point, "succeeded", "sent").await;
}

/// As [`crash_at`], the mock ending the action as `outcome` (`armctl bridge mock next`'s
/// words): the daemon has it `end`, never lost.
async fn crash_ending(point: PausePoint, outcome: &str, end: &str) {
    let crash = Crash::new();
    let mut first = CrashDaemon::start(crash.root.path(), crash.port, Some(point));
    let (state, _mock) = mock_on(&crash, &first).await;
    let outcome = if matches!(point, PausePoint::PostAnswered | PausePoint::AnswerRecorded) {
        format!("{HOLD}:{outcome}")
    } else {
        outcome.to_owned()
    };
    queue(&state, "message.send", &outcome.parse::<Outcome>().unwrap()).unwrap();

    first.send("approve mock");
    let paused = format!("@@paused {}@@", point.name());
    first.line(|l| l == paused, "the daemon pauses");
    first.kill();
    done_once(&crash, &state, point, end);
}

/// Starts the daemon again on `crash`'s folder and checks the mock executed the action once
/// and the daemon has it `end`, as killed at `point`.
fn done_once(crash: &Crash, state: &Path, point: PausePoint, end: &str) {
    let mut second = CrashDaemon::start(crash.root.path(), crash.port, None);
    let db = rusqlite::Connection::open_with_flags(
        crash.root.path().join("data/armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let key = completed(&db, end, || {
        let ending = format!(" {end}@@");
        second.line(
            |l| l.starts_with("@@changed ") && l.ends_with(&ending),
            "the action is done",
        )
    });
    // The mock counts a key before it executes it, durably; it executed this one before it
    // pushed the outcome the daemon has just stored. Nothing else was sent: it executed this
    // key alone.
    let counts = executions(state).unwrap();
    assert_eq!(
        counts.into_iter().collect::<Vec<_>>(),
        [(key.clone(), 1)],
        "at {}",
        point.name()
    );
    // And the daemon posted it once: the bridge's own dedup by key isn't what kept the count.
    // Killed before its first call, it posts at the start, its first Post never made; after
    // it, the start asks instead (core counts asks in `asks`, beside its own loop's calls, and
    // the mock's hello to the new daemon may ask too).
    let (calls, asks) = calls(&db, &key);
    let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
    match point {
        PausePoint::Approved => assert_eq!(calls, ["post", "post"], "at {}", point.name()),
        PausePoint::PostAnswered | PausePoint::AnswerRecorded | PausePoint::OutcomeReceived => {
            assert_eq!(calls, ["post"], "at {}", point.name());
            assert!(asks >= 1, "at {}: never asked", point.name());
        }
        // The Coder's reads have no action to count: coder/intake.rs restarts there.
        PausePoint::CoderBetweenReads => panic!("not an approve's crash point"),
    }
    second.kill();
    // A late observer must find the same committed outcome even when no
    // more changes can arrive.
    assert_eq!(completed(&db, end, || panic!("missed the outcome")), key);
}

/// Startup resumes actions before the child can subscribe to executor
/// changes. Once READY arrives the receiver is in place, so check the
/// committed card first. Only a later transition needs a notification.
fn completed(db: &rusqlite::Connection, end: &str, wait: impl FnOnce() -> String) -> String {
    use rusqlite::OptionalExtension as _;

    let saved = || {
        db.query_row(
            "SELECT a.idempotency_key FROM actions a
             JOIN proposals p ON p.id = a.proposal_id AND p.revision = a.revision
             WHERE p.state_name = ?1",
            [end],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .unwrap()
    };
    if let Some(key) = saved() {
        return key;
    }
    let line = wait();
    let key = saved().expect("the executor announced an uncommitted outcome");
    assert_eq!(line, format!("@@changed {key} {end}@@"));
    key
}

/// The kinds of the calls of the executor's own loop for `key`, in order, and how many asks
/// it made besides.
fn calls(db: &rusqlite::Connection, key: &str) -> (Vec<String>, u32) {
    let mut statement = db
        .prepare("SELECT call FROM action_calls WHERE idempotency_key = ?1 ORDER BY n")
        .unwrap();
    let calls = statement
        .query_map([key], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let asks = db
        .query_row(
            "SELECT asks FROM actions WHERE idempotency_key = ?1",
            [key],
            |r| r.get(0),
        )
        .unwrap();
    (calls, asks)
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_after_the_approval_commits_before_the_post() {
    crash_at(PausePoint::Approved).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_after_the_bridge_has_the_post_before_its_answer_is_recorded() {
    crash_at(PausePoint::PostAnswered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_after_the_answer_before_the_outcome() {
    crash_at(PausePoint::AnswerRecorded).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_after_the_outcome_is_pushed_before_it_is_stored() {
    crash_at(PausePoint::OutcomeReceived).await;
}

/// I2 through the local API: an approval sent on the socket, its caller gone once the approval
/// is committed and before its Post, and the daemon killed there. Started again, it posts the
/// action, once.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_on_the_socket_whose_caller_went_is_posted_once_after_a_kill() {
    let crash = Crash::new();
    let point = PausePoint::Approved;
    let mut first = CrashDaemon::start_with(crash.root.path(), crash.port, Some(point), true);
    let (state, _mock) = mock_on(&crash, &first).await;
    let mut api = Api::connect(&crash.socket).await;
    let proposed = api
        .ok(
            "dev.propose",
            json!({
                "key": "crash-socket-1", "workstream": {"target": "none"}, "bridge": "mock",
                "kind": "message.send",
                "payload": {"to": "slack:channel:C0123", "text": "a crash test"},
                "packet": {"why_now": "a crash test", "provenance": {"by": "dev"},
                    "prepared_at": jiff::Timestamp::now().to_string()}
            }),
        )
        .await;
    let id = proposed["proposal"].clone();
    let proposal: armageddon_proto::local_api::proposals::Proposal =
        serde_json::from_value(api.ok("proposals.get", json!({"id": id})).await).unwrap();
    let What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let hash = proposal.payload_hash().unwrap().unwrap();
    api.send(
        "proposals.approve",
        json!({"id": id, "revision": brief.revision, "payload_hash": hash}),
    )
    .await;
    first.line(|l| l == "@@paused approved@@", "the daemon pauses");
    drop(api);
    first.kill();
    done_once(&crash, &state, point, "sent");
}

/// Never lost, whatever it ends as: `failed`, killed once the bridge has the Post.
#[tokio::test(flavor = "multi_thread")]
async fn killed_after_the_bridge_has_a_post_that_fails() {
    crash_ending(PausePoint::PostAnswered, "failed:upstream_error", "failed").await;
}

/// And `unknown`, killed once its 202 is recorded: *Did it post?* for you, never gone.
#[tokio::test(flavor = "multi_thread")]
async fn killed_after_the_answer_of_a_post_whose_outcome_is_unknown() {
    crash_ending(PausePoint::AnswerRecorded, "unknown", "unknown").await;
}

#[test]
fn every_pause_point_has_its_test() {
    // A point added to the daemon is a crash test to add here: the executor's here, the
    // Coder's in coder/intake.rs, which restarts between its two reads.
    assert_eq!(PausePoint::ALL.len(), 5);
}
