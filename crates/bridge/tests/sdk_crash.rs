//! The outbox and the actions across a real `kill -9`: the test binary runs itself again as a
//! bridge (`sdk::run`, its environment as SPEC §7.2 gives it), kills it at chosen points (the
//! SDK's crash points among them), and starts it again on the same state folder.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// covers their helpers too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{
    self, Acted, Bridge, Configured, CrashPoint, Ctx, Describe, PAUSE_VAR, Settings, VAR_BRIDGE_ID,
    VAR_PROTOCOL, VAR_STATE_DIR, VAR_TOKEN, VAR_URL,
};
use armageddon_proto::actions::{ActionRequest, Receipt};
use serde_json::{Value, json};
use support::*;

const CHILD: &str = "ARMAGEDDON_TEST_SDK_CHILD";
/// How many events the child pushes, one call each, once hello is through.
const CHILD_PUSH: &str = "ARMAGEDDON_TEST_SDK_PUSH";
const WITHIN: Duration = Duration::from_secs(30);

/// The child: pushes `CHILD_PUSH` events once, printing `@@pushed N@@` after each call returns
/// (so they are on disk), then `@@pushed all@@`.
struct Pusher;

static PUSHED: AtomicBool = AtomicBool::new(false);

impl Bridge for Pusher {
    fn describe(&self) -> Describe {
        Describe::new("Pusher", "1.0.0", "echo")
            .event_kinds(["message.channel"])
            .vendor_action(
                "x.echo.mark",
                "Mark",
                json!({"type": "object"}),
                Vec::<String>::new(),
            )
    }

    /// Notes each execution in `acted`, outside the SDK, then answers; `block` stops inside.
    async fn act(&self, action: &ActionRequest, ctx: &Ctx) -> Acted {
        use std::io::Write;
        let mut acted = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(ctx.state_dir().join("acted"))
            .unwrap();
        writeln!(acted, "{}", action.idempotency_key).unwrap();
        acted.sync_all().unwrap();
        if action.payload["do"] == "block" {
            println!("@@acting@@");
            std::future::pending::<()>().await;
        }
        Acted::succeeded(Receipt::default())
    }

    async fn configure(&self, _settings: &Settings, ctx: &Ctx) -> Configured {
        let count: u32 = std::env::var(CHILD_PUSH)
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        if count > 0 && !PUSHED.swap(true, Ordering::SeqCst) {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                for n in 1..=count {
                    ctx.push_events(vec![event(n)]).await.unwrap();
                    println!("@@pushed {n}@@");
                }
                println!("@@pushed all@@");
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
    let code = runtime.block_on(sdk::run(Pusher));
    let number = (0..=255u8)
        .find(|n| ExitCode::from(*n) == code)
        .unwrap_or(1);
    #[allow(clippy::exit)] // The child ends as `sdk::run` said, with its exit code.
    std::process::exit(i32::from(number));
}

/// A bridge process the test started, killed by its PID if the test ends first.
struct Bridged {
    child: Child,
    stdout: Receiver<String>,
    stderr: Arc<Mutex<Vec<String>>>,
}

impl Drop for Bridged {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Bridged {
    fn start(vars: &[(&str, &str)]) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "child_bridge", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in vars {
            command.env(name, value);
        }
        let mut child = command.spawn().unwrap();
        let (tx, stdout) = channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let err = child.stderr.take().unwrap();
        let lines = stderr.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines() {
                let Ok(line) = line else { break };
                lines.lock().unwrap().push(line);
            }
        });
        Self {
            child,
            stdout,
            stderr,
        }
    }

    fn bridge(daemon: &FakeDaemon, dir: &std::path::Path, push: u32) -> Self {
        let dir = dir.to_str().unwrap();
        let push = push.to_string();
        Self::start(&[
            (VAR_URL, &daemon.url),
            (VAR_BRIDGE_ID, "echo"),
            (VAR_TOKEN, TOKEN),
            (VAR_PROTOCOL, "1"),
            (VAR_STATE_DIR, dir),
            (CHILD_PUSH, &push),
        ])
    }

    /// Waits for a line of stdout holding `marker`.
    async fn wait_line(&self, marker: &str) {
        let start = Instant::now();
        loop {
            while let Ok(line) = self.stdout.try_recv() {
                if line.contains(marker) {
                    return;
                }
            }
            assert!(
                start.elapsed() < WITHIN,
                "no {marker} from the child; its stderr: {:?}",
                self.stderr()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn stderr(&self) -> Vec<String> {
        self.stderr.lock().unwrap().clone()
    }

    /// `kill -9`, by PID.
    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    async fn exit_code(&mut self) -> Option<i32> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(start.elapsed() < WITHIN, "the child didn't exit");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn ids(range: std::ops::RangeInclusive<u32>) -> Vec<String> {
    range.map(|n| format!("echo:msg:ops:{n}")).collect()
}

/// A switch the fake daemon's script reads: until it is set, events get `phase_one`.
fn two_phases(phase_one: Reply) -> (Arc<AtomicBool>, impl FnMut(&Seen, usize) -> Reply + Send) {
    let second = Arc::new(AtomicBool::new(false));
    let switch = second.clone();
    let script = move |seen: &Seen, _: usize| {
        if seen.path == "/v1/events" && !switch.load(Ordering::SeqCst) {
            phase_one.clone()
        } else {
            Reply::Default
        }
    };
    (second, script)
}

/// Killed after every push returned and before anything was delivered: after a restart every
/// event arrives, once each, in order.
#[tokio::test]
async fn a_kill_after_the_pushes_returned_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();

    // Phase 1 runs against its own daemon that refuses every `/v1/events` batch with 503.
    // Dropping that daemon after `first.kill()` ensures no buffered pre-kill TCP request from
    // `first` can arrive in phase 2.
    {
        let daemon = FakeDaemon::start(|seen, _| {
            if seen.path == "/v1/events" {
                Reply::Error(503, "unavailable", None)
            } else {
                Reply::Default
            }
        })
        .await;
        let mut first = Bridged::bridge(&daemon, dir.path(), 20);
        first.wait_line("@@pushed all@@").await;
        first.kill();
    }

    let daemon = FakeDaemon::start(|_, _| Reply::Default).await;
    let _again = Bridged::bridge(&daemon, dir.path(), 0);
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .flat_map(Seen::event_ids)
                .any(|id| id == "echo:msg:ops:20")
        })
        .await;
    let delivered: Vec<String> = daemon
        .seen()
        .iter()
        .filter(|s| s.path == "/v1/events")
        .flat_map(Seen::event_ids)
        .collect();
    assert_eq!(delivered, ids(1..=20));
}

/// Killed with a batch sent and never answered: the restart sends it again, then the rest, in
/// order. What arrives twice is only what was in flight, which at-least-once allows.
#[tokio::test]
async fn a_kill_with_a_batch_in_flight_sends_it_again_then_the_rest_in_order() {
    let (second, script) = two_phases(Reply::Hang);
    let daemon = FakeDaemon::start(script).await;
    let dir = tempfile::tempdir().unwrap();

    let mut first = Bridged::bridge(&daemon, dir.path(), 20);
    first.wait_line("@@pushed all@@").await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    first.kill();
    let in_flight: Vec<String> = daemon.event_ids();
    assert!(!in_flight.is_empty());
    assert_eq!(in_flight, ids(1..=in_flight.len() as u32), "in order");

    second.store(true, Ordering::SeqCst);
    let from = daemon.seen().len();
    let _again = Bridged::bridge(&daemon, dir.path(), 0);
    daemon
        .wait_for(WITHIN, |s| {
            s[from..]
                .iter()
                .flat_map(Seen::event_ids)
                .any(|id| id == "echo:msg:ops:20")
        })
        .await;
    let after: Vec<String> = daemon.seen()[from..]
        .iter()
        .filter(|s| s.path == "/v1/events")
        .flat_map(Seen::event_ids)
        .collect();
    assert_eq!(after, ids(1..=20));
}

/// Events never leave the machine: a daemon address that isn't loopback exits `78`, with a line
/// that says why.
#[tokio::test]
async fn a_daemon_address_off_this_machine_exits_78() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Bridged::start(&[
        (VAR_URL, "http://10.0.0.1:47821"),
        (VAR_BRIDGE_ID, "echo"),
        (VAR_TOKEN, TOKEN),
        (VAR_PROTOCOL, "1"),
        (VAR_STATE_DIR, dir.path().to_str().unwrap()),
    ]);
    assert_eq!(child.exit_code().await, Some(78));
    let stderr = child.stderr();
    assert!(
        stderr
            .iter()
            .any(|l| l.starts_with("error ARMAGEDDON_URL must be plain http to 127.0.0.1")),
        "{stderr:?}"
    );
}

/// A missing variable, or another protocol, exits `78` too.
#[tokio::test]
async fn a_missing_variable_or_another_protocol_exits_78() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_str().unwrap();
    let mut missing = Bridged::start(&[
        (VAR_URL, "http://127.0.0.1:47821"),
        (VAR_PROTOCOL, "1"),
        (VAR_STATE_DIR, dir),
    ]);
    assert_eq!(missing.exit_code().await, Some(78));
    let mut protocol = Bridged::start(&[
        (VAR_URL, "http://127.0.0.1:47821"),
        (VAR_BRIDGE_ID, "echo"),
        (VAR_TOKEN, TOKEN),
        (VAR_PROTOCOL, "2"),
        (VAR_STATE_DIR, dir),
    ]);
    assert_eq!(protocol.exit_code().await, Some(78));
}

/// `SIGTERM` stops a bridge with `0`, after it pushed what it could.
#[tokio::test]
async fn sigterm_drains_and_exits_0() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mut child = Bridged::bridge(&daemon, dir.path(), 5);
    child.wait_line("@@pushed all@@").await;
    let pid = child.child.id().to_string();
    let killed = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(killed.success());
    assert_eq!(child.exit_code().await, Some(0));
    assert_eq!(daemon.event_ids(), ids(1..=5));
    assert!(child.stderr().iter().any(|l| l == "info stopping"));
}

/// An action the child counts in `acted`, due in `seconds`.
fn mark(what: &str, seconds: i64) -> Value {
    let deadline = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(seconds);
    json!({
        "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C0001",
        "kind": "x.echo.mark",
        "payload": {"do": what},
        "deadline": deadline.to_string()
    })
}

const KEY: &str = "act_01JFAX3K6Q0W8M9V2B7N4C0001";

/// How the child's `act` ran, by its own count.
fn acted(dir: &std::path::Path) -> usize {
    std::fs::read_to_string(dir.join("acted"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// The base URL of the last hello the daemon saw from `from` on.
async fn base_url(daemon: &FakeDaemon, from: usize) -> String {
    let seen = daemon
        .wait_for(WITHIN, |s| s[from..].iter().any(|s| s.path == "/v1/hello"))
        .await;
    seen[from..]
        .iter()
        .rev()
        .find(|s| s.path == "/v1/hello")
        .unwrap()
        .body["base_url"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Every outcome for [`KEY`] the daemon has seen.
fn outcomes(daemon: &FakeDaemon) -> Vec<Value> {
    daemon
        .outcomes()
        .into_iter()
        .filter(|o| o["idempotency_key"] == KEY)
        .collect()
}

/// Starts a child that stops at `pause` (a crash point, or `@@acting@@` inside `act`), sends it
/// `action`, kills it there, waits `before_restart`, and starts it again. Returns the outcomes
/// for [`KEY`] the daemon saw once the restarted child sent one, and how often `act` ran.
async fn kill_at(pause: &str, action: Value, before_restart: Duration) -> (Vec<Value>, usize) {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_str().unwrap();
    let mut vars = vec![
        (VAR_URL, daemon.url.as_str()),
        (VAR_BRIDGE_ID, "echo"),
        (VAR_TOKEN, TOKEN),
        (VAR_PROTOCOL, "1"),
        (VAR_STATE_DIR, path),
    ];
    let marker = if pause == "acting" {
        "@@acting@@".to_owned()
    } else {
        vars.push((PAUSE_VAR, pause));
        format!("@@paused {pause}@@")
    };
    let mut first = Bridged::start(&vars);
    let base = base_url(&daemon, 0).await;
    // At `action-received` the answer never comes: the call goes on its own.
    let call = tokio::spawn(async move {
        http()
            .post(format!("{base}/v1/actions"))
            .bearer_auth(TOKEN)
            .body(serde_json::to_vec(&action).unwrap())
            .send()
            .await
    });
    first.wait_line(&marker).await;
    first.kill();
    call.abort();

    tokio::time::sleep(before_restart).await;
    let from = daemon.seen().len();
    let again = Bridged::start(&vars[..5]);
    let base = base_url(&daemon, from).await;
    let (status, _) = read(
        http()
            .get(format!("{base}/v1/actions/{KEY}"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "the key was taken: never 404 after a restart");
    let start = Instant::now();
    while outcomes(&daemon).is_empty() {
        assert!(
            start.elapsed() < WITHIN,
            "no outcome; stderr: {:?}",
            again.stderr()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Long enough for a second, different outcome to show if one were sent.
    tokio::time::sleep(Duration::from_millis(300)).await;
    (outcomes(&daemon), acted(dir.path()))
}

fn statuses(outcomes: &[Value]) -> Vec<&str> {
    outcomes
        .iter()
        .map(|o| o["status"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_kill_after_an_action_was_received_runs_it_once_after_the_restart() {
    let point = CrashPoint::ActionReceived.name();
    let (outcomes, acted) = kill_at(point, mark("succeed", 600), Duration::ZERO).await;
    assert_eq!(statuses(&outcomes), ["succeeded"]);
    assert_eq!(acted, 1);
}

#[tokio::test]
async fn a_kill_after_an_action_was_received_past_its_deadline_never_runs_it() {
    let point = CrashPoint::ActionReceived.name();
    let (outcomes, acted) = kill_at(point, mark("succeed", 2), Duration::from_secs(3)).await;
    assert_eq!(statuses(&outcomes), ["rejected"]);
    assert_eq!(outcomes[0]["error"]["code"], "expired");
    assert_eq!(acted, 0);
}

#[tokio::test]
async fn a_kill_inside_act_is_unknown_and_never_runs_again() {
    let (outcomes, acted) = kill_at("acting", mark("block", 600), Duration::ZERO).await;
    assert_eq!(statuses(&outcomes), ["unknown"]);
    assert_eq!(acted, 1);
}

#[tokio::test]
async fn a_kill_after_act_returned_is_unknown_and_never_runs_again() {
    let point = CrashPoint::ActionActed.name();
    let (outcomes, acted) = kill_at(point, mark("succeed", 600), Duration::ZERO).await;
    assert_eq!(statuses(&outcomes), ["unknown"]);
    assert_eq!(acted, 1);
}

/// Point 8: the final outcome is kept, and nothing different ever follows it.
#[tokio::test]
async fn a_kill_after_the_final_outcome_sends_it_never_unknown() {
    let point = CrashPoint::ActionFinal.name();
    let (outcomes, acted) = kill_at(point, mark("succeed", 600), Duration::ZERO).await;
    assert_eq!(statuses(&outcomes), ["succeeded"]);
    assert_eq!(acted, 1);
}

/// The outcome reached the outbox but `sent` didn't: it goes again, identical (SPEC §12.5's
/// duplicate).
#[tokio::test]
async fn a_kill_after_the_outcome_was_queued_sends_only_the_same_outcome() {
    let point = CrashPoint::ActionPushed.name();
    let (outcomes, acted) = kill_at(point, mark("succeed", 600), Duration::ZERO).await;
    assert!(!outcomes.is_empty());
    assert!(outcomes.iter().all(|o| *o == outcomes[0]), "{outcomes:?}");
    assert_eq!(outcomes[0]["status"], "succeeded");
    assert_eq!(acted, 1);
}
