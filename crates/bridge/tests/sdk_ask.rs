//! Requests and scans through the SDK (SPEC §9.6, §11, §13): the §20.2 checks they make it pass
//! (#5, #11, #12), each refusal, `max_in_flight`, the 24 h ids, the scan windows on virtual
//! time, and where scanning resumes.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// covers their helpers too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{
    Answered, Bridge, Configured, Ctx, Describe, Level, Options, Scanned, Sdk, Settings, StartError,
};
use armageddon_proto::error::Problem;
use armageddon_proto::hello::Scope;
use armageddon_proto::requests::{ObjectResult, RequestCall};
use armageddon_proto::{BridgeState, ErrorCode, Event, Window};
use serde_json::{Value, json};
use support::*;
use tokio::sync::{Barrier, Notify};

const WITHIN: Duration = Duration::from_secs(30);
const LATER: &str = "2026-12-15T10:15:00Z";
/// What the bridge puts in its events' `request_id`, which the SDK replaces.
const NOT_MINE: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R99";

/// What each scope's next scans answer, by scope.
type Answers = Arc<Mutex<HashMap<String, VecDeque<&'static str>>>>;

/// A bridge with scopes to scan, and requests to answer.
#[derive(Clone)]
struct Watcher {
    /// Each scope's name and interval.
    scopes: Vec<(&'static str, Option<u32>)>,
    /// Configure says `needs_settings` while set.
    unset: Arc<AtomicBool>,
    /// Every scan: the scope, and its window as `from..to` (times of day).
    scans: Arc<Mutex<Vec<(String, String)>>>,
    /// What each scope's next scans answer: `partial`, `failed`, `panic`; `complete` after.
    answers: Answers,
    /// Every request the bridge answered, by id.
    asked: Arc<Mutex<Vec<String>>>,
    /// Every request `check_params` saw, by kind.
    checked: Arc<Mutex<Vec<String>>>,
    gate: Arc<Notify>,
    holding: Arc<AtomicU32>,
    options: Options,
}

impl Watcher {
    fn new(scopes: &[(&'static str, Option<u32>)]) -> Self {
        Self {
            scopes: scopes.to_vec(),
            unset: Arc::default(),
            scans: Arc::default(),
            answers: Arc::default(),
            asked: Arc::default(),
            checked: Arc::default(),
            gate: Arc::default(),
            holding: Arc::default(),
            options: Options {
                scan_timeout: SCAN_TIMEOUT,
                ..Options::default()
            },
        }
    }

    fn scans(&self) -> Vec<(String, String)> {
        self.scans.lock().unwrap().clone()
    }

    fn windows_of(&self, scope: &str) -> Vec<String> {
        self.scans()
            .into_iter()
            .filter(|(s, _)| s == scope)
            .map(|(_, w)| w)
            .collect()
    }

    fn asked(&self, id: &str) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|a| *a == id)
            .count()
    }

    fn answer(&self, scope: &str, answers: &[&'static str]) {
        self.answers
            .lock()
            .unwrap()
            .insert(scope.to_owned(), answers.iter().copied().collect());
    }
}

fn time_of_day(at: armageddon_proto::Timestamp) -> String {
    at.to_string().get(11..16).unwrap().to_owned()
}

fn found(scope: &Scope, window: Window) -> Event {
    let name = scope.id.as_str().trim_start_matches("room:");
    serde_json::from_value(json!({
        "id": format!("echo:msg:{name}:{}", window.from().as_jiff().as_second()),
        "kind": "message.channel",
        "occurred_at": window.from().to_string(),
        "scope": scope.id.as_str(),
        "subject": format!("echo:msg:{name}:1"),
        "text": "found",
        "request_id": NOT_MINE
    }))
    .unwrap()
}

fn reply_event(call: &RequestCall, n: u32) -> Event {
    serde_json::from_value(json!({
        "id": format!("echo:msg:thread:{n}"),
        "kind": "message.channel",
        "occurred_at": "2026-12-15T09:00:00Z",
        "subject": format!("echo:msg:thread:{n}"),
        "text": format!("reply {n} to {}", call.request_id.as_str()),
        "request_id": NOT_MINE
    }))
    .unwrap()
}

impl Bridge for Watcher {
    fn describe(&self) -> Describe {
        Describe::new("Watcher", "1.0.0", "echo")
            .event_kinds(["message.channel"])
            .request("thread")
            .request("object")
            .request_labelled("search", "Search rooms")
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        if self.unset.load(Ordering::SeqCst) {
            return Configured::needs_settings("Set a room");
        }
        let mut configured = Configured::ok();
        for (name, interval) in &self.scopes {
            configured = configured.scope(Scope {
                id: format!("room:{name}").parse().unwrap(),
                label: format!("#{name}"),
                kind: "room".into(),
                interval_seconds: *interval,
            });
        }
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, _ctx: &Ctx) -> Scanned {
        self.scans.lock().unwrap().push((
            scope.id.as_str().to_owned(),
            format!(
                "{}..{}",
                time_of_day(window.from()),
                time_of_day(window.to())
            ),
        ));
        let next = self
            .answers
            .lock()
            .unwrap()
            .get_mut(scope.id.as_str())
            .and_then(VecDeque::pop_front);
        match next {
            Some("partial") => Scanned::partial(
                vec![found(scope, window)],
                ErrorCode::RateLimited,
                "the source slowed us down",
            ),
            Some("failed") => Scanned::failed(ErrorCode::UpstreamError, "the source is down"),
            Some("hang") => std::future::pending().await,
            Some("panic") => panic!("the author's own words: secret-ish"),
            _ => Scanned::complete(vec![found(scope, window)]),
        }
    }

    async fn request(&self, call: &RequestCall, _ctx: &Ctx) -> Answered {
        self.asked
            .lock()
            .unwrap()
            .push(call.request_id.as_str().to_owned());
        let what = call.params.get("ref").and_then(Value::as_str).unwrap_or("");
        if what.ends_with(":hold") {
            self.holding.fetch_add(1, Ordering::SeqCst);
            self.gate.notified().await;
        }
        if what.ends_with(":hang") {
            std::future::pending::<()>().await;
        }
        if what.ends_with(":panic") {
            panic!("the author's own words: secret-ish");
        }
        match call.kind.as_str() {
            "thread" => Answered::events(vec![reply_event(call, 1), reply_event(call, 2)]),
            "object" if what.ends_with(":events") => Answered::events(vec![reply_event(call, 1)]),
            "object" => Answered::object(&ObjectResult {
                r#ref: what.parse().unwrap(),
                title: Some("PAY-42".into()),
                url: None,
                text: None,
                text_format: None,
                fields: Default::default(),
            }),
            _ => Answered::failed(ErrorCode::UpstreamError, "the source is down"),
        }
    }

    fn check_params(&self, call: &RequestCall) -> Vec<Problem> {
        self.checked
            .lock()
            .unwrap()
            .push(call.kind.as_str().to_owned());
        match call.params.get("ref").and_then(Value::as_str) {
            Some(what) if what.ends_with(":panic-check") => panic!("the author's own words"),
            Some(what) if call.kind.as_str() == "object" && !what.starts_with("echo:") => {
                vec![Problem::new("ref", "not one of this bridge's refs")]
            }
            _ => Vec::new(),
        }
    }

    fn options(&self) -> Options {
        self.options.clone()
    }
}

fn id(n: u32) -> String {
    format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}")
}

fn call(n: u32, kind: &str, params: Value) -> Value {
    json!({"request_id": id(n), "kind": kind, "params": params, "deadline": LATER})
}

/// `POST /v1/requests`: the status, the body, and `Retry-After`.
async fn ask(started: &Started, body: &Value) -> (u16, Value, Option<String>) {
    let response = http()
        .post(started.url("/v1/requests"))
        .bearer_auth(TOKEN)
        .body(serde_json::to_vec(body).unwrap())
        .send()
        .await
        .unwrap();
    let after = response
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap().to_owned());
    let (status, body) = read(response).await;
    (status, body, after)
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < WITHIN, "waited for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The outcome pushed for request `n`, once it is.
async fn outcome(daemon: &FakeDaemon, n: u32) -> Value {
    let seen = daemon
        .wait_for(WITHIN, |_| {
            daemon
                .outcomes()
                .iter()
                .any(|o| o["request_id"] == id(n).as_str())
        })
        .await;
    drop(seen);
    daemon
        .outcomes()
        .into_iter()
        .find(|o| o["request_id"] == id(n).as_str())
        .unwrap()
}

fn index_of(daemon: &FakeDaemon, done: impl Fn(&Seen) -> bool) -> usize {
    daemon.seen().iter().position(done).unwrap()
}

/// §20.2 #5: `test.ping` is the SDK's: `202`, then `completed` with `pong`, and no events.
#[tokio::test]
async fn test_ping_answers_pong_and_never_reaches_the_bridge() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let watcher = Watcher::new(&[]);
    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    let (status, body, _) = ask(&started, &call(1, "test.ping", json!({}))).await;
    assert_eq!((status, &body), (202, &json!({"status": "accepted"})));
    let pong = outcome(&daemon, 1).await;
    assert_eq!(pong["type"], "request");
    assert_eq!(pong["status"], "completed");
    assert_eq!(pong["result"], json!({"pong": true}));
    assert_eq!(pong["events"], 0);
    assert_eq!(watcher.asked(&id(1)), 0);
    assert!(watcher.checked.lock().unwrap().is_empty());
}

/// The same id again gets `pending` while it runs, then its outcome; it runs once.
#[tokio::test]
async fn a_request_id_sent_again_gets_pending_then_its_outcome() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let watcher = Watcher::new(&[]);
    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    let held = call(1, "thread", json!({"ref": "echo:msg:ops:hold"}));
    assert_eq!(ask(&started, &held).await.0, 202);
    until("the request to hold", || {
        watcher.holding.load(Ordering::SeqCst) == 1
    })
    .await;
    let (status, body, _) = ask(&started, &held).await;
    assert_eq!((status, body), (200, json!({"status": "pending"})));
    watcher.gate.notify_one();
    let mut first = outcome(&daemon, 1).await;
    // Pushed, an outcome says its type (SPEC §8.4); answered, it needn't.
    first.as_object_mut().unwrap().remove("type");
    let (status, body, _) = ask(&started, &held).await;
    assert_eq!(status, 200);
    assert_eq!(body["status"], "final");
    assert_eq!(body["outcome"], first);
    assert_eq!(watcher.asked(&id(1)), 1);
}

/// §20.2 #11 for requests: unknown fields at every level are accepted.
#[tokio::test]
async fn unknown_fields_in_a_request_are_ignored() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = begin(Watcher::new(&[]), &daemon, dir.path()).await;
    let mut body = call(
        1,
        "thread",
        json!({"ref": "echo:msg:ops:1", "new_param": 1}),
    );
    body["new_field"] = json!({"nested": true});
    assert_eq!(ask(&started, &body).await.0, 202);
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
}

/// Each `422`; none reaches `request`, and none is kept.
#[tokio::test]
async fn undeclared_kinds_bad_params_unknown_scopes_and_late_requests_are_refused() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300)), ("hooks", None)]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    let mut late = call(6, "thread", json!({"ref": "echo:msg:ops:1"}));
    late["deadline"] = json!("2026-12-15T09:59:59Z");
    for (n, body, code, field) in [
        (
            1,
            call(1, "x.echo.nothing", json!({})),
            "unknown_kind",
            None,
        ),
        (
            2,
            call(2, "change.diff", json!({"ref": "echo:mr:1"})),
            "unknown_kind",
            None,
        ),
        (
            3,
            call(3, "thread", json!({})),
            "invalid_params",
            Some("params.ref"),
        ),
        (
            4,
            call(4, "scan", json!({"scopes": ["room:ops", "room:nope"]})),
            "invalid_params",
            Some("params.scopes[1]"),
        ),
        // A scope watched by events alone isn't scanned.
        (
            7,
            call(7, "scan", json!({"scopes": ["room:hooks"]})),
            "invalid_params",
            Some("params.scopes[0]"),
        ),
        (6, late, "expired", None),
    ] {
        let (status, error, _) = ask(&started, &body).await;
        assert_eq!(status, 422, "{n}: {error}");
        assert_eq!(error["error"]["code"], code, "{n}: {error}");
        assert_eq!(error["error"]["field"].as_str(), field, "{n}: {error}");
    }
    // The bridge's own check, at its path below `params`.
    let (status, error, _) = ask(
        &started,
        &call(5, "object", json!({"ref": "slack:msg:C1:1.2"})),
    )
    .await;
    assert_eq!(status, 422);
    assert_eq!(error["error"]["code"], "invalid_params");
    assert_eq!(error["error"]["problems"][0]["path"], "params.ref");

    // The bridge's hooks never see an unknown kind or params their kind's schema refuses; the
    // late one is checked, like any, before its deadline is.
    assert!(watcher.asked.lock().unwrap().is_empty());
    assert_eq!(*watcher.checked.lock().unwrap(), ["thread", "object"]);
    // Nothing was kept: a refused id fixed is taken.
    let (status, _, _) = ask(
        &started,
        &call(3, "thread", json!({"ref": "echo:msg:ops:1"})),
    )
    .await;
    assert_eq!(status, 202);
}

/// A panic in `check_params` answers `500` in fixed words, keeps nothing, and is logged; the next
/// request is served.
#[tokio::test]
async fn a_panic_in_check_params_is_a_500_and_nothing_is_kept() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let watcher = Watcher::new(&[]);
    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    let panics = call(1, "thread", json!({"ref": "echo:msg:ops:panic-check"}));
    let (status, error, _) = ask(&started, &panics).await;
    assert_eq!(status, 500);
    assert_eq!(error["error"]["code"], "internal");
    assert_eq!(
        error["error"]["message"],
        "the bridge failed while checking this request"
    );
    let errors = started.lines.at(Level::Error);
    assert_eq!(
        errors.iter().filter(|l| l.contains(&id(1))).count(),
        1,
        "{errors:?}"
    );
    assert_eq!(ask(&started, &call(2, "test.ping", json!({}))).await.0, 202);
    // Nothing was kept: the same id is checked again.
    assert_eq!(ask(&started, &panics).await.0, 500);
}

/// `scan` is declared, and taken, only when a scope has an interval: a bridge watched by events
/// alone doesn't scan.
#[tokio::test]
async fn scan_is_declared_only_when_a_scope_has_an_interval() {
    let kinds = |hello: &Seen| -> Vec<String> {
        hello.body["request_kinds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k["kind"].as_str().unwrap().to_owned())
            .collect()
    };
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let hooks = begin(Watcher::new(&[("hooks", None)]), &daemon, dir.path()).await;
    let seen = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    assert_eq!(kinds(&seen[0]), ["thread", "object", "search", "test.ping"]);
    // A label goes as it was described; none, no key.
    let declared = &seen[0].body["request_kinds"];
    assert_eq!(
        declared[2],
        json!({"kind": "search", "label": "Search rooms"})
    );
    assert_eq!(declared[0], json!({"kind": "thread"}));
    let (status, error, _) = ask(&hooks, &call(1, "scan", json!({}))).await;
    assert_eq!(
        (status, &error["error"]["code"]),
        (422, &json!("unknown_kind"))
    );

    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300)), ("hooks", None)]);
    watcher.unset.store(true, Ordering::SeqCst);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    let seen = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    assert!(!kinds(&seen[0]).contains(&"scan".to_owned()));
    let (status, error, _) = ask(&started, &call(1, "scan", json!({}))).await;
    assert_eq!(
        (status, &error["error"]["code"]),
        (422, &json!("unknown_kind"))
    );

    watcher.unset.store(false, Ordering::SeqCst);
    started.ctx().reconfigure();
    let seen = daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/hello").count() == 2
        })
        .await;
    let hello = seen.iter().rfind(|s| s.path == "/v1/hello").unwrap();
    // First, as SPEC §8.1's example has it.
    assert_eq!(kinds(hello)[0], "scan");
    assert_eq!(ask(&started, &call(1, "scan", json!({}))).await.0, 202);
    // `{}` scans the scopes with an interval alone.
    outcome(&daemon, 1).await;
    assert!(watcher.windows_of("room:hooks").is_empty());
}

/// One request past `max_in_flight` gets `429` with `Retry-After`; actions are never refused
/// so, they queue.
#[tokio::test]
async fn requests_past_max_in_flight_get_429_and_actions_still_queue() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mut watcher = Watcher::new(&[]);
    watcher.options.max_in_flight = 2;
    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    for n in 1..=2 {
        let held = call(n, "thread", json!({"ref": "echo:msg:ops:hold"}));
        assert_eq!(ask(&started, &held).await.0, 202);
    }
    until("both to hold", || {
        watcher.holding.load(Ordering::SeqCst) == 2
    })
    .await;
    let third = call(3, "thread", json!({"ref": "echo:msg:ops:1"}));
    let (status, error, after) = ask(&started, &third).await;
    assert_eq!(status, 429);
    assert_eq!(error["error"]["code"], "rate_limited");
    assert_eq!(after.as_deref(), Some("2"));

    let echo = json!({
        "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C0001", "kind": "test.echo",
        "payload": {"text": "hi"},
        "deadline": LATER
    });
    let (status, _) = read(
        http()
            .post(started.url("/v1/actions"))
            .bearer_auth(TOKEN)
            .body(serde_json::to_vec(&echo).unwrap())
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 202);

    // One of the two finishes: room for one more.
    watcher.gate.notify_one();
    daemon
        .wait_for(WITHIN, |_| {
            daemon.outcomes().iter().any(|o| o["type"] == "request")
        })
        .await;
    assert_eq!(ask(&started, &third).await.0, 202);
    assert_eq!(outcome(&daemon, 3).await["status"], "completed");
    watcher.gate.notify_one();
}

/// A request's events carry its id, whatever the bridge put there, and come before its
/// outcome, which counts them.
#[tokio::test]
async fn a_request_answers_its_events_with_its_id_then_its_outcome() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = begin(Watcher::new(&[]), &daemon, dir.path()).await;
    let thread = call(1, "thread", json!({"ref": "echo:msg:ops:1"}));
    assert_eq!(ask(&started, &thread).await.0, 202);
    let done = outcome(&daemon, 1).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["events"], 2);
    let events: Vec<Value> = daemon
        .of("/v1/events")
        .iter()
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    for event in &events {
        assert_eq!(event["request_id"], id(1).as_str());
        serde_json::from_value::<Event>(event.clone()).unwrap();
    }
    let events_at = index_of(&daemon, |s| s.path == "/v1/events");
    let outcome_at = index_of(&daemon, |s| s.path == "/v1/outcomes");
    assert!(events_at < outcome_at);
}

/// `object` answers its result; one answered with events, or a failure, fails.
#[tokio::test]
async fn a_result_kind_answers_its_result_and_a_wrong_answer_fails() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = begin(Watcher::new(&[]), &daemon, dir.path()).await;
    let object = call(1, "object", json!({"ref": "echo:ticket:PAY-42"}));
    assert_eq!(ask(&started, &object).await.0, 202);
    let done = outcome(&daemon, 1).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["result"]["ref"], "echo:ticket:PAY-42");
    assert_eq!(done["result"]["title"], "PAY-42");

    let wrong = call(2, "object", json!({"ref": "echo:ticket:events"}));
    assert_eq!(ask(&started, &wrong).await.0, 202);
    let failed = outcome(&daemon, 2).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "internal");
    assert!(daemon.of("/v1/events").is_empty(), "its events never went");
    assert_eq!(started.lines.at(Level::Error).len(), 1);

    let search = call(3, "search", json!({"query": "PAY-42"}));
    assert_eq!(ask(&started, &search).await.0, 202);
    let failed = outcome(&daemon, 3).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "upstream_error");
    assert_eq!(failed["error"]["message"], "the source is down");
}

/// A panic in `request` fails that request in fixed words; the next one still runs.
#[tokio::test]
async fn a_panic_in_request_fails_it_and_the_next_still_runs() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let watcher = Watcher::new(&[]);
    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    let panics = call(1, "thread", json!({"ref": "echo:msg:ops:panic"}));
    assert_eq!(ask(&started, &panics).await.0, 202);
    let failed = outcome(&daemon, 1).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "internal");
    assert!(!failed.to_string().contains("secret-ish"));
    let next = call(2, "thread", json!({"ref": "echo:msg:ops:1"}));
    assert_eq!(ask(&started, &next).await.0, 202);
    assert_eq!(outcome(&daemon, 2).await["status"], "completed");
    let errors = started.lines.at(Level::Error);
    assert_eq!(
        errors.iter().filter(|l| l.contains(&id(1))).count(),
        1,
        "{errors:?}"
    );
    assert!(!started.lines.text().contains("secret-ish"));
}

/// Stopping lets a running request finish within the drain; one cut off by the drain's end
/// runs again at the next start.
#[tokio::test]
async fn stopping_lets_a_running_request_finish_and_one_cut_off_runs_again() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let watcher = Watcher::new(&[]);
    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    let held = call(1, "thread", json!({"ref": "echo:msg:ops:hold"}));
    assert_eq!(ask(&started, &held).await.0, 202);
    until("it to hold", || watcher.holding.load(Ordering::SeqCst) == 1).await;
    let stopping = tokio::spawn(started.running.stop(Duration::from_secs(10)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let released = std::time::Instant::now();
    watcher.gate.notify_one();
    stopping.await.unwrap();
    assert_eq!(daemon.outcomes().len(), 1, "pushed before stop returned");
    // Nothing waits for the rest of the drain once the work is done.
    assert!(released.elapsed() < Duration::from_secs(5));

    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    let cut = call(2, "thread", json!({"ref": "echo:msg:ops:hold"}));
    assert_eq!(ask(&started, &cut).await.0, 202);
    until("it to hold", || watcher.holding.load(Ordering::SeqCst) == 2).await;
    started.running.stop(Duration::from_millis(300)).await;
    assert_eq!(daemon.outcomes().len(), 1);

    let again = Watcher::new(&[]);
    let _restarted = begin(again.clone(), &daemon, dir.path()).await;
    until("it to run again", || {
        again.holding.load(Ordering::SeqCst) == 1
    })
    .await;
    again.gate.notify_one();
    assert_eq!(outcome(&daemon, 2).await["status"], "completed");
    assert_eq!(again.asked(&id(1)), 0, "the finished one never runs again");
}

/// §20.2 #12: a `scan` request scans each scope now: the events, then a report per scope with
/// the request's id and one run, then the outcome counting the events.
#[tokio::test]
async fn a_scan_request_scans_each_scope_and_reports_with_its_id() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300)), ("dev", Some(600))]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    // The scheduler's own scans first; then it waits for the clock, which stays.
    scanned(&watcher, &daemon, &clock, 2).await;
    assert_eq!(ask(&started, &call(1, "scan", json!({}))).await.0, 202);
    let done = outcome(&daemon, 1).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["events"], 2);

    let mine = |path: &str, field: &str| -> Vec<Value> {
        daemon
            .of(path)
            .iter()
            .flat_map(|s| s.body[field].as_array().cloned().unwrap())
            .filter(|item| item["request_id"] == id(1).as_str())
            .collect()
    };
    let events = mine("/v1/events", "events");
    assert_eq!(events.len(), 2);
    for event in &events {
        serde_json::from_value::<Event>(event.clone()).unwrap();
    }
    let reports = mine("/v1/scans", "scans");
    let scopes: Vec<&str> = reports
        .iter()
        .map(|r| r["scope"].as_str().unwrap())
        .collect();
    assert_eq!(scopes, ["room:ops", "room:dev"]);
    for report in &reports {
        assert_eq!(report["status"], "complete");
        assert_eq!(report["run_id"], reports[0]["run_id"]);
        serde_json::from_value::<armageddon_proto::ScanReport>(report.clone()).unwrap();
    }
    assert!(reports[0]["run_id"].is_string());
    assert_ne!(reports[0]["scan_id"], reports[1]["scan_id"]);
    let has = |s: &Seen, field: &str| {
        s.body[field]
            .as_array()
            .is_some_and(|items| items.iter().any(|i| i["request_id"] == id(1).as_str()))
    };
    let events_at = index_of(&daemon, |s| has(s, "events"));
    let scans_at = index_of(&daemon, |s| has(s, "scans"));
    let outcome_at = index_of(&daemon, |s| has(s, "outcomes"));
    assert!(events_at < scans_at && scans_at < outcome_at);

    // One scope asked for: that one alone.
    assert_eq!(
        ask(&started, &call(2, "scan", json!({"scopes": ["room:dev"]})))
            .await
            .0,
        202
    );
    outcome(&daemon, 2).await;
    let asked: Vec<String> = watcher.scans().into_iter().map(|(s, _)| s).collect();
    assert_eq!(
        asked,
        ["room:ops", "room:dev", "room:ops", "room:dev", "room:dev"]
    );
    // Each resumes where the last complete one ended.
    assert_eq!(
        watcher.windows_of("room:dev"),
        ["09:50..10:00", "09:55..10:00", "09:55..10:00"]
    );
}

/// Every report the daemon was sent, in order.
fn reports(daemon: &FakeDaemon) -> Vec<Value> {
    daemon
        .of("/v1/scans")
        .iter()
        .flat_map(|s| s.body["scans"].as_array().cloned().unwrap())
        .collect()
}

/// The tests' bound on a scan: no interval is this long, so the clock's sleeps tell a scan's
/// bound from the scheduler's waits.
const SCAN_TIMEOUT: Duration = Duration::from_secs(1777);

/// How many times the scheduler has waited for the clock.
fn waits(clock: &FakeClock) -> usize {
    clock
        .sleeps()
        .iter()
        .filter(|d| **d != SCAN_TIMEOUT)
        .count()
}

/// Waits until `n` scans have run, the daemon has each one's report, and the scheduler waits on
/// the clock again, after its `waited`-th wait: a wait counts from when it begins, so the clock
/// moves on only after.
async fn scanned_after(
    watcher: &Watcher,
    daemon: &FakeDaemon,
    clock: &FakeClock,
    n: usize,
    waited: usize,
) {
    until("the scans", || watcher.scans().len() == n).await;
    until("their reports", || reports(daemon).len() == n).await;
    until("the scheduler to wait", || waits(clock) > waited).await;
}

/// [`scanned_after`] the start.
async fn scanned(watcher: &Watcher, daemon: &FakeDaemon, clock: &FakeClock, n: usize) {
    scanned_after(watcher, daemon, clock, n, 0).await;
}

/// Moves the clock on by `by` seconds, then waits as [`scanned`] does.
async fn tick(watcher: &Watcher, daemon: &FakeDaemon, clock: &FakeClock, by: u64, n: usize) {
    let waited = waits(clock);
    clock.advance(Duration::from_secs(by));
    scanned_after(watcher, daemon, clock, n, waited).await;
}

/// [`start`] on a clock that moves only when the test moves it, so no deadline passes on its
/// own.
async fn begin(watcher: Watcher, daemon: &FakeDaemon, dir: &std::path::Path) -> Started {
    begin_with(watcher, daemon, dir).await
}

/// [`begin`] with any bridge.
async fn begin_with(bridge: impl Bridge, daemon: &FakeDaemon, dir: &std::path::Path) -> Started {
    start_with(bridge, daemon, dir, FakeClock::manual(), |_| {}).await
}

async fn started_on(
    watcher: &Watcher,
    daemon: &FakeDaemon,
    dir: &std::path::Path,
    clock: &FakeClock,
) -> Started {
    start_with(watcher.clone(), daemon, dir, clock.clone(), |_| {}).await
}

/// Each scope on its interval; each window starts where the last one ended, less 5 min.
#[tokio::test]
async fn each_scope_is_scanned_on_its_interval_with_windows_that_overlap() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300)), ("dev", Some(600))]);
    let _started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    scanned(&watcher, &daemon, &clock, 2).await;
    tick(&watcher, &daemon, &clock, 300, 3).await;
    tick(&watcher, &daemon, &clock, 300, 5).await;
    assert_eq!(
        watcher.windows_of("room:ops"),
        ["09:55..10:00", "09:55..10:05", "10:00..10:10"]
    );
    assert_eq!(
        watcher.windows_of("room:dev"),
        ["09:50..10:00", "09:55..10:10"]
    );
    let reports = daemon.of("/v1/scans");
    assert!(
        reports
            .iter()
            .all(|s| s.body["scans"][0]["request_id"].is_null())
    );
    let events = daemon.event_ids();
    assert_eq!(events.len(), 5);
    for event in daemon.of("/v1/events") {
        assert!(event.body["events"][0]["request_id"].is_null());
    }
}

/// §21.6: a scope 15 h behind is caught up at once, in windows of at most an hour, each
/// overlapping the last by 5 min.
#[tokio::test]
async fn a_bridge_that_slept_catches_up_in_steps_of_an_hour() {
    let daemon = FakeDaemon::start(|seen, _| {
        if seen.path == "/v1/coverage" {
            Reply::Json(
                200,
                json!({"scopes": [{"scope": "room:ops", "complete_until": "2026-12-14T19:00:00Z"}]}),
            )
        } else {
            Reply::Default
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300))]);
    let _started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    until("the catching up", || {
        watcher
            .windows_of("room:ops")
            .last()
            .is_some_and(|w| w.ends_with("..10:00"))
    })
    .await;
    let windows = watcher.windows_of("room:ops");
    assert_eq!(windows[0], "18:55..19:55");
    for pair in windows.windows(2) {
        let (from, _) = pair[1].split_once("..").unwrap();
        let (_, to) = pair[0].split_once("..").unwrap();
        let minutes = |t: &str| {
            let (h, m) = t.split_once(':').unwrap();
            h.parse::<i32>().unwrap() * 60 + m.parse::<i32>().unwrap()
        };
        assert_eq!(
            (minutes(to) - minutes(from)).rem_euclid(24 * 60),
            5,
            "{windows:?}"
        );
        let (f, t) = pair[1].split_once("..").unwrap();
        assert!(
            (minutes(t) - minutes(f)).rem_euclid(24 * 60) <= 60,
            "{windows:?}"
        );
    }
    assert_eq!(windows.len(), 17, "{windows:?}");
}

/// Where to resume is kept in `scans.json`; lost, it comes from the daemon's coverage.
#[tokio::test]
async fn a_lost_scans_file_is_looked_up_in_the_daemons_coverage() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(600))]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    until("the first scan", || watcher.scans().len() == 1).await;
    // Stopping lets it finish, and note where it ended, and waits no longer.
    let stopping = std::time::Instant::now();
    started.running.stop(Duration::from_secs(10)).await;
    assert!(stopping.elapsed() < Duration::from_secs(5));
    assert_eq!(watcher.windows_of("room:ops"), ["09:50..10:00"]);
    assert_eq!(daemon.of("/v1/coverage").len(), 1);

    clock.advance(Duration::from_secs(600));
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    until("a scan", || watcher.scans().len() == 2).await;
    assert_eq!(watcher.windows_of("room:ops")[1], "09:55..10:10");
    assert_eq!(daemon.of("/v1/coverage").len(), 1, "the file was enough");
    started.running.stop(Duration::from_secs(1)).await;

    std::fs::remove_file(dir.path().join("scans.json")).unwrap();
    daemon.script(|seen, _| {
        if seen.path == "/v1/coverage" {
            Reply::Json(
                200,
                json!({"scopes": [{"scope": "room:ops", "complete_until": "2026-12-15T09:30:00Z"}]}),
            )
        } else {
            Reply::Default
        }
    });
    let _started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    until("a scan", || watcher.scans().len() == 3).await;
    assert_eq!(watcher.windows_of("room:ops")[2], "09:25..10:10");
    assert_eq!(daemon.of("/v1/coverage").len(), 2);
}

/// No scan on an interval while the bridge needs settings or is in error.
#[tokio::test]
async fn nothing_is_scanned_while_the_bridge_needs_settings_or_is_in_error() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300))]);
    watcher.unset.store(true, Ordering::SeqCst);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    clock.advance(Duration::from_secs(3600));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(watcher.scans().is_empty());

    watcher.unset.store(false, Ordering::SeqCst);
    started.ctx().reconfigure();
    until("a scan", || watcher.scans().len() == 1).await;
    started.ctx().set_status(
        BridgeState::Error,
        Some("The source refuses us".into()),
        None,
    );
    clock.advance(Duration::from_secs(3600));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(watcher.scans().len(), 1);
    started.ctx().set_status(BridgeState::Ok, None, None);
    until("scans again", || watcher.scans().len() == 2).await;
}

/// A failed or panicking window comes again from the same start; a panic is a failed report in
/// fixed words.
#[tokio::test]
async fn a_window_that_isnt_complete_comes_again() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300))]);
    watcher.answer("room:ops", &["failed", "panic"]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    scanned(&watcher, &daemon, &clock, 1).await;
    for n in 2..=4 {
        tick(&watcher, &daemon, &clock, 300, n).await;
    }
    assert_eq!(
        watcher.windows_of("room:ops"),
        [
            "09:55..10:00",
            "09:55..10:05",
            "09:55..10:10",
            "10:05..10:15"
        ]
    );

    let reports: Vec<Value> = daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/scans").count() >= 3
        })
        .await
        .iter()
        .filter(|s| s.path == "/v1/scans")
        .flat_map(|s| s.body["scans"].as_array().cloned().unwrap())
        .collect();
    let statuses: Vec<&str> = reports
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(&statuses[..3], ["failed", "failed", "complete"]);
    assert_eq!(reports[1]["error"]["code"], "internal");
    assert!(!reports[1].to_string().contains("secret-ish"));
    let errors = started.lines.at(Level::Error);
    assert_eq!(
        errors.iter().filter(|l| l.contains("room:ops")).count(),
        1,
        "{errors:?}"
    );
}

/// A bridge whose `scan` returns `partial` whenever the window is longer than `max_window` (and
/// optionally fails once on demand), recording every exact `HH:MM:SS..HH:MM:SS` window.
#[derive(Clone)]
struct CappedWatcher {
    interval: u32,
    max_window: Arc<Mutex<Duration>>,
    windows: Arc<Mutex<Vec<(Window, &'static str)>>>,
    options: Options,
}

impl CappedWatcher {
    fn new(interval: u32, max_window: Duration) -> Self {
        Self {
            interval,
            max_window: Arc::new(Mutex::new(max_window)),
            windows: Arc::default(),
            options: Options {
                scan_timeout: SCAN_TIMEOUT,
                ..Options::default()
            },
        }
    }

    fn set_max_window(&self, max_window: Duration) {
        *self.max_window.lock().unwrap() = max_window;
    }

    fn windows(&self) -> Vec<(String, &'static str)> {
        let fmt = |at: armageddon_proto::Timestamp| at.to_string().get(11..19).unwrap().to_owned();
        self.windows
            .lock()
            .unwrap()
            .iter()
            .map(|(w, s)| (format!("{}..{}", fmt(w.from()), fmt(w.to())), *s))
            .collect()
    }
}

impl Bridge for CappedWatcher {
    fn describe(&self) -> Describe {
        Describe::new("CappedWatcher", "1.0.0", "echo").event_kinds(["message.channel"])
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        Configured::ok().scope(Scope {
            id: "room:ops".parse().unwrap(),
            label: "#ops".into(),
            kind: "room".into(),
            interval_seconds: Some(self.interval),
        })
    }

    async fn scan(&self, scope: &Scope, window: Window, _ctx: &Ctx) -> Scanned {
        let width = window
            .to()
            .as_jiff()
            .duration_since(window.from().as_jiff());
        let width = Duration::try_from(width).unwrap_or(Duration::ZERO);
        let limit = *self.max_window.lock().unwrap();
        let (label, outcome) = if width > limit {
            (
                "partial",
                Scanned::partial(
                    vec![found(scope, window)],
                    ErrorCode::UpstreamError,
                    "too many items in the window",
                ),
            )
        } else {
            ("complete", Scanned::complete(vec![found(scope, window)]))
        };
        self.windows.lock().unwrap().push((window, label));
        outcome
    }

    fn options(&self) -> Options {
        self.options.clone()
    }
}

/// A `partial` scan shrinks the next window in half from the same start instead of widening it,
/// walks forward back to back once it fits (even below `scan_overlap`), and grows back to normal
/// once the burst passes.
#[tokio::test]
async fn a_partial_window_shrinks_instead_of_widening_and_catches_up() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    // 5-min interval & 5-min overlap; windows > 2 min return partial.
    let watcher = CappedWatcher::new(300, Duration::from_secs(120));
    let _started = start_with(watcher.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;

    // Initial scan: 09:55..10:00 (5 min) -> partial -> shrinks to 2m30s.
    until("initial partial", || {
        watcher.windows().len() == 1 && reports(&daemon).len() == 1 && waits(&clock) > 0
    })
    .await;
    assert_eq!(
        watcher.windows(),
        [("09:55:00..10:00:00".into(), "partial")]
    );

    // Tick 5 min to 10:05: retries 09:55:00..09:57:30 (2m30s, NOT 09:55..10:05) -> partial -> 1m15s.
    let w = waits(&clock);
    clock.advance(Duration::from_secs(300));
    until("second partial", || {
        watcher.windows().len() == 2 && reports(&daemon).len() == 2 && waits(&clock) > w
    })
    .await;
    assert_eq!(
        watcher.windows()[1],
        ("09:55:00..09:57:30".into(), "partial")
    );

    // Burst ends before the next tick (everything <= 1 h now fits).
    watcher.set_max_window(Duration::from_secs(3600));
    let w = waits(&clock);
    clock.advance(Duration::from_secs(300));
    // At 10:10: 09:55:00..09:56:15 (75s) completes, then catches up back to back all the way to 10:10!
    until("caught up to 10:10", || {
        watcher
            .windows()
            .last()
            .is_some_and(|(win, status)| win.ends_with("..10:10:00") && *status == "complete")
            && waits(&clock) > w
    })
    .await;

    let complete_after: Vec<String> = watcher
        .windows()
        .into_iter()
        .skip(2)
        .map(|(w, s)| {
            assert_eq!(s, "complete", "{w}");
            w
        })
        .collect();
    assert_eq!(
        complete_after,
        [
            "09:55:00..09:56:15",
            "09:56:15..09:57:30",
            "09:57:30..10:00:00",
            "10:00:00..10:02:30",
            "10:02:30..10:07:30",
            "10:07:30..10:10:00",
        ]
    );

    // Next tick (10:15) uses bounded overlap (5 min, since step is already 10 min) and completes in one scan.
    let w = waits(&clock);
    let before = watcher.windows().len();
    clock.advance(Duration::from_secs(300));
    until("next normal-looking scan", || {
        watcher.windows().len() == before + 1 && waits(&clock) > w
    })
    .await;
    assert_eq!(
        watcher.windows().last().unwrap(),
        &("10:05:00..10:15:00".into(), "complete")
    );
}

/// Even when the fitting window stays narrower than `scan_overlap` across multiple intervals, the
/// narrowed scope applies a bounded overlap (`<= step / 2`) so it never jumps back into a too-wide
/// window and stays caught up.
#[tokio::test]
async fn a_partial_window_keeps_progressing_through_a_sustained_burst_narrower_than_overlap() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    // 2-min interval, 5-min default overlap, only windows <= 60 s fit.
    let watcher = CappedWatcher::new(120, Duration::from_secs(60));
    let _started = start_with(watcher.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;

    // 10:00: 09:58..10:00 (2 min) -> partial -> shrinks to 60 s.
    until("initial partial", || {
        watcher.windows().len() == 1 && waits(&clock) > 0
    })
    .await;
    assert_eq!(
        watcher.windows(),
        [("09:58:00..10:00:00".into(), "partial")]
    );

    // 10:02: 09:58..09:59 (60s) complete, 09:59..10:00 (60s) complete -> doubles to 120s ->
    // 10:00..10:02 (120s) partial -> shrinks back to 60s with grow_after = 4.
    let w = waits(&clock);
    clock.advance(Duration::from_secs(120));
    until("bisect probe", || {
        watcher.windows().len() == 4 && waits(&clock) > w
    })
    .await;
    assert_eq!(
        &watcher.windows()[1..4],
        [
            ("09:58:00..09:59:00".into(), "complete"),
            ("09:59:00..10:00:00".into(), "complete"),
            ("10:00:00..10:02:00".into(), "partial"),
        ]
    );

    // 10:04: 4 consecutive 60s chunks (10:00..10:04) all complete without stalling!
    let w = waits(&clock);
    clock.advance(Duration::from_secs(120));
    until("caught up to 10:04", || {
        watcher
            .windows()
            .last()
            .is_some_and(|(win, status)| win.ends_with("..10:04:00") && *status == "complete")
            && waits(&clock) > w
    })
    .await;
    assert_eq!(
        &watcher.windows()[4..],
        [
            ("10:00:00..10:01:00".into(), "complete"),
            ("10:01:00..10:02:00".into(), "complete"),
            ("10:02:00..10:03:00".into(), "complete"),
            ("10:03:00..10:04:00".into(), "complete"),
        ]
    );
}

/// Repeated partials shrink down to the 1 s floor and stop shrinking; a `scan` request uses and
/// updates the narrowed window too.
#[tokio::test]
async fn a_partial_window_floors_at_one_second_and_a_scan_request_respects_it() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    // 4-second interval so shrinking 4s -> 2s -> 1s -> 1s takes just a few ticks.
    let mut watcher = CappedWatcher::new(4, Duration::ZERO);
    watcher.options.scan_overlap = Duration::from_secs(2);
    watcher.options.scan_step = Duration::from_secs(10);
    let started = start_with(watcher.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;

    // 10:00:00: 09:59:56..10:00:00 (4s) -> partial -> 2s.
    until("4s partial", || {
        watcher.windows().len() == 1 && waits(&clock) > 0
    })
    .await;
    // Scan request runs 09:59:56..09:59:58 (2s) -> partial -> 1s.
    assert_eq!(ask(&started, &call(1, "scan", json!({}))).await.0, 202);
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");

    // Next tick runs 09:59:56..09:59:57 (1s) -> partial -> stays at 1s.
    let w = waits(&clock);
    clock.advance(Duration::from_secs(4));
    until("1s partial", || {
        watcher.windows().len() == 3 && waits(&clock) > w
    })
    .await;
    // Another tick still stays at 1s (never shrinks to 0s, never widens).
    let w = waits(&clock);
    clock.advance(Duration::from_secs(4));
    until("second 1s partial", || {
        watcher.windows().len() == 4 && waits(&clock) > w
    })
    .await;
    assert_eq!(
        watcher.windows(),
        [
            ("09:59:56..10:00:00".into(), "partial"),
            ("09:59:56..09:59:58".into(), "partial"),
            ("09:59:56..09:59:57".into(), "partial"),
            ("09:59:56..09:59:57".into(), "partial"),
        ]
    );
}

/// At the outbox's cap a scan's events are refused: its report goes `failed`, and its window
/// comes again.
#[tokio::test]
async fn at_the_outbox_cap_a_scan_is_failed_and_its_window_comes_again() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let mut watcher = Watcher::new(&[("ops", Some(300))]);
    watcher.options.outbox_cap = 1;
    let _started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    scanned(&watcher, &daemon, &clock, 1).await;
    tick(&watcher, &daemon, &clock, 300, 2).await;
    assert_eq!(
        watcher.windows_of("room:ops"),
        ["09:55..10:00", "09:55..10:05"]
    );
    let seen = daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/scans").count() >= 2
        })
        .await;
    let report = &seen.iter().find(|s| s.path == "/v1/scans").unwrap().body["scans"][0];
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error"]["code"], "unavailable");
    assert!(daemon.of("/v1/events").is_empty());
}

/// Requests that run again at a start run `max_in_flight` at a time.
#[tokio::test]
async fn requests_run_again_at_a_start_at_most_max_in_flight_at_once() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let watcher = Watcher::new(&[]);
    let started = begin(watcher.clone(), &daemon, dir.path()).await;
    for n in 1..=2 {
        let held = call(n, "thread", json!({"ref": "echo:msg:ops:hold"}));
        assert_eq!(ask(&started, &held).await.0, 202);
    }
    until("both to hold", || {
        watcher.holding.load(Ordering::SeqCst) == 2
    })
    .await;
    started.running.stop(Duration::ZERO).await;

    let mut one = Watcher::new(&[]);
    one.options.max_in_flight = 1;
    let _restarted = begin(one.clone(), &daemon, dir.path()).await;
    until("one to hold", || one.holding.load(Ordering::SeqCst) == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(one.holding.load(Ordering::SeqCst), 1, "the other waits");
    one.gate.notify_one();
    until("the other to hold", || {
        one.holding.load(Ordering::SeqCst) == 2
    })
    .await;
    one.gate.notify_one();
    outcome(&daemon, 1).await;
    outcome(&daemon, 2).await;
}

/// Nothing is scanned until the daemon takes hello.
#[tokio::test]
async fn nothing_is_scanned_until_hello_is_accepted() {
    let daemon = FakeDaemon::start(|seen, _| {
        if seen.path == "/v1/hello" {
            Reply::Error(422, "invalid_hello", None)
        } else {
            Reply::Default
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300))]);
    let _started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(watcher.scans().is_empty());
    assert!(daemon.of("/v1/coverage").is_empty());

    daemon.script(|_, _| Reply::Default);
    // Hello is tried again a minute later.
    clock.advance(Duration::from_secs(60));
    until("a scan", || watcher.scans().len() == 1).await;
}

/// A request still running at its deadline is cut off and fails `expired`, and its place is
/// freed: past `max_in_flight` of them, requests are taken again.
#[tokio::test]
async fn a_request_past_its_deadline_is_cut_off_and_frees_its_place() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let mut watcher = Watcher::new(&[]);
    watcher.options.max_in_flight = 2;
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    for n in 1..=2 {
        let hangs = call(n, "thread", json!({"ref": "echo:msg:ops:hang"}));
        assert_eq!(ask(&started, &hangs).await.0, 202);
    }
    until("both to run", || watcher.asked.lock().unwrap().len() == 2).await;
    assert_eq!(ask(&started, &call(3, "test.ping", json!({}))).await.0, 429);

    clock.advance(Duration::from_secs(60 * 60));
    for n in 1..=2 {
        let expired = outcome(&daemon, n).await;
        assert_eq!(expired["status"], "failed");
        assert_eq!(expired["error"]["code"], "expired");
    }
    let warns = started.lines.at(Level::Warn);
    assert_eq!(
        warns.iter().filter(|l| l.contains(&id(1))).count(),
        1,
        "{warns:?}"
    );
    let mut ping = call(3, "test.ping", json!({}));
    ping["deadline"] = json!("2026-12-15T11:15:00Z");
    assert_eq!(ask(&started, &ping).await.0, 202);
    assert_eq!(outcome(&daemon, 3).await["result"], json!({"pong": true}));
}

/// A `scan` request scans no further than its deadline: a scan running then is cut off and
/// reported `failed`, and the outcome fails `expired`, counting the events already pushed.
#[tokio::test]
async fn a_scan_request_stops_at_its_deadline() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300)), ("dev", Some(600))]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    scanned(&watcher, &daemon, &clock, 2).await;
    watcher.answer("room:dev", &["hang"]);
    let mut scan = call(1, "scan", json!({}));
    scan["deadline"] = json!("2026-12-15T10:05:00Z");
    assert_eq!(ask(&started, &scan).await.0, 202);
    until("dev's scan to begin", || watcher.scans().len() == 4).await;

    clock.advance(Duration::from_secs(300));
    let cut = outcome(&daemon, 1).await;
    assert_eq!(cut["status"], "failed");
    assert_eq!(cut["error"]["code"], "expired");
    assert_eq!(cut["events"], 1, "ops's event went");
    let reports: Vec<Value> = daemon
        .of("/v1/scans")
        .iter()
        .flat_map(|s| s.body["scans"].as_array().cloned().unwrap())
        .filter(|r| r["request_id"] == id(1).as_str())
        .collect();
    let statuses: Vec<(&str, &str)> = reports
        .iter()
        .map(|r| (r["scope"].as_str().unwrap(), r["status"].as_str().unwrap()))
        .collect();
    assert_eq!(statuses, [("room:ops", "complete"), ("room:dev", "failed")]);
    assert_eq!(reports[1]["error"]["code"], "expired");
}

/// A scan that never returns is cut off at `scan_timeout`: its report goes `failed`, its window
/// comes again, and scanning goes on, a `scan` request's too.
#[tokio::test]
async fn a_scan_that_never_returns_is_cut_off_and_scanning_goes_on() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let mut watcher = Watcher::new(&[("ops", Some(300))]);
    watcher.options.scan_timeout = Duration::from_secs(600);
    watcher.answer("room:ops", &["hang"]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    until("the scan to begin", || watcher.scans().len() == 1).await;
    // A scan request waits behind it.
    assert_eq!(ask(&started, &call(1, "scan", json!({}))).await.0, 202);
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        clock.advance(Duration::from_secs(300));
    }
    let report = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/scans"))
        .await
        .into_iter()
        .find(|s| s.path == "/v1/scans")
        .unwrap();
    let report = &report.body["scans"][0];
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error"]["code"], "upstream_error");
    assert_eq!(
        report["error"]["message"],
        "the scan ran past 10 min and was cut off"
    );
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
    // The request's scan, then the scheduler's next, each from where the cut one began.
    until("the next scan", || watcher.scans().len() == 3).await;
    assert_eq!(
        watcher.windows_of("room:ops"),
        ["09:55..10:00", "09:55..10:10", "10:05..10:10"]
    );
    let warns = started.lines.at(Level::Warn);
    assert_eq!(
        warns.iter().filter(|l| l.contains("cut off")).count(),
        1,
        "{warns:?}"
    );
}

/// A `scan` request that gets its turn only after its deadline scans nothing, and fails
/// `expired`.
#[tokio::test]
async fn a_scan_request_whose_turn_comes_after_its_deadline_scans_nothing() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300))]);
    watcher.answer("room:ops", &["hang"]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    until("the scheduler's scan to begin", || {
        watcher.scans().len() == 1
    })
    .await;
    let mut scan = call(1, "scan", json!({}));
    scan["deadline"] = json!("2026-12-15T10:05:00Z");
    assert_eq!(ask(&started, &scan).await.0, 202);
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Past the scheduler's bound on its scan, and the request's deadline.
    clock.advance(SCAN_TIMEOUT);
    let late = outcome(&daemon, 1).await;
    assert_eq!(late["status"], "failed");
    assert_eq!(late["error"]["code"], "expired");
    assert_eq!(late["events"], 0);
    assert!(
        reports(&daemon)
            .iter()
            .all(|r| r["request_id"] != id(1).as_str()),
        "{:?}",
        reports(&daemon)
    );
}

/// A complete report of `room:ops` over `[from, to)`, as a bridge pushes its own.
fn own_report(from: &str, to: &str) -> armageddon_proto::ScanReport {
    serde_json::from_value(json!({
        "scan_id": "own-1",
        "scope": "room:ops",
        "window": {"from": from, "to": to},
        "status": "complete",
        "events": 0,
        "started_at": to,
        "finished_at": to
    }))
    .unwrap()
}

/// A complete report the bridge pushes itself moves where the SDK's scans resume, by the rule
/// the SDK's own follow: once it is queued, whatever the daemon then makes of it. The daemon
/// refuses both reports here, the bridge's and the SDK's, and each moves the point alike.
#[tokio::test]
async fn a_complete_report_the_bridge_pushes_moves_where_scans_resume() {
    let daemon = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/scans" => Reply::Error(422, "invalid_report", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[("ops", Some(300))]);
    watcher.unset.store(true, Ordering::SeqCst);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    let pushed = own_report("2026-12-15T08:00:00Z", "2026-12-15T09:30:00Z");
    started.ctx().push_scan(Vec::new(), pushed).await.unwrap();
    // A partial one moves nothing.
    let mut partial = own_report("2026-12-15T09:30:00Z", "2026-12-15T09:50:00Z");
    partial.status = armageddon_proto::ScanStatus::Partial;
    partial.scan_id = "own-2".try_into().unwrap();
    partial.error = Some(armageddon_proto::ErrorDetail::new(
        ErrorCode::RateLimited,
        "slow",
    ));
    started.ctx().push_scan(Vec::new(), partial).await.unwrap();

    watcher.unset.store(false, Ordering::SeqCst);
    started.ctx().reconfigure();
    until("the first scan", || watcher.scans().len() == 1).await;
    // Its report reaches the daemon, which refuses it; then the scheduler waits.
    until("the scan's report", || {
        reports(&daemon)
            .iter()
            .any(|r| r["scan_id"] != "own-1" && r["scan_id"] != "own-2")
    })
    .await;
    until("the scheduler to wait", || waits(&clock) > 0).await;
    clock.advance(Duration::from_secs(300));
    until("the second scan", || watcher.scans().len() == 2).await;
    // From the pushed report's end, less the overlap; then from the refused scan's end.
    assert_eq!(
        watcher.windows_of("room:ops"),
        ["09:25..10:00", "09:55..10:05"]
    );
}

/// A bridge rate-limited until 11:40.
#[derive(Clone)]
struct Limited;

impl Bridge for Limited {
    fn describe(&self) -> Describe {
        Describe::new("Limited", "1.0.0", "echo").event_kinds(["message.channel"])
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        Configured::degraded("Rate-limited").until("2026-12-15T11:40:00Z".parse().unwrap())
    }
}

/// `Configured::until` reaches the daemon in the status push that follows hello.
#[tokio::test]
async fn a_configured_until_is_told_to_the_daemon() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let _started = begin_with(Limited, &daemon, dir.path()).await;
    let seen = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/status"))
        .await;
    let status = seen.iter().find(|s| s.path == "/v1/status").unwrap();
    assert_eq!(
        status.body,
        json!({"state": "degraded", "message": "Rate-limited", "until": "2026-12-15T11:40:00Z"})
    );
}

/// `Ctx::sleep` waits on the SDK's clock: it ends when the clock has moved, not before.
#[tokio::test]
async fn ctx_sleep_waits_on_the_sdks_clock() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = Watcher::new(&[]);
    let started = started_on(&watcher, &daemon, dir.path(), &clock).await;
    let ctx = started.ctx().clone();
    let slept = tokio::spawn(async move { ctx.sleep(Duration::from_secs(90)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!slept.is_finished());
    clock.advance(Duration::from_secs(60));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!slept.is_finished());
    clock.advance(Duration::from_secs(30));
    tokio::time::timeout(WITHIN, slept).await.unwrap().unwrap();
}

/// Drop guard tracking global and per-scope in-flight scan concurrency (even on cancellation).
struct InFlightGuard {
    scope: String,
    in_flight: Arc<AtomicUsize>,
    per_scope: Arc<Mutex<HashMap<String, usize>>>,
}

impl InFlightGuard {
    fn enter(
        scope: &str,
        in_flight: &Arc<AtomicUsize>,
        peak: &Arc<AtomicUsize>,
        per_scope: &Arc<Mutex<HashMap<String, usize>>>,
        per_scope_peak: &Arc<Mutex<HashMap<String, usize>>>,
    ) -> Self {
        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        {
            let mut active = per_scope.lock().unwrap();
            let count = active.entry(scope.to_owned()).or_default();
            *count += 1;
            let mut peaks = per_scope_peak.lock().unwrap();
            let p = peaks.entry(scope.to_owned()).or_default();
            *p = (*p).max(*count);
        }
        Self {
            scope: scope.to_owned(),
            in_flight: in_flight.clone(),
            per_scope: per_scope.clone(),
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        let mut active = self.per_scope.lock().unwrap();
        if let Some(count) = active.get_mut(&self.scope) {
            *count = count.saturating_sub(1);
        }
    }
}

#[derive(Clone)]
enum ScopePlan {
    Fast,
    BarrierAndSleep(Arc<Barrier>, Duration),
    Sleep(Duration),
    Hold(Arc<Notify>),
    Hang,
}

#[derive(Clone)]
struct ConcurrentWatcher {
    scopes: Vec<(&'static str, u32)>,
    options: Options,
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    per_scope_in_flight: Arc<Mutex<HashMap<String, usize>>>,
    per_scope_peak: Arc<Mutex<HashMap<String, usize>>>,
    started: Arc<Mutex<Vec<String>>>,
    plans: Arc<Mutex<HashMap<String, VecDeque<ScopePlan>>>>,
    default_plan: Arc<Mutex<ScopePlan>>,
}

impl ConcurrentWatcher {
    fn new(scopes: &[(&'static str, u32)], max_concurrent_scans: usize) -> Self {
        Self {
            scopes: scopes.to_vec(),
            options: Options {
                scan_timeout: SCAN_TIMEOUT,
                max_concurrent_scans,
                ..Options::default()
            },
            in_flight: Arc::default(),
            peak: Arc::default(),
            per_scope_in_flight: Arc::default(),
            per_scope_peak: Arc::default(),
            started: Arc::default(),
            plans: Arc::default(),
            default_plan: Arc::new(Mutex::new(ScopePlan::Fast)),
        }
    }

    fn plan(&self, scope: &str, plans: Vec<ScopePlan>) {
        self.plans
            .lock()
            .unwrap()
            .insert(scope.to_owned(), plans.into());
    }

    fn set_default_plan(&self, plan: ScopePlan) {
        *self.default_plan.lock().unwrap() = plan;
    }

    fn reset_peaks(&self) {
        self.peak.store(0, Ordering::SeqCst);
        self.per_scope_peak.lock().unwrap().clear();
    }

    fn started_count(&self) -> usize {
        self.started.lock().unwrap().len()
    }

    fn started_of(&self, scope: &str) -> usize {
        self.started
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.as_str() == scope)
            .count()
    }
}

impl Bridge for ConcurrentWatcher {
    fn describe(&self) -> Describe {
        Describe::new("ConcurrentWatcher", "1.0.0", "echo").event_kinds(["message.channel"])
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        let mut configured = Configured::ok();
        for (name, interval) in &self.scopes {
            configured = configured.scope(Scope {
                id: format!("room:{name}").parse().unwrap(),
                label: format!("#{name}"),
                kind: "room".into(),
                interval_seconds: Some(*interval),
            });
        }
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, _ctx: &Ctx) -> Scanned {
        let name = scope.id.as_str().to_owned();
        let _guard = InFlightGuard::enter(
            &name,
            &self.in_flight,
            &self.peak,
            &self.per_scope_in_flight,
            &self.per_scope_peak,
        );
        self.started.lock().unwrap().push(name.clone());
        let plan = self
            .plans
            .lock()
            .unwrap()
            .get_mut(&name)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| self.default_plan.lock().unwrap().clone());
        match plan {
            ScopePlan::Fast => {}
            ScopePlan::BarrierAndSleep(barrier, delay) => {
                barrier.wait().await;
                tokio::time::sleep(delay).await;
            }
            ScopePlan::Sleep(delay) => {
                tokio::time::sleep(delay).await;
            }
            ScopePlan::Hold(notify) => {
                notify.notified().await;
            }
            ScopePlan::Hang => {
                std::future::pending::<()>().await;
            }
        }
        Scanned::complete(vec![found(scope, window)])
    }

    fn options(&self) -> Options {
        self.options.clone()
    }
}

/// `Sdk::start` rejects `max_concurrent_scans = 0` and `> 16` with `StartError::Describe`.
#[tokio::test]
async fn sdk_start_rejects_out_of_range_max_concurrent_scans() {
    let daemon = FakeDaemon::accepting().await;
    for bad in [0, 17] {
        let dir = tempfile::tempdir().unwrap();
        let watcher = ConcurrentWatcher::new(&[("a", 300)], bad);
        let err = Sdk::new(watcher, env(&daemon.url, dir.path()))
            .clock(FakeClock::manual())
            .start()
            .await
            .unwrap_err();
        match err {
            StartError::Describe(problems) => {
                let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
                assert_eq!(paths, ["options.max_concurrent_scans"], "bad={bad}");
            }
            other => panic!("expected Describe error for {bad}, got {other:?}"),
        }
    }
}

/// With `max_concurrent_scans = 4`, a `scan` request across 4 slow scopes runs all 4
/// concurrently (barrier + atomic peak == 4 + wall time below serial sum) and caps 6 scopes at 4.
#[tokio::test]
async fn concurrent_scan_request_runs_distinct_scopes_in_parallel_up_to_cap() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = ConcurrentWatcher::new(&[("a", 300), ("b", 300), ("c", 300), ("d", 300)], 4);
    let started = start_with(watcher.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;
    // Wait for initial scheduled scans to finish so the scheduler is idle on its 300s sleep.
    until("initial 4 scans", || {
        watcher.started_count() == 4 && reports(&daemon).len() == 4
    })
    .await;
    watcher.reset_peaks();

    let barrier = Arc::new(Barrier::new(4));
    let delay = Duration::from_millis(150);
    watcher.set_default_plan(ScopePlan::BarrierAndSleep(barrier, delay));

    let begin = Instant::now();
    assert_eq!(ask(&started, &call(1, "scan", json!({}))).await.0, 202);
    let done = outcome(&daemon, 1).await;
    let took = begin.elapsed();

    assert_eq!(done["status"], "completed");
    assert_eq!(done["events"], 4);
    assert_eq!(watcher.peak.load(Ordering::SeqCst), 4);
    assert!(
        took < delay * 3,
        "4 concurrent 150ms scans took {took:?}, expected well below 600ms serial sum"
    );
    let req_reports: Vec<Value> = reports(&daemon)
        .into_iter()
        .filter(|r| r["request_id"] == id(1).as_str())
        .collect();
    assert_eq!(req_reports.len(), 4);
    let run_id = &req_reports[0]["run_id"];
    assert!(run_id.is_string());
    assert!(
        req_reports
            .iter()
            .all(|r| r["status"] == "complete" && &r["run_id"] == run_id)
    );
    started.running.stop(Duration::from_secs(2)).await;

    // Now verify 6 scopes with max_concurrent_scans = 4 reaches 4 and never exceeds 4.
    let dir2 = tempfile::tempdir().unwrap();
    let daemon2 = FakeDaemon::accepting().await;
    let clock2 = FakeClock::manual();
    let six = ConcurrentWatcher::new(
        &[
            ("s1", 300),
            ("s2", 300),
            ("s3", 300),
            ("s4", 300),
            ("s5", 300),
            ("s6", 300),
        ],
        4,
    );
    let started2 = start_with(six.clone(), &daemon2, dir2.path(), clock2.clone(), |_| {}).await;
    until("initial 6 scans", || {
        six.started_count() == 6 && reports(&daemon2).len() == 6
    })
    .await;
    six.reset_peaks();
    let barrier4 = Arc::new(Barrier::new(4));
    for name in ["room:s1", "room:s2", "room:s3", "room:s4"] {
        six.plan(
            name,
            vec![ScopePlan::BarrierAndSleep(
                barrier4.clone(),
                Duration::from_millis(40),
            )],
        );
    }
    for name in ["room:s5", "room:s6"] {
        six.plan(name, vec![ScopePlan::Sleep(Duration::from_millis(40))]);
    }
    assert_eq!(ask(&started2, &call(2, "scan", json!({}))).await.0, 202);
    let done2 = outcome(&daemon2, 2).await;
    assert_eq!(done2["status"], "completed");
    assert_eq!(done2["events"], 6);
    assert_eq!(six.peak.load(Ordering::SeqCst), 4);
    started2.running.stop(Duration::from_secs(2)).await;
}

/// The scheduler runs up to `max_concurrent_scans` due scopes concurrently, and stopping
/// drains in-flight scans without starting new ones.
#[tokio::test]
async fn concurrent_scheduler_runs_due_scopes_in_parallel_and_drains_on_stop() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = ConcurrentWatcher::new(&[("a", 300), ("b", 300), ("c", 300), ("d", 300)], 4);
    let release = Arc::new(Notify::new());
    watcher.set_default_plan(ScopePlan::Hold(release.clone()));

    let started = start_with(watcher.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;
    until("all 4 scheduled scans in flight", || {
        watcher.in_flight.load(Ordering::SeqCst) == 4
    })
    .await;
    assert_eq!(watcher.peak.load(Ordering::SeqCst), 4);

    // Advance clock past the next interval before stopping, then stop while held:
    // in-flight scans finish, and no new scans start after stopping begins.
    clock.advance(Duration::from_secs(600));
    let stop_task = tokio::spawn(started.running.stop(Duration::from_secs(5)));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!stop_task.is_finished(), "stop waits for in-flight scans");

    release.notify_waiters();
    tokio::time::timeout(WITHIN, stop_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watcher.in_flight.load(Ordering::SeqCst), 0);
    assert_eq!(watcher.started_count(), 4, "no new scans began after stop");
}

/// Overlapping `scheduler` and `requested` scans never scan the same scope concurrently, while
/// distinct scopes in the same `scan` request still proceed in parallel.
#[tokio::test]
async fn same_scope_never_scans_concurrently_across_scheduler_and_requested() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher =
        ConcurrentWatcher::new(&[("ops", 300), ("dev", 300), ("qa", 300), ("prod", 300)], 4);
    let release_ops = Arc::new(Notify::new());
    // Scheduler holds on `room:ops`; other 3 scopes finish their initial scheduled scan fast.
    watcher.plan("room:ops", vec![ScopePlan::Hold(release_ops.clone())]);

    let started = start_with(watcher.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;
    until("ops held and others finished", || {
        watcher.started_of("room:ops") == 1
            && watcher.in_flight.load(Ordering::SeqCst) == 1
            && reports(&daemon).len() == 3
    })
    .await;

    // Ask for all 4 scopes now: dev, qa, prod must run concurrently with scheduler's held ops,
    // while ops waits for scheduler's ops to finish.
    let barrier3 = Arc::new(Barrier::new(3));
    for name in ["room:dev", "room:qa", "room:prod"] {
        watcher.plan(
            name,
            vec![ScopePlan::BarrierAndSleep(
                barrier3.clone(),
                Duration::from_millis(20),
            )],
        );
    }
    assert_eq!(ask(&started, &call(1, "scan", json!({}))).await.0, 202);
    until("dev, qa, prod finished requested scan", || {
        reports(&daemon)
            .iter()
            .filter(|r| r["request_id"] == id(1).as_str())
            .count()
            == 3
    })
    .await;
    // `room:ops` is still held by scheduler and has NOT started a second scan yet.
    assert_eq!(watcher.started_of("room:ops"), 1);
    assert_eq!(
        *watcher
            .per_scope_peak
            .lock()
            .unwrap()
            .get("room:ops")
            .unwrap(),
        1
    );

    // Release scheduler's `room:ops`; requested's `room:ops` runs next and completes the request.
    release_ops.notify_one();
    let done = outcome(&daemon, 1).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["events"], 4);
    assert_eq!(watcher.started_of("room:ops"), 2);
    for (scope, peak) in watcher.per_scope_peak.lock().unwrap().iter() {
        assert_eq!(
            *peak, 1,
            "scope {scope} ran concurrently with itself (peak {peak})"
        );
    }
    started.running.stop(Duration::from_secs(2)).await;
}

/// With `max_concurrent_scans = 4`, `call.deadline` cuts off all in-flight concurrent scopes
/// cleanly, keeps events pushed by completed scopes, reports `expired` for cut scopes, and
/// never starts scopes still queued past the deadline.
#[tokio::test]
async fn concurrent_scan_request_cuts_off_at_deadline() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let watcher = ConcurrentWatcher::new(
        &[
            ("s1", 300),
            ("s2", 300),
            ("s3", 300),
            ("s4", 300),
            ("s5", 300),
            ("s6", 300),
            ("s7", 300),
        ],
        4,
    );
    let started = start_with(watcher.clone(), &daemon, dir.path(), clock.clone(), |_| {}).await;
    until("initial 7 scans", || {
        watcher.started_count() == 7 && reports(&daemon).len() == 7
    })
    .await;

    // s1, s2 finish fast; s3..s6 hang concurrently (filling all 4 slots); s7 stays queued.
    for name in ["room:s3", "room:s4", "room:s5", "room:s6"] {
        watcher.plan(name, vec![ScopePlan::Hang]);
    }
    let mut scan = call(1, "scan", json!({}));
    scan["deadline"] = json!("2026-12-15T10:05:00Z");
    assert_eq!(ask(&started, &scan).await.0, 202);

    // Wait until s1 and s2 finished pushing and s3..s6 are all hanging in flight.
    until("2 fast done and 4 hanging in flight", || {
        watcher.in_flight.load(Ordering::SeqCst) == 4
            && reports(&daemon)
                .iter()
                .filter(|r| r["request_id"] == id(1).as_str())
                .count()
                == 2
    })
    .await;
    assert_eq!(watcher.started_of("room:s7"), 1, "s7 not started yet");

    // Advance to the request's deadline.
    clock.advance(Duration::from_secs(300));
    let cut = outcome(&daemon, 1).await;
    assert_eq!(cut["status"], "failed");
    assert_eq!(cut["error"]["code"], "expired");
    assert_eq!(cut["events"], 2, "s1 and s2 events counted");

    let req_reports: Vec<Value> = reports(&daemon)
        .into_iter()
        .filter(|r| r["request_id"] == id(1).as_str())
        .collect();
    assert_eq!(req_reports.len(), 6);
    let by_scope: HashMap<&str, &Value> = req_reports
        .iter()
        .map(|r| (r["scope"].as_str().unwrap(), r))
        .collect();
    let expected_complete: HashSet<&str> = ["room:s1", "room:s2"].into_iter().collect();
    let expected_expired: HashSet<&str> = ["room:s3", "room:s4", "room:s5", "room:s6"]
        .into_iter()
        .collect();
    for scope in &expected_complete {
        assert_eq!(by_scope[scope]["status"], "complete", "{scope}");
    }
    for scope in &expected_expired {
        assert_eq!(by_scope[scope]["status"], "failed", "{scope}");
        assert_eq!(by_scope[scope]["error"]["code"], "expired", "{scope}");
    }
    assert!(
        !by_scope.contains_key("room:s7"),
        "s7 must not be scanned past deadline"
    );
    assert_eq!(watcher.in_flight.load(Ordering::SeqCst), 0);
    started.running.stop(Duration::from_secs(2)).await;
}
