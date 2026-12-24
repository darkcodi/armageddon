//! Past windows, against a fake Splunk with weeks of log lines and fired alerts.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Past, Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{ErrorCode, ErrorDetail, Event, Secret, Timestamp, Window};
use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use common::{
    CUSTODY, GW_ERRORS, SPLUNK_TOKEN, SPOT, WITHIN, counted_query, ids, json_of, put_settings,
    query, reports,
};
use reqwest::Url;
use serde_json::{Value, json};
use splunk_bridge::SplunkBridge;
use splunk_bridge::alerts::FiredCache;
use splunk_bridge::bridge::Session;
use splunk_bridge::client::{Splunk, User};
use splunk_bridge::scan::{Limits, Memory, history, scan};
use splunk_bridge::settings::Config;

const GW: &str = "query:gw-errors";
const OWNER: &str = "owner:tf-api-custody-alerting";
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
/// 2026-12-15T10:00:00Z.
const NOW: i64 = 1_797_328_800;

#[derive(Default)]
struct World {
    /// The time of each line, in seconds.
    lines: Vec<i64>,
    /// The time and owner of each fired alert that Splunk still lists.
    fired: Vec<(i64, &'static str)>,
    /// Each search: its time range and how many rows it asks for.
    searches: Vec<(i64, i64, usize)>,
    /// How many pages of fired alerts were asked for.
    pages: usize,
    /// Searches at work now, and the most there ever were.
    working: usize,
    peak: usize,
    delay: Duration,
    fail: Option<u16>,
    warning: Option<&'static str>,
}

type Shared = Arc<Mutex<World>>;

fn at(seconds: i64) -> Timestamp {
    splunk_bridge::events::from_millis(seconds * 1000).unwrap()
}

fn between(from: i64, to: i64) -> Window {
    Window::new(at(from), at(to)).unwrap()
}

fn form(text: &str) -> BTreeMap<String, String> {
    let url = Url::parse(&format!("http://form.invalid/?{text}")).unwrap();
    url.query_pairs().into_owned().collect()
}

fn line(second: i64) -> Value {
    json!({
        "_time": at(second).to_string(), "_raw": format!("{{\"level\":\"ERROR\",\"at\":{second}}}"),
        "_bkt": "app~7~4E1F", "_cd": format!("7:{second}"), "index": "app", "host": "gw-1",
    })
}

fn fired(second: i64, owner: &str) -> Value {
    json!({
        "name": format!("job_{second}"), "acl": {"app": "search", "owner": owner},
        "content": {"savedsearch_name": "gw", "sid": format!("job_{second}"),
                    "trigger_time": second},
    })
}

impl World {
    fn search(&mut self, form: &BTreeMap<String, String>) -> Value {
        let time = |key: &str| form[key].parse::<f64>().unwrap() as i64;
        let (from, to) = (time("earliest_time"), time("latest_time"));
        let count: usize = form["count"].parse().unwrap();
        self.searches.push((from, to, count));
        let mut found: Vec<i64> = self.lines.clone();
        found.retain(|second| (from..to).contains(second));
        found.sort_by_key(|second| std::cmp::Reverse(*second));
        let rows: Vec<Value> = match form["search"].split_once("floor(_time/") {
            None => found.into_iter().take(count).map(line).collect(),
            Some((_, span)) => {
                let span: i64 = span.split_once(')').unwrap().0.parse().unwrap();
                let mut buckets = BTreeMap::new();
                for second in found {
                    *buckets.entry(second / span * span).or_insert(0) += 1;
                }
                let rows = buckets.into_iter();
                rows.map(|(b, n)| json!({"bucket_start": b.to_string(), "count": n.to_string()}))
                    .collect()
            }
        };
        let messages: Vec<Value> = self
            .warning
            .iter()
            .map(|text| json!({"type": "WARN", "text": text}))
            .collect();
        json!({"results": rows, "messages": messages})
    }

    fn fired_page(&mut self, query: &BTreeMap<String, String>) -> Value {
        self.pages += 1;
        let number = |key: &str| query[key].parse::<usize>().unwrap();
        self.fired.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        let page = self.fired.iter().skip(number("offset"));
        let page = page.take(number("count")).map(|(at, by)| fired(*at, by));
        json!({ "entry": page.collect::<Vec<_>>() })
    }
}

async fn serve(
    State(world): State<Shared>,
    method: Method,
    uri: Uri,
    body: String,
) -> (StatusCode, String) {
    let (delay, fail) = {
        let mut world = world.lock().unwrap();
        world.working += 1;
        world.peak = world.peak.max(world.working);
        (world.delay, world.fail)
    };
    tokio::time::sleep(delay).await;
    let mut world = world.lock().unwrap();
    world.working -= 1;
    if uri.path().ends_with("/current-context") {
        let user = json!({"entry": [{"content": {"username": "svc-zzz"}}]});
        return (StatusCode::OK, user.to_string());
    }
    if let Some(status) = fail {
        let said = json!({"messages": [{"type": "FATAL", "text": "Error in 'rex' command"}]});
        return (StatusCode::from_u16(status).unwrap(), said.to_string());
    }
    let answer = if method == Method::POST {
        world.search(&form(&body))
    } else {
        world.fired_page(&form(uri.query().unwrap_or_default()))
    };
    (StatusCode::OK, answer.to_string())
}

async fn fake(world: &Shared) -> String {
    let app = Router::new().fallback(serve).with_state(world.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

struct Desk {
    world: Shared,
    session: Session,
    memory: Memory,
}

impl Desk {
    async fn new(world: World) -> Self {
        Self::with_budget(world, 60_000).await
    }

    async fn with_budget(world: World, budget_per_min: u32) -> Self {
        let world = Arc::new(Mutex::new(world));
        let base_url = Url::parse(&fake(&world).await).unwrap();
        let token = Secret::new(SPLUNK_TOKEN);
        let session = Session {
            splunk: Splunk::new(&base_url, token.clone(), budget_per_min).unwrap(),
            me: User {
                username: "svc-zzz".into(),
                realname: None,
            },
            config: Config {
                base_url,
                token,
                queries: vec![
                    query("gw-errors", GW_ERRORS, 50),
                    counted_query("quiet", GW_ERRORS, Some(1), None),
                    counted_query("noisy", GW_ERRORS, None, Some(2)),
                ],
                owners: vec![CUSTODY.to_owned(), SPOT.to_owned()],
                interval_minutes: 2,
                budget_per_min,
            },
            fired_alerts: FiredCache::default(),
        };
        Self {
            world,
            session,
            memory: Memory::default(),
        }
    }

    async fn history(&self, scope: &str, window: Window) -> Past {
        self.history_within(scope, window, Limits::default()).await
    }

    async fn history_within(&self, scope: &str, window: Window, limits: Limits) -> Past {
        let result = history(&self.session, &self.memory, scope, window, at(NOW), limits).await;
        result.into_past()
    }

    async fn live(&self, scope: &str, window: Window) -> Vec<Event> {
        let result = scan(&self.session, scope, window, at(NOW)).await;
        match result.into_scanned() {
            Scanned::Complete(events) => events,
            other => panic!("the live scan of {scope} is not complete: {other:?}"),
        }
    }

    /// The searches since the last look.
    fn searches(&self) -> Vec<(i64, i64, usize)> {
        std::mem::take(&mut self.world.lock().unwrap().searches)
    }
}

fn whole(past: Past) -> Vec<Event> {
    assert_eq!(past.since, None);
    match past.scanned {
        Scanned::Complete(events) => events,
        other => panic!("not complete: {other:?}"),
    }
}

fn part(past: Past) -> (Vec<Event>, ErrorCode, String) {
    match past.scanned {
        Scanned::Partial(events, error) => (events, error.code, error.message),
        other => panic!("not partial: {other:?}"),
    }
}

fn failed(past: Past) -> ErrorDetail {
    match past.scanned {
        Scanned::Failed(error) => error,
        other => panic!("not failed: {other:?}"),
    }
}

fn by_id(events: &[Event]) -> BTreeMap<String, Value> {
    let events = events.iter();
    events
        .map(|e| (e.id.as_str().to_owned(), json_of(e)))
        .collect()
}

/// A line every `every` seconds of the last `days` days.
fn lines(days: i64, every: i64) -> World {
    let count = days * DAY / every;
    World {
        lines: (1..=count).map(|n| NOW - n * every).collect(),
        ..World::default()
    }
}

#[tokio::test]
async fn a_busy_day_is_searched_hour_by_hour_one_at_a_time() {
    let mut world = lines(3, 200);
    world.delay = Duration::from_millis(2);
    let desk = Desk::new(world).await;
    let window = between(NOW - 2 * DAY, NOW - DAY);
    let events = whole(desk.history(GW, window).await);
    // Over eight times what one live scan takes.
    assert_eq!(events.len(), 432);
    assert_eq!(desk.world.lock().unwrap().peak, 1);
    let searches = desk.searches();
    assert_eq!(searches.len(), 24);
    let mut end = NOW - DAY;
    for (from, to, _) in searches {
        assert_eq!((from, to), (end - HOUR, end));
        end = from;
    }
    // The window before it goes on with the line before, and has none of these.
    let before = whole(
        desk.history(GW, between(NOW - 3 * DAY, NOW - 2 * DAY))
            .await,
    );
    assert_eq!(before.len(), 432);
    let all: Vec<Event> = events.into_iter().chain(before).collect();
    assert_eq!(by_id(&all).len(), 864);
}

#[tokio::test]
async fn an_import_and_a_live_scan_find_the_same_events() {
    let mut world = lines(1, 400);
    world.fired = vec![
        (NOW - 600, CUSTODY),
        (NOW - 700, SPOT),
        (NOW - 9000, CUSTODY),
    ];
    let desk = Desk::new(world).await;
    let window = between(NOW - 3 * HOUR, NOW);
    for (scope, count) in [(GW, 27), (OWNER, 2)] {
        let live = desk.live(scope, window).await;
        let past = whole(desk.history(scope, window).await);
        assert_eq!(past.len(), count, "{scope}");
        assert_eq!(by_id(&past), by_id(&live), "{scope}");
        assert_eq!(ids(&past), ids(&live), "{scope}: newest first");
    }
}

#[tokio::test]
async fn old_buckets_break_the_limits_as_they_did_then() {
    // Nothing for 20 minutes and again for 90, across two hours, and a burst.
    let mut world = lines(2, 150);
    let quiet = [
        (NOW - 20 * HOUR, 20 * 60),
        (NOW - 10 * HOUR - 1800, 90 * 60),
    ];
    let keep = |at: &i64| {
        !quiet
            .iter()
            .any(|(from, long)| (*from..from + long).contains(at))
    };
    world.lines.retain(keep);
    world.lines.extend((0..5).map(|n| NOW - 5 * HOUR + n));
    let desk = Desk::new(world).await;
    for (scope, count) in [("query:quiet", 2), ("query:noisy", 1)] {
        let past = whole(desk.history(scope, between(NOW - DAY, NOW)).await);
        assert_eq!(past.len(), count, "{scope}: {:?}", ids(&past));
        // What the live scans of that day would have said, one every ten minutes.
        let mut live = Vec::new();
        for n in (1..=144).rev() {
            let to = NOW - (n - 1) * 600;
            live.extend(desk.live(scope, between(to - 600, to)).await);
        }
        assert_eq!(by_id(&past), by_id(&live), "{scope}");
    }
}

#[tokio::test]
async fn more_lines_than_a_window_holds_make_it_partial() {
    let desk = Desk::new(lines(1, 60)).await;
    let limits = Limits {
        lines: 150,
        ..Limits::default()
    };
    let day = between(NOW - DAY, NOW);
    let (events, code, why) = part(desk.history_within(GW, day, limits).await);
    assert_eq!(events.len(), 150);
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(why, "more than 150 lines in the window");
    // The newest ones, and nothing was searched after that was clear.
    let oldest = events.iter().map(|e| e.occurred_at).min().unwrap();
    assert_eq!(oldest, at(NOW - 150 * 60));
    assert_eq!(desk.searches().len(), 3);

    // As many as it holds are all there are.
    let short = between(NOW - 150 * 60, NOW);
    let events = whole(desk.history_within(GW, short, limits).await);
    assert_eq!(events.len(), 150);
}

#[tokio::test]
async fn an_import_brings_only_so_much_of_a_query_until_the_person_asks_again() {
    let desk = Desk::new(lines(2, 60)).await;
    let limits = Limits {
        events: 200,
        ..Limits::default()
    };
    let window = |n: i64| between(NOW - (n + 1) * 2 * HOUR, NOW - n * 2 * HOUR);
    whole(desk.history_within(GW, window(0), limits).await);
    // The same lines again are no more of them.
    whole(desk.history_within(GW, window(0), limits).await);
    whole(desk.history_within(GW, window(1), limits).await);
    desk.searches();
    let error = failed(desk.history_within(GW, window(2), limits).await);
    assert_eq!(
        error.message,
        "240 events are here. Try again for older ones"
    );
    // The daemon gives up on this place, and says why.
    assert_eq!(error.retryable, Some(false));
    assert!(desk.searches().is_empty());
    // Another query has its own count, and so has the person's next try.
    whole(desk.history_within("query:noisy", window(2), limits).await);
    let events = whole(desk.history_within(GW, window(2), limits).await);
    assert_eq!(events.len(), 120);
}

#[tokio::test]
async fn fired_alerts_are_lost_once_splunk_lists_nothing_older() {
    let since = Some((
        at(NOW - DAY),
        "Splunk keeps fired alerts for a day".to_owned(),
    ));
    let world = World {
        // More than the five pages of a live scan.
        fired: (1..=700).map(|n| (NOW - n * 60, CUSTODY)).collect(),
        ..World::default()
    };
    let desk = Desk::new(world).await;
    let recent = between(NOW - DAY + HOUR, NOW - 6 * HOUR);
    assert_eq!(whole(desk.history(OWNER, recent).await).len(), 340);

    let across = between(NOW - DAY - HOUR, NOW);
    let past = desk.history(OWNER, across).await;
    assert_eq!(past.since, since);
    assert!(matches!(&past.scanned, Scanned::Complete(events) if events.len() == 700));
    let before = between(NOW - 8 * DAY, NOW - 7 * DAY);
    let past = desk.history(OWNER, before).await;
    assert_eq!(past.since, since);
    assert_eq!(past.scanned, Scanned::Complete(Vec::new()));

    // One that Splunk keeps for longer says nothing about the others of that time.
    desk.world.lock().unwrap().fired = vec![(NOW - 3 * DAY, CUSTODY), (NOW - 5 * DAY, SPOT)];
    let desk = Desk {
        memory: Memory::default(),
        ..desk
    };
    let past = desk.history(OWNER, between(NOW - 4 * DAY, NOW - 2 * DAY));
    let (events, _, why) = part(past.await);
    assert_eq!(events.len(), 1);
    assert_eq!(why, "Splunk keeps most fired alerts for only a day");
    let past = desk.history(OWNER, between(NOW - 6 * DAY, NOW - 4 * DAY));
    assert_eq!(past.await.since, since);
}

#[tokio::test]
async fn a_long_list_of_alerts_keeps_no_live_scan_waiting() {
    let world = World {
        fired: (1..=3000).map(|n| (NOW - n * 20, CUSTODY)).collect(),
        delay: Duration::from_millis(20),
        ..World::default()
    };
    let desk = Desk::new(world).await;
    let import = desk.history(OWNER, between(NOW - DAY + HOUR, NOW - 12 * HOUR));
    let live = async {
        while desk.world.lock().unwrap().pages < 2 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        desk.live(OWNER, between(NOW - 120, NOW)).await
    };
    tokio::select! {
        past = import => panic!("the import was done first: {past:?}"),
        events = live => assert_eq!(events.len(), 6),
    }
}

#[tokio::test]
async fn an_import_leaves_a_live_scan_its_part_of_the_budget() {
    // One call in two seconds, in bursts of five. The import has 24 to make.
    let desk = Desk::with_budget(lines(1, 600), 30).await;
    let import = desk.history(GW, between(NOW - DAY, NOW));
    let live = async {
        // Until the import has used what it may at once.
        while desk.world.lock().unwrap().searches.len() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let live = desk.live(GW, between(NOW - 1200, NOW));
        tokio::time::timeout(Duration::from_millis(1500), live).await
    };
    tokio::select! {
        past = import => panic!("the import was done first: {past:?}"),
        live = live => assert_eq!(live.expect("the live scan had to wait").len(), 2),
    }
}

#[tokio::test]
async fn a_warning_or_too_little_time_makes_it_partial() {
    let mut world = lines(1, 600);
    world.warning = Some("Search auto-finalized after time limit");
    let desk = Desk::new(world).await;
    let window = between(NOW - 4 * HOUR, NOW);
    let (events, _, why) = part(desk.history(GW, window).await);
    assert_eq!(events.len(), 24);
    // Once, although each search had it.
    assert_eq!(why, "Splunk says: Search auto-finalized after time limit");

    desk.world.lock().unwrap().warning = None;
    let limits = Limits {
        time: Duration::ZERO,
        ..Limits::default()
    };
    let (events, _, why) = part(desk.history_within(GW, window, limits).await);
    assert_eq!(events.len(), 6);
    assert_eq!(why, "its searches take too long for one window");
}

#[tokio::test]
async fn the_error_says_whether_to_wait_or_to_give_up() {
    let window = between(NOW - 4 * HOUR, NOW);
    for (status, code, retryable) in [
        (401, ErrorCode::Unauthorized, None),
        (429, ErrorCode::RateLimited, None),
        (503, ErrorCode::Unavailable, None),
        (500, ErrorCode::UpstreamError, None),
        (400, ErrorCode::UpstreamError, Some(false)),
    ] {
        let mut world = lines(1, 600);
        world.fail = Some(status);
        let desk = Desk::new(world).await;
        for scope in [GW, "query:quiet"] {
            let error = failed(desk.history(scope, window).await);
            assert_eq!(error.code, code, "{status}");
            assert_eq!(error.retryable, retryable, "{status}");
        }
    }
    let desk = Desk::new(World::default()).await;
    let nobody = Url::parse("http://127.0.0.1:1").unwrap();
    let session = Session {
        splunk: Splunk::new(&nobody, Secret::new(SPLUNK_TOKEN), 600).unwrap(),
        ..desk.session
    };
    let memory = Memory::default();
    for scope in [GW, OWNER] {
        let past = history(&session, &memory, scope, window, at(NOW), Limits::default()).await;
        let error = failed(past.into_past());
        assert_eq!(error.code, ErrorCode::Unavailable, "{scope}");
    }
}

#[tokio::test]
async fn an_unknown_scope_reads_nothing() {
    let desk = Desk::new(lines(1, 600)).await;
    let past = desk.history("query:gone", between(NOW - DAY, NOW)).await;
    let (events, _, why) = part(past);
    assert!(events.is_empty());
    assert_eq!(why, "query:gone is not a scope of this bridge");
    assert!(desk.searches().is_empty());
}

/// The whole way: the SDK's requests, beside the live scans.
#[tokio::test]
async fn the_sdk_brings_a_past_window_with_its_note() {
    let mut world = lines(2, 600);
    world.fired = vec![(NOW - HOUR, CUSTODY)];
    let world = Arc::new(Mutex::new(world));
    let url = fake(&world).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = Sdk::new(SplunkBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(FakeClock::manual_at(at(NOW)))
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running.base_url().endpoint("");
    let base = base.trim_end_matches('/');
    let values = json!({
        "base_url": url, "queries": [{"name": "gw-errors", "query": GW_ERRORS}],
        "alert_owners": [CUSTODY], "request_budget_per_min": 1200
    });
    let status = put_settings(base, values, json!({"token": SPLUNK_TOKEN})).await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 2)
        .await;
    let hello = daemon.of("/v1/hello").pop().unwrap().body;
    assert_eq!(hello["limits"]["history_seconds"], DAY);

    for (n, scope, events, note) in [
        (1, GW, 144, Value::Null),
        (2, OWNER, 1, json!("Splunk keeps fired alerts for a day")),
    ] {
        let id = format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R7{n}");
        let window = between(NOW - DAY - 1800, NOW - 1800);
        let call = json!({
            "request_id": id, "kind": "history", "deadline": "2026-12-15T10:11:00Z",
            "params": {"scope": scope, "window": window},
        });
        let ask = reqwest::Client::new()
            .post(format!("{base}/v1/requests"))
            .bearer_auth(TOKEN)
            .body(call.to_string());
        assert_eq!(ask.send().await.unwrap().status().as_u16(), 202);
        daemon
            .wait_for(WITHIN, |_| {
                let outcomes = daemon.outcomes();
                outcomes.iter().any(|o| o["request_id"] == id.as_str())
            })
            .await;
        let reports = reports(&daemon.seen()).into_iter();
        let mut reports = reports.filter(|(_, r)| r["request_id"] == id.as_str());
        let (_, report) = reports.next().unwrap();
        assert_eq!(report["status"], "complete", "{report}");
        assert_eq!(report["events"], events, "{scope}");
        assert_eq!(report.get("note").cloned().unwrap_or_default(), note);
    }
}
