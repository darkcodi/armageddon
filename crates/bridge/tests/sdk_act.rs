//! Actions through the SDK (SPEC §9.4, §9.5, §12, §20.2 checks 6 to 11): a bridge in process
//! under the fake daemon, called as the daemon calls it.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// covers their helpers too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use armageddon_bridge::sdk::{
    Acted, Bridge, Configured, CrashPoint, Ctx, Describe, Level, Settings, SettleError,
};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::error::Problem;
use armageddon_proto::{BridgeState, ErrorCode, IdempotencyKey, Ref};
use serde_json::{Value, json};
use support::*;
use tokio::sync::Notify;

const WITHIN: Duration = Duration::from_secs(30);
/// The fake clock starts at 10:00; actions are due by 10:20 unless a test says otherwise.
const DEADLINE: &str = "2026-12-15T10:20:00Z";

/// A bridge with one vendor action, `x.echo.mark`, whose payload says what `act` answers.
#[derive(Clone, Default)]
struct Actor {
    /// How many times `act` ran, per key.
    acts: Arc<Mutex<Vec<String>>>,
    /// Set when `act` ran after its deadline: never.
    late: Arc<AtomicBool>,
    /// `hold` waits here until the test lets it go.
    gate: Arc<Notify>,
    holding: Arc<AtomicU32>,
    /// `hold`s let go and finished.
    released: Arc<AtomicU32>,
    /// The `Ctx` `act` was given, which a bridge may keep to settle an `unknown` later.
    kept: Arc<Mutex<Option<Ctx>>>,
}

impl Actor {
    fn acts_of(&self, key: &str) -> usize {
        self.acts
            .lock()
            .unwrap()
            .iter()
            .filter(|k| *k == key)
            .count()
    }
}

impl Bridge for Actor {
    fn describe(&self) -> Describe {
        Describe::new("Actor", "1.0.0", "echo")
            .event_kinds(["message.channel"])
            .vendor_action(
                "x.echo.mark",
                "Mark",
                json!({"type": "object", "properties": {"do": {"type": "string"}}}),
                ["exists"],
            )
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        Configured::ok()
    }

    fn check_payload(&self, action: &ActionRequest) -> Vec<Problem> {
        match action.payload.get("do").and_then(Value::as_str) {
            Some("panic-check") => panic!("check_payload fell over"),
            Some(_) => Vec::new(),
            None => vec![Problem::new("do", "say what to do")],
        }
    }

    async fn act(&self, action: &ActionRequest, ctx: &Ctx) -> Acted {
        if ctx.now() > action.deadline {
            self.late.store(true, Ordering::SeqCst);
        }
        self.acts
            .lock()
            .unwrap()
            .push(action.idempotency_key.as_str().to_owned());
        *self.kept.lock().unwrap() = Some(ctx.clone());
        match action.payload["do"].as_str().unwrap_or_default() {
            "hold" => {
                self.holding.fetch_add(1, Ordering::SeqCst);
                self.gate.notified().await;
                self.released.fetch_add(1, Ordering::SeqCst);
                Acted::succeeded(Receipt::default())
            }
            "fail" => Acted::Failed(
                armageddon_proto::ErrorDetail::new(ErrorCode::UpstreamError, "the source said no")
                    .with_retryable(true),
            ),
            "unknown" => Acted::unknown("the source timed out"),
            "panic" => panic!("the author's own words: secret-ish"),
            "precondition" => Acted::precondition_failed_finding_nothing("exists"),
            _ => Acted::succeeded(Receipt {
                r#ref: Some(Ref::try_from("echo:msg:ops:9").unwrap()),
                ..Receipt::default()
            }),
        }
    }
}

fn key(n: u32) -> String {
    format!("act_01JFAX3K6Q0W8M9V2B7N4C{n:04}")
}

fn echo(n: u32) -> Value {
    json!({
        "idempotency_key": key(n),
        "kind": "test.echo",
        "payload": {"text": format!("hello {n}")},
        "preconditions": {},
        "deadline": DEADLINE
    })
}

fn mark(n: u32, what: &str) -> Value {
    json!({
        "idempotency_key": key(n),
        "kind": "x.echo.mark",
        "payload": {"do": what},
        "deadline": DEADLINE
    })
}

async fn post(started: &Started, body: &Value) -> (u16, Value) {
    read(
        http()
            .post(started.url("/v1/actions"))
            .bearer_auth(TOKEN)
            .body(serde_json::to_vec(body).unwrap())
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn get(started: &Started, key: &str) -> (u16, Value) {
    read(
        http()
            .get(started.url(&format!("/v1/actions/{key}")))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn health(started: &Started) -> Value {
    read(
        http()
            .get(started.url("/v1/health"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await
    .1
}

/// Waits for the outcome of `key` at the daemon.
async fn outcome(daemon: &FakeDaemon, key: &str) -> Value {
    let start = std::time::Instant::now();
    loop {
        if let Some(outcome) = daemon
            .outcomes()
            .into_iter()
            .find(|o| o["idempotency_key"] == key)
        {
            return outcome;
        }
        assert!(start.elapsed() < WITHIN, "no outcome for {key}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < WITHIN, "waited for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// §20.2 #6: test.echo twice with one key before its outcome, and once after: one execution,
/// `echo-1`, the same final answer each time, after a restart too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_echo_runs_once_per_key_and_answers_the_same_every_time() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    // The first action stops right before it runs, until the test lets it go.
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let held = AtomicBool::new(false);
    let started = start_with(
        Actor::default(),
        &daemon,
        dir.path(),
        FakeClock::manual(),
        move |point| {
            if point == CrashPoint::ActionStarted && !held.swap(true, Ordering::SeqCst) {
                wait.lock().unwrap().recv_timeout(WITHIN).unwrap();
            }
        },
    )
    .await;

    assert_eq!(
        post(&started, &echo(1)).await,
        (202, json!({"status": "accepted"}))
    );
    assert_eq!(
        post(&started, &echo(1)).await,
        (200, json!({"status": "pending"}))
    );
    assert_eq!(
        get(&started, &key(1)).await,
        (200, json!({"status": "pending"}))
    );
    go.send(()).unwrap();

    let pushed = outcome(&daemon, &key(1)).await;
    assert_eq!(pushed["type"], "action");
    assert_eq!(pushed["status"], "succeeded");
    assert_eq!(pushed["receipt"]["external_id"], "echo-1");
    let (status, again) = post(&started, &echo(1)).await;
    assert_eq!(status, 200);
    assert_eq!(again["status"], "final");
    let mut expected = pushed.clone();
    expected.as_object_mut().unwrap().remove("type");
    assert_eq!(again["outcome"], expected);
    assert_eq!(get(&started, &key(1)).await, (200, again.clone()));

    started.running.stop(Duration::from_secs(1)).await;
    let restarted = start(Actor::default(), &daemon, dir.path()).await;
    assert_eq!(post(&restarted, &echo(1)).await, (200, again.clone()));
    assert_eq!(get(&restarted, &key(1)).await, (200, again));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let pushes = daemon
        .outcomes()
        .iter()
        .filter(|o| o["idempotency_key"] == key(1).as_str())
        .count();
    assert_eq!(
        pushes, 1,
        "one outcome, never sent again once in the outbox"
    );
}

/// §20.2 #7: the same key with another payload is a conflict, and nothing is recorded or done.
#[tokio::test]
async fn a_key_seen_with_another_body_is_a_conflict_and_nothing_is_done() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;
    assert_eq!(post(&started, &mark(1, "succeed")).await.0, 202);
    let first = outcome(&daemon, &key(1)).await;

    let (status, body) = post(&started, &mark(1, "fail")).await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "conflict");
    let mut other_kind = echo(1);
    other_kind["payload"] = json!({"do": "succeed"});
    assert_eq!(post(&started, &other_kind).await.0, 409);
    let (_, answer) = get(&started, &key(1)).await;
    assert_eq!(answer["outcome"]["status"], first["status"]);
    assert_eq!(actor.acts_of(&key(1)), 1);
}

/// §20.2 #8: past its deadline an action is refused, and that refusal is its outcome.
#[tokio::test]
async fn an_action_past_its_deadline_is_refused_and_the_refusal_is_its_outcome() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;
    let mut late = mark(1, "succeed");
    late["deadline"] = json!("2026-12-15T09:59:59Z");
    let (status, body) = post(&started, &late).await;
    assert_eq!(status, 422);
    assert_eq!(body["error"]["code"], "expired");
    let (status, answer) = get(&started, &key(1)).await;
    assert_eq!(status, 200);
    assert_eq!(answer["status"], "final");
    assert_eq!(answer["outcome"]["status"], "rejected");
    assert_eq!(answer["outcome"]["error"]["code"], "expired");
    assert_eq!(post(&started, &late).await, (200, answer));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(daemon.outcomes().is_empty(), "the 422 was the outcome");
    assert_eq!(actor.acts_of(&key(1)), 0);
}

/// §20.2 #9 and §15.5: what the bridge didn't declare is refused before anything is done.
#[tokio::test]
async fn undeclared_kinds_preconditions_and_bad_payloads_are_refused() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;

    let mut status = mark(1, "succeed");
    status["preconditions"] = json!({"ticket_status": "Open"});
    let (code, body) = post(&started, &status).await;
    assert_eq!(code, 422);
    assert_eq!(body["error"]["code"], "unsupported_precondition");
    assert_eq!(body["error"]["field"], "preconditions.ticket_status");
    let mut exists = echo(2);
    exists["preconditions"] = json!({"exists": true});
    assert_eq!(
        post(&started, &exists).await.1["error"]["code"],
        "unsupported_precondition"
    );
    let mut declared = mark(3, "succeed");
    declared["preconditions"] = json!({"exists": true});
    assert_eq!(post(&started, &declared).await.0, 202);

    let mut unknown = mark(4, "succeed");
    unknown["kind"] = json!("x.echo.nope");
    assert_eq!(
        post(&started, &unknown).await.1["error"]["code"],
        "unknown_kind"
    );

    let mut no_text = echo(5);
    no_text["payload"] = json!({});
    let (code, body) = post(&started, &no_text).await;
    assert_eq!(code, 422);
    assert_eq!(body["error"]["code"], "invalid_payload");
    assert_eq!(body["error"]["field"], "payload.text");

    let mut no_do = mark(6, "succeed");
    no_do["payload"] = json!({});
    let (code, body) = post(&started, &no_do).await;
    assert_eq!(code, 422);
    assert_eq!(body["error"]["code"], "invalid_payload");
    assert_eq!(body["error"]["problems"][0]["path"], "payload.do");

    outcome(&daemon, &key(3)).await;
    for n in [1, 2, 4, 5, 6] {
        assert_eq!(actor.acts_of(&key(n)), 0);
        assert_eq!(
            get(&started, &key(n)).await.1["outcome"]["status"],
            "rejected"
        );
    }
}

/// §20.2 #10: a key never received is `404`, so the daemon may send it again.
#[tokio::test]
async fn a_key_never_received_is_not_found() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Actor::default(), &daemon, dir.path()).await;
    let (status, body) = get(&started, &key(1)).await;
    assert_eq!(status, 404);
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(get(&started, "not-a-key").await.0, 404);
}

/// §20.2 #11: fields the bridge doesn't know, at every level, are ignored.
#[tokio::test]
async fn unknown_fields_at_every_level_are_ignored() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Actor::default(), &daemon, dir.path()).await;
    let mut body = echo(1);
    body["new_field"] = json!({"nested": [1, 2]});
    body["payload"]["new_field"] = json!(true);
    body["context"] = json!({"proposal_id": "prop_1", "revision": 2,
        "approved_at": "2026-12-15T09:59:00Z", "new_field": "x"});
    assert_eq!(post(&started, &body).await.0, 202);
    assert_eq!(outcome(&daemon, &key(1)).await["status"], "succeeded");
}

/// What `act` answers becomes the outcome, as SPEC §12.5 shapes it.
#[tokio::test]
async fn what_act_answers_is_the_outcome() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;
    for (n, what) in [
        (1, "succeed"),
        (2, "fail"),
        (3, "unknown"),
        (4, "precondition"),
    ] {
        assert_eq!(post(&started, &mark(n, what)).await.0, 202);
    }
    let succeeded = outcome(&daemon, &key(1)).await;
    assert_eq!(succeeded["status"], "succeeded");
    assert_eq!(succeeded["receipt"]["ref"], "echo:msg:ops:9");
    let failed = outcome(&daemon, &key(2)).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["retryable"], true);
    assert_eq!(outcome(&daemon, &key(3)).await["status"], "unknown");
    let rejected = outcome(&daemon, &key(4)).await;
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["error"]["code"], "precondition_failed");
    assert_eq!(rejected["error"]["field"], "preconditions.exists");
    assert_eq!(rejected["error"]["message"], "exists: found nothing");
    assert!(rejected["error"].get("found").is_none(), "{rejected}");
    // In the order they were taken, one at a time.
    let order: Vec<String> = daemon
        .outcomes()
        .iter()
        .map(|o| o["idempotency_key"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(order, [key(1), key(2), key(3), key(4)]);
    assert!(!actor.late.load(Ordering::SeqCst));
}

/// SPEC §12.4: a refused precondition says what it found as data, apart from its words, and
/// cleaned and cut as the remote's text; one that found nothing says none.
#[test]
fn a_precondition_failed_carries_what_it_found_as_data() {
    let detail = |acted: Acted| match acted {
        Acted::Rejected(detail) => detail,
        other => panic!("{other:?}"),
    };
    let found = detail(Acted::precondition_failed("ticket_status", "In Progress"));
    assert_eq!(found.code, ErrorCode::PreconditionFailed);
    assert_eq!(found.message, "ticket_status: found In Progress");
    assert_eq!(found.field.as_deref(), Some("preconditions.ticket_status"));
    assert_eq!(found.found.as_deref(), Some("In Progress"));

    let remote = format!("In \u{202e}Progress{}", "s".repeat(120));
    let cut = detail(Acted::precondition_failed("ticket_status", &remote))
        .found
        .unwrap();
    assert_eq!(cut.chars().count(), 100);
    assert!(
        cut.starts_with("In Progresss") && cut.ends_with("s…"),
        "{cut}"
    );

    let nothing = detail(Acted::precondition_failed_finding_nothing("exists"));
    assert_eq!(nothing.message, "exists: found nothing");
    assert_eq!(nothing.field.as_deref(), Some("preconditions.exists"));
    assert_eq!(nothing.found, None);
}

/// SPEC §12.5: a bridge that finds out settles an `unknown` once, as succeeded or failed. The
/// daemon gets the settled outcome as GET then answers it; anything else is refused and sends
/// nothing.
#[tokio::test]
async fn an_unknown_is_settled_once_and_get_answers_what_was_pushed() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;
    assert_eq!(post(&started, &mark(1, "unknown")).await.0, 202);
    assert_eq!(outcome(&daemon, &key(1)).await["status"], "unknown");
    assert_eq!(post(&started, &mark(2, "succeed")).await.0, 202);
    assert_eq!(outcome(&daemon, &key(2)).await["status"], "succeeded");
    let ctx = actor.kept.lock().unwrap().clone().unwrap();
    let id = |n| IdempotencyKey::try_from(key(n)).unwrap();
    let pushed = |n| {
        daemon
            .outcomes()
            .into_iter()
            .filter(|o| o["idempotency_key"] == key(n))
            .collect::<Vec<_>>()
    };

    for not_an_outcome in [
        Acted::unknown("still no idea"),
        Acted::precondition_failed_finding_nothing("exists"),
    ] {
        assert!(matches!(
            ctx.settle(&id(1), not_an_outcome).await,
            Err(SettleError::NotAnOutcome)
        ));
    }
    let receipt = Receipt {
        r#ref: Some(Ref::try_from("echo:msg:ops:10").unwrap()),
        ..Receipt::default()
    };
    ctx.settle(&id(1), Acted::succeeded(receipt)).await.unwrap();
    wait_until("the settled outcome", || pushed(1).len() == 2).await;
    let settled = pushed(1).pop().unwrap();
    assert_eq!(settled["status"], "succeeded");
    assert_eq!(settled["receipt"]["ref"], "echo:msg:ops:10");
    let (status, answer) = get(&started, &key(1)).await;
    assert_eq!(status, 200);
    // A pushed item carries its type (SPEC §8.4); the outcome is otherwise the same.
    let mut untyped = settled.clone();
    assert_eq!(
        untyped.as_object_mut().unwrap().remove("type").unwrap(),
        "action"
    );
    assert_eq!(
        answer["outcome"], untyped,
        "what GET answers is what was pushed"
    );

    assert!(matches!(
        ctx.settle(&id(1), Acted::failed(ErrorCode::NotFound, "gone"))
            .await,
        Err(SettleError::AlreadySettled)
    ));
    assert!(matches!(
        ctx.settle(&id(2), Acted::failed(ErrorCode::NotFound, "gone"))
            .await,
        Err(SettleError::NotUnknown)
    ));
    assert!(matches!(
        ctx.settle(&id(3), Acted::failed(ErrorCode::NotFound, "gone"))
            .await,
        Err(SettleError::NotFound)
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        (pushed(1).len(), pushed(2).len()),
        (2, 1),
        "nothing more sent"
    );
    assert_eq!(actor.acts_of(&key(1)), 1);
}

/// SPEC §12.3: an action that waited in the queue past its deadline is never begun.
#[tokio::test]
async fn an_action_queued_past_its_deadline_is_rejected_and_never_acted() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let clock = FakeClock::manual();
    let started = start_with(actor.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;
    assert_eq!(post(&started, &mark(1, "hold")).await.0, 202);
    wait_until("the first action to hold", || {
        actor.holding.load(Ordering::SeqCst) == 1
    })
    .await;
    let mut soon = mark(2, "succeed");
    soon["deadline"] = json!("2026-12-15T10:01:00Z");
    assert_eq!(post(&started, &soon).await.0, 202);
    clock.advance(Duration::from_secs(61));
    actor.gate.notify_one();

    let rejected = outcome(&daemon, &key(2)).await;
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["error"]["code"], "expired");
    assert_eq!(outcome(&daemon, &key(1)).await["status"], "succeeded");
    assert_eq!(actor.acts_of(&key(2)), 0);
    assert!(!actor.late.load(Ordering::SeqCst));
}

/// The deadline passing while `started` is written: the check right before `act` refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_passing_while_the_action_starts_stops_it_before_act() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let clock = FakeClock::manual();
    let moved = clock.clone();
    let started = start_with(actor.clone(), &daemon, dir.path(), clock, move |point| {
        if point == CrashPoint::ActionStarted {
            moved.advance(Duration::from_secs(21 * 60));
        }
    })
    .await;
    assert_eq!(post(&started, &mark(1, "succeed")).await.0, 202);
    let rejected = outcome(&daemon, &key(1)).await;
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["error"]["code"], "expired");
    assert_eq!(actor.acts_of(&key(1)), 0);
    assert!(!actor.late.load(Ordering::SeqCst));
}

/// An `act` still running past its deadline is logged once, and the bridge shows `degraded`
/// until it returns.
#[tokio::test]
async fn an_act_running_past_its_deadline_is_logged_and_degrades_the_bridge_until_it_returns() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let clock = FakeClock::manual();
    let started = start_with(actor.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;
    wait_until("the bridge to be configured", || {
        daemon
            .of("/v1/hello")
            .last()
            .is_some_and(|h| h.body["state"] == "ok")
    })
    .await;
    assert_eq!(post(&started, &mark(1, "hold")).await.0, 202);
    wait_until("the action to hold", || {
        actor.holding.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(health(&started).await["state"], "ok");

    clock.advance(Duration::from_secs(20 * 60 + 1));
    let lines = started.lines.clone();
    wait_until("the warning", || {
        lines
            .at(Level::Warn)
            .iter()
            .any(|l| l.contains("still running past its deadline"))
    })
    .await;
    let health_now = health(&started).await;
    assert_eq!(health_now["state"], "degraded");
    assert_eq!(health_now["message"], "An action has run past its deadline");
    // Over `ok` only: a state the bridge set itself shows as it is.
    started
        .ctx()
        .set_status(BridgeState::Error, Some("The source is down".into()), None);
    assert_eq!(health(&started).await["state"], "error");
    started.ctx().set_status(BridgeState::Ok, None, None);
    assert_eq!(health(&started).await["state"], "degraded");
    wait_until("the status push", || {
        daemon
            .of("/v1/status")
            .iter()
            .any(|s| s.body["state"] == "degraded")
    })
    .await;

    actor.gate.notify_one();
    assert_eq!(outcome(&daemon, &key(1)).await["status"], "succeeded");
    assert_eq!(health(&started).await["state"], "ok");
    let warnings = started
        .lines
        .at(Level::Warn)
        .iter()
        .filter(|l| l.contains("past its deadline"))
        .count();
    assert_eq!(warnings, 1);
}

/// Many calls with one key at once: it is taken once and runs once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_with_one_key_at_once_take_it_once() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = Arc::new(start(actor.clone(), &daemon, dir.path()).await);
    let calls: Vec<_> = (0..16)
        .map(|_| {
            let started = started.clone();
            tokio::spawn(async move { post(&started, &mark(1, "succeed")).await.0 })
        })
        .collect();
    let mut statuses = Vec::new();
    for call in calls {
        statuses.push(call.await.unwrap());
    }
    assert_eq!(
        statuses.iter().filter(|s| **s == 202).count(),
        1,
        "{statuses:?}"
    );
    assert!(statuses.iter().all(|s| *s == 202 || *s == 200));
    outcome(&daemon, &key(1)).await;
    assert_eq!(actor.acts_of(&key(1)), 1);
}

/// A panic in `act` ends that action as `unknown`, in fixed words; the next one still runs.
#[tokio::test]
async fn a_panic_in_act_makes_that_action_unknown_and_the_next_still_runs() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;
    assert_eq!(post(&started, &mark(1, "panic")).await.0, 202);
    assert_eq!(post(&started, &mark(2, "succeed")).await.0, 202);

    let unknown = outcome(&daemon, &key(1)).await;
    assert_eq!(unknown["status"], "unknown");
    assert_eq!(unknown["error"]["code"], "internal");
    assert!(!unknown.to_string().contains("secret-ish"), "{unknown}");
    assert_eq!(outcome(&daemon, &key(2)).await["status"], "succeeded");
    assert_eq!(
        get(&started, &key(1)).await.1["outcome"]["status"],
        "unknown"
    );
    assert_eq!((actor.acts_of(&key(1)), actor.acts_of(&key(2))), (1, 1));
    let errors = started.lines.at(Level::Error);
    assert_eq!(
        errors.iter().filter(|l| l.contains(&key(1))).count(),
        1,
        "{errors:?}"
    );
    assert!(!started.lines.text().contains("secret-ish"));
}

/// A panic in `check_payload` answers `500` in fixed words, keeps nothing, and is logged; the next
/// action is served.
#[tokio::test]
async fn a_panic_in_check_payload_is_a_500_and_nothing_is_kept() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;
    let (status, error) = post(&started, &mark(1, "panic-check")).await;
    assert_eq!(status, 500);
    assert_eq!(error["error"]["code"], "internal");
    assert_eq!(
        error["error"]["message"],
        "the bridge failed while checking this action"
    );
    let errors = started.lines.at(Level::Error);
    assert_eq!(
        errors.iter().filter(|l| l.contains(&key(1))).count(),
        1,
        "{errors:?}"
    );
    assert!(!started.lines.text().contains("fell over"));
    assert_eq!(post(&started, &mark(2, "succeed")).await.0, 202);
    assert_eq!(outcome(&daemon, &key(2)).await["status"], "succeeded");
    // Nothing was kept: the key is unknown, and checked again.
    assert_eq!(get(&started, &key(1)).await.0, 404);
    assert_eq!(post(&started, &mark(1, "panic-check")).await.0, 500);
    assert_eq!(actor.acts_of(&key(1)), 0);
}

/// A bridge whose `configure` panics the first time only.
#[derive(Clone, Default)]
struct Flaky {
    panicked: Arc<AtomicBool>,
    runs: Arc<AtomicU32>,
}

impl Bridge for Flaky {
    fn describe(&self) -> Describe {
        Describe::new("Flaky", "1.0.0", "echo").event_kinds(["message.channel"])
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        self.runs.fetch_add(1, Ordering::SeqCst);
        if !self.panicked.swap(true, Ordering::SeqCst) {
            panic!("configure fell over");
        }
        Configured::ok()
    }
}

/// A panic in `configure` is the bridge's error state, said in hello; the next change runs
/// `configure` again.
#[tokio::test]
async fn a_panic_in_configure_is_an_error_state_until_configure_runs_again() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let flaky = Flaky::default();
    let started = start(flaky.clone(), &daemon, dir.path()).await;
    let seen = daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/hello" && s.body["state"] == "error")
        })
        .await;
    let hello = seen.iter().rfind(|s| s.path == "/v1/hello").unwrap();
    assert_eq!(hello.body["message"], "The bridge failed while configuring");
    assert_eq!(health(&started).await["state"], "error");

    started.ctx().reconfigure();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/hello" && s.body["state"] == "ok")
        })
        .await;
    assert_eq!(flaky.runs.load(Ordering::SeqCst), 2);
    assert_eq!(health(&started).await["state"], "ok");
}

/// Stopping lets an action that is running finish within the drain, and its outcome is pushed;
/// an action not yet begun waits for the next start.
#[tokio::test]
async fn stopping_lets_the_running_action_finish_and_leaves_the_rest_for_the_next_start() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let Started { running, .. } = start(actor.clone(), &daemon, dir.path()).await;
    let base = running.base_url().clone();
    let call = |body: Value| {
        let base = base.clone();
        async move {
            http()
                .post(base.endpoint("/v1/actions"))
                .bearer_auth(TOKEN)
                .body(serde_json::to_vec(&body).unwrap())
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(call(mark(1, "hold")).await, 202);
    wait_until("the action to hold", || {
        actor.holding.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(call(mark(2, "succeed")).await, 202);

    let stopping = tokio::spawn(running.stop(Duration::from_secs(10)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    actor.gate.notify_one();
    stopping.await.unwrap();
    assert_eq!(outcome(&daemon, &key(1)).await["status"], "succeeded");
    assert_eq!(actor.acts_of(&key(2)), 0, "not begun once stopping");

    let again = Actor::default();
    let _restarted = start(again.clone(), &daemon, dir.path()).await;
    assert_eq!(outcome(&daemon, &key(2)).await["status"], "succeeded");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let of_1: Vec<Value> = daemon
        .outcomes()
        .into_iter()
        .filter(|o| o["idempotency_key"] == key(1).as_str())
        .collect();
    assert_eq!(of_1.len(), 1, "nothing more for the finished one");
    assert_eq!(again.acts_of(&key(1)), 0);
}

/// An action still running when the drain ends is cut off: `unknown` at the next start.
#[tokio::test]
async fn an_action_running_past_the_drain_is_unknown_at_the_next_start() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let actor = Actor::default();
    let started = start(actor.clone(), &daemon, dir.path()).await;
    assert_eq!(post(&started, &mark(1, "hold")).await.0, 202);
    wait_until("the action to hold", || {
        actor.holding.load(Ordering::SeqCst) == 1
    })
    .await;
    started.running.stop(Duration::from_millis(300)).await;
    assert!(daemon.outcomes().is_empty());
    // Cut off: let go now, it never goes on.
    actor.gate.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(actor.released.load(Ordering::SeqCst), 0);

    let again = Actor::default();
    let _restarted = start(again.clone(), &daemon, dir.path()).await;
    let unknown = outcome(&daemon, &key(1)).await;
    assert_eq!(unknown["status"], "unknown");
    assert_eq!(again.acts_of(&key(1)), 0);
}
