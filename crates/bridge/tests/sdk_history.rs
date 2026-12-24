//! Past windows through the SDK (SPEC §11.5), beside the live scans and without a trace in
//! them, and requests cancelled (§9.8).

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// covers their helpers too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_bridge::BridgeClient;
use armageddon_bridge::sdk::{
    Answered, Bridge, Configured, Ctx, Describe, Level, Options, Past, Scanned, Settings,
};
use armageddon_proto::hello::Scope;
use armageddon_proto::requests::RequestCall;
use armageddon_proto::{ErrorCode, Event, ScanReport, Timestamp, Window};
use serde_json::{Value, json};
use support::*;
use tokio::sync::Notify;

/// No interval is this long, so the clock's sleeps tell a scan's bound from the scheduler's.
const SCAN_TIMEOUT: Duration = Duration::from_secs(1777);
const HOUR: Duration = Duration::from_secs(60 * 60);
/// A window of the day before the bridge was connected.
const YESTERDAY: (&str, &str) = ("2026-12-14T08:00:00Z", "2026-12-14T20:00:00Z");

/// What a scan does before it answers `complete`, with one event.
#[derive(Clone)]
enum Plan {
    Answer(Past),
    /// Waits for `release`.
    Hold,
    Hang,
    Panic,
}

/// A bridge whose rooms have a past.
#[derive(Clone)]
struct Archive {
    scopes: Vec<(&'static str, Option<u32>)>,
    /// Configure says `needs_settings` while set.
    unset: Arc<AtomicBool>,
    /// The live scans and the past ones: each one's scope and window.
    live: Arc<Mutex<Vec<String>>>,
    past: Arc<Mutex<Vec<String>>>,
    live_plans: Arc<Mutex<VecDeque<Plan>>>,
    past_plans: Arc<Mutex<VecDeque<Plan>>>,
    release: Arc<Notify>,
    /// Scans and requests at work, however they end.
    working: Arc<AtomicUsize>,
    options: Options,
}

struct Working(Arc<AtomicUsize>);

impl Working {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count.clone())
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn named(scope: &Scope, window: Window) -> String {
    let short = |at: Timestamp| at.to_string().get(8..16).unwrap().to_owned();
    format!(
        "{} {}..{}",
        scope.label,
        short(window.from()),
        short(window.to())
    )
}

fn found(scope: &Scope, window: Window) -> Event {
    serde_json::from_value(json!({
        "id": format!("echo:msg:{}:{}", scope.label, window.from().as_jiff().as_second()),
        "kind": "message.channel",
        "occurred_at": window.from().to_string(),
        "scope": scope.id.as_str(),
        "subject": format!("echo:msg:{}:1", scope.label),
        "text": "found"
    }))
    .unwrap()
}

impl Archive {
    fn new(scopes: &[(&'static str, Option<u32>)]) -> Self {
        Self {
            scopes: scopes.to_vec(),
            unset: Arc::default(),
            live: Arc::default(),
            past: Arc::default(),
            live_plans: Arc::default(),
            past_plans: Arc::default(),
            release: Arc::default(),
            working: Arc::default(),
            options: Options {
                scan_timeout: SCAN_TIMEOUT,
                ..Options::default()
            },
        }
    }

    fn plan(&self, plan: Plan) {
        self.past_plans.lock().unwrap().push_back(plan);
    }

    fn live(&self) -> Vec<String> {
        self.live.lock().unwrap().clone()
    }

    fn past(&self) -> Vec<String> {
        self.past.lock().unwrap().clone()
    }

    fn working(&self) -> usize {
        self.working.load(Ordering::SeqCst)
    }

    async fn carry_out(&self, plan: Option<Plan>, scope: &Scope, window: Window) -> Past {
        let _working = Working::new(&self.working);
        match plan {
            Some(Plan::Answer(past)) => return past,
            Some(Plan::Hold) => self.release.notified().await,
            Some(Plan::Hang) => std::future::pending().await,
            Some(Plan::Panic) => panic!("the author's own words: secret-ish"),
            None => {}
        }
        Scanned::complete(vec![found(scope, window)]).into()
    }
}

impl Bridge for Archive {
    fn describe(&self) -> Describe {
        Describe::new("Archive", "1.0.0", "echo")
            .event_kinds(["message.channel"])
            .request("thread")
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        if self.unset.load(Ordering::SeqCst) {
            return Configured::needs_settings("Set a room");
        }
        self.scopes
            .iter()
            .fold(Configured::ok(), |configured, (name, interval)| {
                configured.scope(Scope {
                    id: format!("room:{name}").parse().unwrap(),
                    label: (*name).into(),
                    kind: "room".into(),
                    interval_seconds: *interval,
                })
            })
    }

    async fn scan(&self, scope: &Scope, window: Window, _ctx: &Ctx) -> Scanned {
        self.live.lock().unwrap().push(named(scope, window));
        let plan = self.live_plans.lock().unwrap().pop_front();
        self.carry_out(plan, scope, window).await.scanned
    }

    async fn history(&self, scope: &Scope, window: Window, _ctx: &Ctx) -> Past {
        self.past.lock().unwrap().push(named(scope, window));
        let plan = self.past_plans.lock().unwrap().pop_front();
        self.carry_out(plan, scope, window).await
    }

    /// Every request waits for `release`.
    async fn request(&self, _call: &RequestCall, _ctx: &Ctx) -> Answered {
        let _working = Working::new(&self.working);
        self.release.notified().await;
        Answered::events(Vec::new())
    }

    fn options(&self) -> Options {
        self.options.clone()
    }
}

async fn begin(bridge: &Archive, daemon: &FakeDaemon, dir: &Path, clock: &FakeClock) -> Started {
    let started = start_with(bridge.clone(), daemon, dir, clock.clone(), |_| {}).await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    started
}

/// Waits until `n` live scans have run and been reported, and the scheduler waits for the clock
/// after its `waited`-th wait: `scans.json` is written by then.
async fn settled(
    bridge: &Archive,
    daemon: &FakeDaemon,
    clock: &FakeClock,
    n: usize,
    waited: usize,
) {
    let live = || {
        reports(daemon)
            .iter()
            .filter(|r| !r["scan_id"].as_str().unwrap().starts_with("history-"))
            .count()
    };
    until("the live scans", || bridge.live().len() == n).await;
    until("their reports", || live() == n).await;
    until("the scheduler to wait", || waits(clock) > waited).await;
}

fn waits(clock: &FakeClock) -> usize {
    clock
        .sleeps()
        .iter()
        .filter(|d| **d != SCAN_TIMEOUT)
        .count()
}

async fn tick(bridge: &Archive, daemon: &FakeDaemon, clock: &FakeClock, by: u64, n: usize) {
    let waited = waits(clock);
    clock.advance(Duration::from_secs(by));
    settled(bridge, daemon, clock, n, waited).await;
}

/// A `history` request, with a deadline further off than any scan's bound.
fn past(n: u32, scope: &str, (from, to): (&str, &str)) -> Value {
    let mut call = call(
        n,
        "history",
        json!({"scope": scope, "window": {"from": from, "to": to}}),
    );
    call["deadline"] = json!("2026-12-15T20:00:00Z");
    call
}

async fn cancel(started: &Started, id: &str) -> (u16, Value) {
    let url = started.url(&format!("/v1/requests/{id}"));
    read(http().delete(url).bearer_auth(TOKEN).send().await.unwrap()).await
}

/// The reports that answer request `n`, each read as its type.
fn answers(daemon: &FakeDaemon, n: u32) -> Vec<ScanReport> {
    reports(daemon)
        .into_iter()
        .filter(|r| r["request_id"] == id(n).as_str())
        .map(|r| serde_json::from_value(r).unwrap())
        .collect()
}

fn events_of(daemon: &FakeDaemon, n: u32) -> Vec<Value> {
    daemon
        .of("/v1/events")
        .iter()
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap())
        .filter(|e| e["request_id"] == id(n).as_str())
        .collect()
}

fn outcomes_of(daemon: &FakeDaemon, n: u32) -> Vec<Value> {
    let mut outcomes = daemon.outcomes();
    outcomes.retain(|o| o["request_id"] == id(n).as_str());
    outcomes
}

fn was_cancelled(outcome: &Value) {
    assert_eq!(outcome["status"], "failed", "{outcome}");
    assert_eq!(outcome["error"]["code"], "expired", "{outcome}");
    assert_eq!(outcome["error"]["message"], "it was cancelled");
}

fn scans_json(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join("scans.json")).unwrap()
}

/// `history` is declared, and taken, only when a scope is scanned, with the longest window.
#[tokio::test]
async fn history_is_declared_only_when_a_scope_is_scanned() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let started = begin(
        &Archive::new(&[("hooks", None)]),
        &daemon,
        dir.path(),
        &clock,
    )
    .await;
    let hello = &daemon.of("/v1/hello")[0].body;
    assert_eq!(
        hello["request_kinds"],
        json!([{"kind": "thread"}, {"kind": "test.ping"}])
    );
    assert_eq!(hello["limits"], json!({"max_in_flight": 4}));
    let (status, error, _) = ask(&started, &past(1, "room:hooks", YESTERDAY)).await;
    assert_eq!(
        (status, &error["error"]["code"]),
        (422, &json!("unknown_kind"))
    );

    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let mut bridge = Archive::new(&[("ops", Some(300)), ("hooks", None)]);
    bridge.options.history_step = 7 * 24 * HOUR;
    let _started = begin(&bridge, &daemon, dir.path(), &clock).await;
    let hello = &daemon.of("/v1/hello")[0].body;
    assert_eq!(
        hello["request_kinds"],
        json!([{"kind": "scan"}, {"kind": "history"}, {"kind": "thread"}, {"kind": "test.ping"}])
    );
    assert_eq!(
        hello["limits"],
        json!({"max_in_flight": 4, "history_seconds": 604_800})
    );
}

/// The events, then one report, then the outcome, each with the request's id.
#[tokio::test]
async fn a_past_window_brings_its_events_then_one_report_then_the_outcome() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;
    let (status, body, _) = ask(&started, &past(1, "room:ops", YESTERDAY)).await;
    assert_eq!((status, &body), (202, &json!({"status": "accepted"})));

    let done = outcome(&daemon, 1).await;
    assert_eq!(
        (&done["status"], &done["events"]),
        (&json!("completed"), &json!(1))
    );
    assert_eq!(bridge.past(), ["ops 14T08:00..14T20:00"]);
    let [report] = &answers(&daemon, 1)[..] else {
        panic!("{:?}", answers(&daemon, 1))
    };
    let asked = json!({"from": YESTERDAY.0, "to": YESTERDAY.1});
    assert_eq!(serde_json::to_value(report.window).unwrap(), asked);
    assert_eq!(serde_json::to_value(report.status).unwrap(), "complete");
    assert_eq!((report.events, &report.note), (1, &None));
    let events = events_of(&daemon, 1);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["scan_id"], report.scan_id.as_str());

    let has = |s: &Seen, field: &str| {
        s.body[field]
            .as_array()
            .is_some_and(|items| items.iter().any(|i| i["request_id"] == id(1).as_str()))
    };
    let events_at = index_of(&daemon, |s| has(s, "events"));
    let scans_at = index_of(&daemon, |s| has(s, "scans"));
    let outcome_at = index_of(&daemon, |s| has(s, "outcomes"));
    assert!(events_at < scans_at && scans_at < outcome_at);
}

/// The live scans, those of the same scope and a `scan` request too, keep their windows and
/// their only slot while a past window is scanned, and nothing of the past is in `scans.json`.
#[tokio::test]
async fn live_scans_go_on_as_they_were_while_the_past_is_scanned() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    assert_eq!(bridge.options.max_concurrent_scans, 1);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;

    bridge.plan(Plan::Hold);
    let held = past(1, "room:ops", YESTERDAY);
    assert_eq!(ask(&started, &held).await.0, 202);
    until("the past to be scanned", || bridge.past().len() == 1).await;
    tick(&bridge, &daemon, &clock, 300, 2).await;
    tick(&bridge, &daemon, &clock, 300, 3).await;
    assert_eq!(ask(&started, &call(2, "scan", json!({}))).await.0, 202);
    assert_eq!(outcome(&daemon, 2).await["status"], "completed");
    assert!(outcomes_of(&daemon, 1).is_empty(), "still at work");

    let before = scans_json(dir.path());
    bridge.release.notify_one();
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
    // One that ends after the last live window did: a live one would move the point there.
    clock.advance(Duration::from_secs(240));
    let near = past(
        3,
        "room:ops",
        ("2026-12-15T09:00:00Z", "2026-12-15T10:14:00Z"),
    );
    assert_eq!(ask(&started, &near).await.0, 202);
    assert_eq!(outcome(&daemon, 3).await["status"], "completed");
    assert_eq!(scans_json(dir.path()), before);

    tick(&bridge, &daemon, &clock, 60, 5).await;
    let live = [
        "ops 15T09:55..15T10:00",
        "ops 15T09:55..15T10:05",
        "ops 15T10:00..15T10:10",
        "ops 15T10:05..15T10:10",
        "ops 15T10:05..15T10:15",
    ];
    assert_eq!(bridge.live(), live);
    // The next start resumes from the live scans' point too.
    started.running.stop(Duration::from_secs(5)).await;
    clock.advance(Duration::from_secs(300));
    let _started = begin(&bridge, &daemon, dir.path(), &clock).await;
    until("a live scan", || bridge.live().len() == 6).await;
    assert_eq!(bridge.live()[5], "ops 15T10:10..15T10:20");
}

/// A live scan that takes its time, in the only slot and of the same scope, doesn't hold up the
/// past.
#[tokio::test]
async fn the_past_waits_for_no_live_scan() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    bridge.live_plans.lock().unwrap().push_back(Plan::Hang);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    until("the live scan", || bridge.live().len() == 1).await;
    let asked = past(1, "room:ops", YESTERDAY);
    assert_eq!(ask(&started, &asked).await.0, 202);
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
    assert_eq!(bridge.working(), 1, "the live one is still at it");
}

/// One at a time, in a place of its own: neither counted in `max_in_flight` nor held up by it.
#[tokio::test]
async fn one_past_window_at_a_time_in_a_place_of_its_own() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let mut bridge = Archive::new(&[("ops", Some(300))]);
    bridge.options.max_in_flight = 1;
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;

    let thread = |n| call(n, "thread", json!({"ref": "echo:msg:ops:1"}));
    assert_eq!(ask(&started, &thread(1)).await.0, 202);
    bridge.plan(Plan::Hang);
    let first = past(2, "room:ops", YESTERDAY);
    assert_eq!(ask(&started, &first).await.0, 202);
    until("both to run", || bridge.working() == 2).await;

    let (status, error, after) = ask(&started, &past(3, "room:ops", YESTERDAY)).await;
    assert_eq!(status, 429);
    assert_eq!(error["error"]["code"], "rate_limited");
    assert_eq!(after.as_deref(), Some("2"));
    assert_eq!(ask(&started, &thread(4)).await.0, 429);
    bridge.release.notify_one();
    outcome(&daemon, 1).await;
    assert_eq!(
        ask(&started, &thread(4)).await.0,
        202,
        "the past isn't counted"
    );
    // The one that runs is known by its id.
    let (status, body, _) = ask(&started, &first).await;
    assert_eq!((status, &body), (200, &json!({"status": "pending"})));
}

/// What the source no longer has is left out of the report's window, which says why.
#[tokio::test]
async fn a_source_that_begins_later_narrows_the_window() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    let (from, to) = YESTERDAY;
    let noon = "2026-12-14T12:00:00Z";
    for (n, since, begins, note) in [
        (1, noon, noon, Some("It keeps 90 days")),
        // All of it is gone: an empty window, at its end.
        (2, "2026-12-15T00:00:00Z", to, Some("It keeps 90 days")),
        // Nothing of it is.
        (3, "2026-12-01T00:00:00Z", from, None),
        (4, from, from, None),
    ] {
        let had = Past::from(Scanned::complete(Vec::new()));
        // The source's own text: the person sees it on one line.
        bridge.plan(Plan::Answer(
            had.since(since.parse().unwrap(), "It keeps\n90 days"),
        ));
        assert_eq!(ask(&started, &past(n, "room:ops", YESTERDAY)).await.0, 202);
        assert_eq!(outcome(&daemon, n).await["status"], "completed");
        let reports = answers(&daemon, n);
        assert_eq!(reports.len(), 1, "{n}");
        assert_eq!(reports[0].window.from().to_string(), begins, "{n}");
        assert_eq!(reports[0].window.to().to_string(), to, "{n}");
        assert_eq!(reports[0].note.as_deref(), note, "{n}");
    }
}

/// A window read in part, not at all, or by a scan that panicked: the report says so, and the
/// outcome is `completed`, since the report is the answer.
#[tokio::test]
async fn a_window_read_in_part_or_not_at_all_is_reported_so() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;
    let before = scans_json(dir.path());
    let some = vec![event(1), event(2)];
    for (n, plan, status, code, events) in [
        (
            1,
            Plan::Answer(Scanned::partial(some, ErrorCode::TooLarge, "1000 of 4000").into()),
            "partial",
            "too_large",
            2,
        ),
        (
            2,
            Plan::Answer(Scanned::failed(ErrorCode::RateLimited, "Slow down").into()),
            "failed",
            "rate_limited",
            0,
        ),
        (3, Plan::Panic, "failed", "internal", 0),
    ] {
        bridge.plan(plan);
        assert_eq!(ask(&started, &past(n, "room:ops", YESTERDAY)).await.0, 202);
        let done = outcome(&daemon, n).await;
        assert_eq!(
            (&done["status"], &done["events"]),
            (&json!("completed"), &json!(events))
        );
        let reports = answers(&daemon, n);
        assert_eq!(reports.len(), 1, "{n}");
        let report = serde_json::to_value(&reports[0]).unwrap();
        assert_eq!(
            (&report["status"], &report["error"]["code"]),
            (&json!(status), &json!(code))
        );
        assert_eq!(events_of(&daemon, n).len(), events);
    }
    assert_eq!(scans_json(dir.path()), before);
    let errors = started.lines.at(Level::Error);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(&id(3)));
    assert!(!format!("{:?}{}", daemon.seen(), started.lines.text()).contains("secret-ish"));
}

/// A past scan runs no longer than `scan_timeout`, nor past its request's deadline: a failed
/// report says that time ran out, and the next one runs.
#[tokio::test]
async fn a_past_scan_that_takes_too_long_is_cut_off() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let mut bridge = Archive::new(&[("ops", Some(86_400))]);
    bridge.options.scan_timeout = Duration::from_secs(600);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    until("the live scan", || reports(&daemon).len() == 1).await;

    let bound = |seconds| {
        let clock = clock.clone();
        async move {
            let is = Duration::from_secs(seconds);
            until("the bound", || clock.sleeps().last() == Some(&is)).await;
        }
    };
    bridge.plan(Plan::Hang);
    assert_eq!(ask(&started, &past(1, "room:ops", YESTERDAY)).await.0, 202);
    until("it to run", || bridge.past().len() == 1).await;
    bound(600).await;
    clock.advance(Duration::from_secs(600));
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
    let error = answers(&daemon, 1)[0].error.clone().unwrap();
    assert_eq!(error.code, ErrorCode::Expired);
    assert_eq!(error.message, "the scan ran past 10 min and was cut off");

    bridge.plan(Plan::Hang);
    let mut soon = past(2, "room:ops", YESTERDAY);
    soon["deadline"] = json!("2026-12-15T10:15:00Z");
    assert_eq!(ask(&started, &soon).await.0, 202);
    until("it to run", || bridge.past().len() == 2).await;
    bound(300).await;
    clock.advance(Duration::from_secs(300));
    let cut = outcome(&daemon, 2).await;
    assert_eq!(
        (&cut["status"], &cut["error"]["code"]),
        (&json!("failed"), &json!("expired"))
    );
    let reports = answers(&daemon, 2);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].error.as_ref().unwrap().code, ErrorCode::Expired);

    assert_eq!(ask(&started, &past(3, "room:ops", YESTERDAY)).await.0, 202);
    assert_eq!(outcome(&daemon, 3).await["events"], 1);
    assert_eq!(bridge.working(), 0);
}

/// With no room in the outbox, the report goes alone, as `failed`.
#[tokio::test]
async fn at_the_outbox_cap_a_past_window_is_reported_failed() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let mut bridge = Archive::new(&[("ops", Some(300))]);
    bridge.options.outbox_cap = 1;
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    assert_eq!(ask(&started, &past(1, "room:ops", YESTERDAY)).await.0, 202);
    let done = outcome(&daemon, 1).await;
    assert_eq!(
        (&done["status"], &done["events"]),
        (&json!("completed"), &json!(0))
    );
    let reports = answers(&daemon, 1);
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].error.as_ref().unwrap().code,
        ErrorCode::Unavailable
    );
    assert!(events_of(&daemon, 1).is_empty());
}

/// Refused with the field at fault, before anything runs or is kept.
#[tokio::test]
async fn a_window_that_isnt_a_past_one_is_refused_at_its_field() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300)), ("hooks", None)]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    let now = "2026-12-15T10:00:00Z";
    for (scope, window, field) in [
        ("room:nope", YESTERDAY, "params.scope"),
        ("room:hooks", YESTERDAY, "params.scope"),
        ("room:ops", (now, now), "params.window"),
        ("room:ops", (now, "2026-12-15T09:00:00Z"), "params.window"),
        ("room:ops", ("2026-12-14T09:59:59Z", now), "params.window"),
        (
            "room:ops",
            ("2026-12-15T09:00:00Z", "2026-12-15T10:00:01Z"),
            "params.window.to",
        ),
    ] {
        let (status, error, _) = ask(&started, &past(1, scope, window)).await;
        assert_eq!(status, 422, "{field}: {error}");
        assert_eq!(error["error"]["code"], "invalid_params", "{error}");
        assert_eq!(error["error"]["field"], field, "{error}");
    }
    let (status, error, _) = ask(&started, &call(1, "history", json!({}))).await;
    assert_eq!(
        (status, &error["error"]["field"]),
        (422, &json!("params.scope"))
    );
    assert!(bridge.past().is_empty());

    // A whole day that ends now is the most it takes, and the same id is new.
    let day = past(1, "room:ops", ("2026-12-14T10:00:00Z", now));
    assert_eq!(ask(&started, &day).await.0, 202);
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
}

/// Cancelled at work: the scan ends there, nothing of it is pushed but a failed outcome, and the
/// next one can run at once. The live scans don't notice.
#[tokio::test]
async fn a_past_window_is_cancelled_while_it_is_scanned() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;
    let before = scans_json(dir.path());
    bridge.plan(Plan::Hold);
    let asked = past(1, "room:ops", YESTERDAY);
    assert_eq!(ask(&started, &asked).await.0, 202);
    until("it to run", || bridge.working() == 1).await;

    let client = BridgeClient::new(started.running.base_url().clone(), TOKEN).unwrap();
    assert!(
        client
            .cancel_request(&id(1).parse().unwrap())
            .await
            .unwrap()
    );
    assert_eq!(ask(&started, &past(2, "room:ops", YESTERDAY)).await.0, 202);
    was_cancelled(&outcome(&daemon, 1).await);
    until("the scan to end", || bridge.working() == 0).await;
    assert_eq!(outcome(&daemon, 2).await["status"], "completed");

    // Again, and after the end: the same, and one outcome each.
    assert_eq!(cancel(&started, &id(1)).await.0, 204);
    assert_eq!(cancel(&started, &id(2)).await.0, 204);
    let (status, reply, _) = ask(&started, &asked).await;
    assert_eq!((status, &reply["status"]), (200, &json!("final")));
    was_cancelled(&reply["outcome"]);
    tick(&bridge, &daemon, &clock, 300, 2).await;
    assert_eq!(outcomes_of(&daemon, 1).len(), 1);
    assert_eq!(outcomes_of(&daemon, 2).len(), 1);
    assert!(answers(&daemon, 1).is_empty() && events_of(&daemon, 1).is_empty());
    assert_eq!(bridge.live()[1], "ops 15T09:55..15T10:05");
    assert_ne!(
        scans_json(dir.path()),
        before,
        "only the live scan moved it"
    );

    // It stays cancelled after a restart.
    started.running.stop(Duration::from_secs(5)).await;
    let _started = begin(&bridge, &daemon, dir.path(), &clock).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bridge.past().len(), 2);
}

/// A request never received is `404`, and no call works without the token.
#[tokio::test]
async fn cancelling_what_was_never_asked_is_not_found() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let started = begin(&Archive::new(&[]), &daemon, dir.path(), &clock).await;
    let client = BridgeClient::new(started.running.base_url().clone(), TOKEN).unwrap();
    assert!(
        !client
            .cancel_request(&id(1).parse().unwrap())
            .await
            .unwrap()
    );
    let (status, error) = cancel(&started, "not-an-id").await;
    assert_eq!(
        (status, &error["error"]["code"]),
        (404, &json!("not_found"))
    );
    let stranger = http().delete(started.url(&format!("/v1/requests/{}", id(1))));
    assert_eq!(stranger.send().await.unwrap().status().as_u16(), 401);
    assert!(daemon.outcomes().is_empty());
}

/// Every kind of request can be cancelled: one the bridge answers, and a `scan`, whose scope is
/// free for the scheduler again and resumes where it did before.
#[tokio::test]
async fn a_thread_and_a_scan_request_are_cancelled_too() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;
    let thread = call(1, "thread", json!({"ref": "echo:msg:ops:1"}));
    assert_eq!(ask(&started, &thread).await.0, 202);
    bridge.live_plans.lock().unwrap().push_back(Plan::Hang);
    assert_eq!(ask(&started, &call(2, "scan", json!({}))).await.0, 202);
    until("both to run", || bridge.working() == 2).await;
    for n in [1, 2] {
        assert_eq!(cancel(&started, &id(n)).await.0, 204);
        was_cancelled(&outcome(&daemon, n).await);
    }
    until("both to end", || bridge.working() == 0).await;
    assert!(answers(&daemon, 2).is_empty());

    clock.advance(Duration::from_secs(300));
    until("the next live scan", || bridge.live().len() == 3).await;
    assert_eq!(bridge.live()[2], "ops 15T09:55..15T10:05");
}

/// Cancelled before it begins, a request never reaches the bridge: here those that a restart
/// brings back, one that waits for a place and one for the bridge to be configured.
#[tokio::test]
async fn a_request_is_cancelled_before_it_begins() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;
    bridge.plan(Plan::Hang);
    assert_eq!(ask(&started, &past(1, "room:ops", YESTERDAY)).await.0, 202);
    for n in [2, 3] {
        let thread = call(n, "thread", json!({"ref": "echo:msg:ops:1"}));
        assert_eq!(ask(&started, &thread).await.0, 202);
    }
    until("all to run", || bridge.working() == 3).await;
    started.running.stop(Duration::ZERO).await;

    let mut again = Archive::new(&[("ops", Some(300))]);
    again.options.max_in_flight = 1;
    again.unset.store(true, Ordering::SeqCst);
    let started = begin(&again, &daemon, dir.path(), &clock).await;
    until("one to run", || again.working() == 1).await;
    for n in [1, 2, 3] {
        assert_eq!(cancel(&started, &id(n)).await.0, 204);
        was_cancelled(&outcome(&daemon, n).await);
    }
    again.unset.store(false, Ordering::SeqCst);
    started.ctx().reconfigure();
    until("a live scan", || again.live().len() == 1).await;
    until("nothing to run", || again.working() == 0).await;
    assert!(again.past().is_empty());
    // And its place is free.
    assert_eq!(ask(&started, &past(4, "room:ops", YESTERDAY)).await.0, 202);
    assert_eq!(outcome(&daemon, 4).await["status"], "completed");
}

/// A stopping bridge doesn't wait for the past. The window is scanned again at the next start,
/// once the bridge is configured, if its deadline is still ahead.
#[tokio::test]
async fn a_past_window_cut_off_by_a_stop_is_scanned_again_at_the_next_start() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    settled(&bridge, &daemon, &clock, 1, 0).await;
    bridge.plan(Plan::Hang);
    assert_eq!(ask(&started, &past(1, "room:ops", YESTERDAY)).await.0, 202);
    until("it to run", || bridge.working() == 1).await;
    let stopping = Instant::now();
    started.running.stop(Duration::from_secs(20)).await;
    assert!(stopping.elapsed() < Duration::from_secs(10));

    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
    assert_eq!(bridge.past().len(), 2);
    assert_eq!(
        (answers(&daemon, 1).len(), events_of(&daemon, 1).len()),
        (1, 1)
    );

    // Its deadline passes while the bridge is down.
    bridge.plan(Plan::Hang);
    assert_eq!(ask(&started, &past(2, "room:ops", YESTERDAY)).await.0, 202);
    until("it to run", || bridge.working() == 1).await;
    started.running.stop(Duration::ZERO).await;
    clock.advance(24 * HOUR);
    let _started = begin(&bridge, &daemon, dir.path(), &clock).await;
    let late = outcome(&daemon, 2).await;
    assert_eq!(
        (&late["status"], &late["error"]["code"]),
        (&json!("failed"), &json!("expired"))
    );
    assert_eq!(bridge.past().len(), 3);
}

/// A crash can lose the end of the requests' journal, so a window already reported is scanned
/// again: its report has the id of the first, for the daemon to know it by.
#[tokio::test]
async fn a_second_report_of_a_past_window_has_the_first_ones_id() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let bridge = Archive::new(&[("ops", Some(300))]);
    let started = begin(&bridge, &daemon, dir.path(), &clock).await;
    bridge.plan(Plan::Hold);
    assert_eq!(ask(&started, &past(1, "room:ops", YESTERDAY)).await.0, 202);
    until("it to run", || bridge.past().len() == 1).await;
    let journal = dir.path().join("requests").join("journal");
    let received = std::fs::read(&journal).unwrap();
    bridge.release.notify_one();
    outcome(&daemon, 1).await;
    started.running.stop(Duration::from_secs(5)).await;

    std::fs::write(&journal, received).unwrap();
    let _started = begin(&bridge, &daemon, dir.path(), &clock).await;
    until("a second report", || answers(&daemon, 1).len() == 2).await;
    let reports = answers(&daemon, 1);
    assert_eq!(reports[0].scan_id, reports[1].scan_id);
    let events = events_of(&daemon, 1);
    assert_eq!(events[0]["id"], events[1]["id"]);
}

/// A bridge with no `history` of its own, whose `scan` pushes what it finds itself.
#[derive(Clone)]
struct Pushes;

impl Bridge for Pushes {
    fn describe(&self) -> Describe {
        Describe::new("Pushes", "1.0.0", "echo").event_kinds(["message.channel"])
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        Configured::ok().scope(Scope {
            id: "room:ops".parse().unwrap(),
            label: "ops".into(),
            kind: "room".into(),
            interval_seconds: Some(86_400),
        })
    }

    async fn scan(&self, _scope: &Scope, window: Window, ctx: &Ctx) -> Scanned {
        if window.to() < ctx.now() {
            ctx.push_events(vec![event(1)]).await.unwrap();
            let mut own = report("own-1", 1);
            own.window = window;
            ctx.push_scan(vec![event(2)], own).await.unwrap();
        }
        Scanned::complete(vec![event(3)])
    }
}

/// By default the past is scanned as the present is. Whatever such a scan pushes by itself is
/// the request's too, and moves nothing.
#[tokio::test]
async fn what_a_scan_of_the_past_pushes_itself_is_the_requests_too() {
    let (daemon, dir) = (FakeDaemon::accepting().await, tempfile::tempdir().unwrap());
    let clock = FakeClock::manual();
    let started = start_with(Pushes, &daemon, dir.path(), clock.clone(), |_| {}).await;
    until("the live scan", || reports(&daemon).len() == 1).await;
    until("the scheduler to wait", || !clock.sleeps().is_empty()).await;
    clock.advance(HOUR);
    let window = ("2026-12-15T10:00:00Z", "2026-12-15T10:59:00Z");
    assert_eq!(ask(&started, &past(1, "room:ops", window)).await.0, 202);
    assert_eq!(outcome(&daemon, 1).await["status"], "completed");
    let ids: Vec<Value> = events_of(&daemon, 1)
        .iter()
        .map(|e| e["id"].clone())
        .collect();
    assert_eq!(ids, ["echo:msg:ops:1", "echo:msg:ops:2", "echo:msg:ops:3"]);
    assert_eq!(answers(&daemon, 1).len(), 2);
    // Where the live one ended, less the overlap.
    let mut scan = call(2, "scan", json!({}));
    scan["deadline"] = json!("2026-12-15T20:00:00Z");
    assert_eq!(ask(&started, &scan).await.0, 202);
    outcome(&daemon, 2).await;
    let next = reports(&daemon).pop().unwrap();
    assert_eq!(next["window"]["from"], "2026-12-15T09:55:00Z");
}
