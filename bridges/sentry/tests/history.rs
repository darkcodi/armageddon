//! Past windows, against a fake Sentry that searches its issues by their dates.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Past, Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{ErrorCode, Event, Secret, Timestamp, Window};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use common::{SENTRY_TOKEN, WITHIN, activity, dana, ids, json_of, put_settings, reports, zed};
use reqwest::Url;
use sentry_bridge::SentryBridge;
use sentry_bridge::bridge::Session;
use sentry_bridge::client::{Organization, Project, Sentry, User};
use sentry_bridge::scan::{Limits, Memory, history, scan};
use sentry_bridge::settings::Config;
use serde_json::{Value, json};

const PROJECT: &str = "project:payments-api";
const NOW: &str = "2026-12-15T10:00:00Z";

/// One issue: its dates, what it is now, and its activity, newest first.
#[derive(Clone)]
struct Issue {
    id: usize,
    first: String,
    last: String,
    status: &'static str,
    substatus: &'static str,
    mine: bool,
    comments: usize,
    activity: Vec<Value>,
}

impl Issue {
    fn new(id: usize, first: &str, last: &str) -> Self {
        Self {
            id,
            first: first.into(),
            last: last.into(),
            status: "unresolved",
            substatus: "ongoing",
            mine: false,
            comments: 0,
            activity: Vec::new(),
        }
    }

    fn now(mut self, status: &'static str, substatus: &'static str) -> Self {
        (self.status, self.substatus) = (status, substatus);
        self
    }

    fn mine(mut self) -> Self {
        self.mine = true;
        self
    }

    /// Something happened to it, later than what is there.
    fn then(mut self, n: usize, kind: &str, by: Value, at: &str, data: Value) -> Self {
        self.comments += usize::from(kind == "note");
        let id = (self.id * 1000 + n).to_string();
        self.activity.insert(0, activity(&id, kind, by, at, data));
        self
    }

    fn json(&self) -> Value {
        let assigned = json!({"type": "user", "id": "42", "name": "Zed Ward"});
        json!({
            "id": self.id.to_string(), "shortId": format!("PAY-{}", self.id),
            "title": format!("Error {}", self.id),
            "permalink": format!("https://acme.sentry.io/issues/{}/", self.id),
            "project": {"id": "101", "slug": "payments-api", "name": "payments-api"},
            "level": "error", "status": self.status, "substatus": self.substatus,
            "count": "3", "userCount": 1, "numComments": self.comments,
            "firstSeen": self.first, "lastSeen": self.last,
            "assignedTo": if self.mine { assigned } else { Value::Null },
        })
    }
}

#[derive(Default)]
struct World {
    issues: Vec<Issue>,
    /// Each call: its path and decoded query.
    calls: Vec<String>,
    /// Answers every call whose path holds the text with this status.
    fail: Option<(&'static str, u16)>,
}

type Shared = Arc<Mutex<World>>;

fn time(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

fn window(from: &str, to: &str) -> Window {
    Window::new(time(from), time(to)).unwrap()
}

/// Whether an issue matches each term of a search.
fn matches(issue: &Issue, query: &str) -> bool {
    query.split_whitespace().all(|term| {
        let dated = |text: &str, at: &str, keep: fn(Timestamp, Timestamp) -> bool| {
            keep(time(at), time(text))
        };
        if let Some(at) = term.strip_prefix("lastSeen:>=") {
            dated(&issue.last, at, |at, seen| seen >= at)
        } else if let Some(at) = term.strip_prefix("firstSeen:<") {
            dated(&issue.first, at, |at, seen| seen < at)
        } else {
            match term {
                "assigned:[me,my_teams]" => issue.mine,
                "is:unresolved" => issue.status == "unresolved",
                "is:resolved" => issue.status == "resolved",
                other => panic!("the fake can't search {other}"),
            }
        }
    })
}

async fn serve(State(world): State<Shared>, uri: Uri) -> (StatusCode, HeaderMap, String) {
    let mut headers = HeaderMap::new();
    let path = uri.path().to_owned();
    let url = Url::parse(&format!("http://fake/?{}", uri.query().unwrap_or_default())).unwrap();
    let query: BTreeMap<String, String> = url.query_pairs().into_owned().collect();
    let mut world = world.lock().unwrap();
    let asked = query.get("query").cloned().unwrap_or_default();
    world.calls.push(format!("{path}?{asked}"));
    if let Some((part, status)) = world.fail
        && path.contains(part)
    {
        return (
            StatusCode::from_u16(status).unwrap(),
            headers,
            "{}".to_owned(),
        );
    }
    let body = match path.as_str() {
        "/api/0/users/me/" => zed(),
        "/api/0/organizations/acme/" => json!({"id": "7", "slug": "acme", "name": "Acme"}),
        "/api/0/projects/acme/payments-api/" => {
            json!({"id": "101", "slug": "payments-api", "name": "Payments API"})
        }
        "/api/0/organizations/acme/issues/" => {
            let days: u64 = query["statsPeriod"].trim_end_matches('d').parse().unwrap();
            let kept = time(NOW).as_jiff();
            let kept = kept.checked_sub(Duration::from_secs(days * 86_400));
            let kept = Timestamp::from(kept.unwrap());
            let mut found: Vec<&Issue> = world
                .issues
                .iter()
                .filter(|issue| time(&issue.last) >= kept && matches(issue, &asked))
                .collect();
            let by = |issue: &&Issue| match query["sort"].as_str() {
                "new" => time(&issue.first),
                _ => time(&issue.last),
            };
            found.sort_by_key(|issue| std::cmp::Reverse(by(issue)));
            let skip: usize = query.get("cursor").map_or(0, |c| c.parse().unwrap());
            let limit: usize = query["limit"].parse().unwrap();
            let next = skip + limit;
            if next < found.len() {
                let link =
                    format!("<http://fake/>; rel=\"next\"; results=\"true\"; cursor=\"{next}\"");
                headers.insert(header::LINK, HeaderValue::from_str(&link).unwrap());
            }
            found
                .iter()
                .skip(skip)
                .take(limit)
                .map(|i| i.json())
                .collect()
        }
        path => {
            let id = path
                .strip_prefix("/api/0/organizations/acme/issues/")
                .and_then(|rest| rest.strip_suffix("/activities/"))
                .and_then(|id| id.parse::<usize>().ok());
            match world.issues.iter().find(|issue| Some(issue.id) == id) {
                // Sentry gives the newest 100, and the first event as the last of them.
                Some(issue) => {
                    let mut all = issue.activity.clone();
                    all.push(activity(
                        "0",
                        "first_seen",
                        Value::Null,
                        &issue.first,
                        json!({}),
                    ));
                    all.truncate(100);
                    json!({ "activity": all })
                }
                None => return (StatusCode::NOT_FOUND, headers, "{}".to_owned()),
            }
        }
    };
    (StatusCode::OK, headers, body.to_string())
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
    async fn new(issues: Vec<Issue>) -> Self {
        Self::with_budget(issues, 1200).await
    }

    async fn with_budget(issues: Vec<Issue>, budget_per_min: u32) -> Self {
        let world = Shared::default();
        world.lock().unwrap().issues = issues;
        let base_url = Url::parse(&fake(&world).await).unwrap();
        let token = Secret::new(SENTRY_TOKEN);
        let session = Session {
            sentry: Sentry::new(&base_url, token.clone(), budget_per_min).unwrap(),
            me: User {
                id: "42".into(),
                name: "Zed Ward".into(),
                username: "zward".into(),
            },
            organization: Organization {
                id: "7".into(),
                slug: "acme".into(),
                name: "Acme".into(),
            },
            projects: vec![Project {
                id: "101".into(),
                slug: "payments-api".into(),
                name: "Payments API".into(),
            }],
            config: Config {
                base_url,
                organization: "acme".into(),
                token,
                projects: vec!["payments-api".into()],
                environments: Vec::new(),
                interval_minutes: 5,
                budget_per_min,
            },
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
        let now = time(NOW);
        let result = history(&self.session, &self.memory, scope, window, now, limits).await;
        result.into_past()
    }

    /// The calls since the last look, and how many of them read an issue's activity.
    fn calls(&self) -> (Vec<String>, usize) {
        let calls = std::mem::take(&mut self.world.lock().unwrap().calls);
        let read = calls.iter().filter(|c| c.contains("/activities/")).count();
        (calls, read)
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

fn named(events: &[Event]) -> Vec<String> {
    let mut named: Vec<String> = ids(events).into_iter().map(|(_, id)| id).collect();
    named.sort();
    named
}

fn by_id(events: &[Event]) -> BTreeMap<String, Value> {
    let events = events.iter();
    events
        .map(|e| (e.id.as_str().to_owned(), json_of(e)))
        .collect()
}

/// What happened in November to issues that look quite different now.
fn november() -> Vec<Issue> {
    vec![
        // New then, and seen again since.
        Issue::new(1, "2026-11-10T08:00:00Z", "2026-12-15T09:00:00Z"),
        // Resolved and back in November, and ongoing now.
        Issue::new(2, "2026-10-01T08:00:00Z", "2026-12-14T09:00:00Z")
            .then(1, "set_resolved", zed(), "2026-11-05T08:00:00Z", json!({}))
            .then(
                2,
                "set_regression",
                Value::Null,
                "2026-11-12T08:00:00Z",
                json!({"version": "api@1.4"}),
            )
            .then(
                3,
                "note",
                dana(),
                "2026-11-12T09:00:00Z",
                json!({"text": "Back after PAY-42"}),
            )
            .then(
                4,
                "note",
                dana(),
                "2026-12-02T09:00:00Z",
                json!({"text": "Still there"}),
            ),
        // Only later.
        Issue::new(3, "2026-12-03T08:00:00Z", "2026-12-04T09:00:00Z"),
        // Over before.
        Issue::new(4, "2026-10-01T08:00:00Z", "2026-10-20T09:00:00Z"),
        // Back in November, and nothing about it now says so.
        Issue::new(5, "2026-10-01T08:00:00Z", "2026-12-14T09:00:00Z").then(
            1,
            "set_regression",
            Value::Null,
            "2026-11-20T08:00:00Z",
            json!({}),
        ),
    ]
}

const NOVEMBER: (&str, &str) = ("2026-11-01T00:00:00Z", "2026-12-01T00:00:00Z");

#[tokio::test]
async fn an_old_window_has_what_happened_then_to_issues_as_they_are_now() {
    let desk = Desk::new(november()).await;
    let past = desk.history(PROJECT, window(NOVEMBER.0, NOVEMBER.1)).await;
    let events = whole(past);
    assert_eq!(
        named(&events),
        [
            "sentry:activity:2:2001",
            "sentry:activity:2:2002",
            "sentry:activity:5:5001",
            "sentry:comment:2:2003",
            "sentry:issue:1",
        ]
    );
    let events = by_id(&events);
    assert_eq!(events["sentry:activity:2:2001"]["kind"], "alert.resolved");
    assert_eq!(events["sentry:activity:2:2002"]["kind"], "alert.fired");
    assert_eq!(events["sentry:comment:2:2003"]["kind"], "ticket.commented");
    assert_eq!(events["sentry:issue:1"]["kind"], "alert.fired");
    // The search has both ends of the window.
    let (calls, _) = desk.calls();
    assert_eq!(
        calls[0],
        "/api/0/organizations/acme/issues/?lastSeen:>=2026-11-01T00:00:00Z firstSeen:<2026-12-01T00:00:00Z"
    );
}

#[tokio::test]
async fn an_import_and_a_live_scan_find_the_same_events() {
    let assigned = json!({"assignee": "42", "assigneeType": "user"});
    let desk = Desk::new(vec![
        Issue::new(1, "2026-12-15T09:55:00Z", "2026-12-15T09:58:00Z").now("unresolved", "new"),
        Issue::new(2, "2026-11-01T08:00:00Z", "2026-12-15T09:57:00Z")
            .now("unresolved", "regressed")
            .mine()
            .then(1, "assigned", dana(), "2026-12-15T09:52:00Z", assigned)
            .then(
                2,
                "set_regression",
                Value::Null,
                "2026-12-15T09:54:00Z",
                json!({}),
            )
            .then(
                3,
                "note",
                dana(),
                "2026-12-15T09:56:00Z",
                json!({"text": "@zward?"}),
            ),
        Issue::new(3, "2026-11-01T08:00:00Z", "2026-12-15T09:51:00Z")
            .now("resolved", "")
            .mine()
            .then(
                1,
                "set_resolved_in_release",
                zed(),
                "2026-12-15T09:58:00Z",
                json!({"version": "2"}),
            ),
        Issue::new(4, "2026-11-01T08:00:00Z", "2026-12-15T09:59:00Z"),
    ])
    .await;
    let window = window("2026-12-15T09:50:00Z", NOW);
    for (scope, count) in [(PROJECT, 5), ("assigned", 4)] {
        let live = scan(&desk.session, scope, window).await.into_scanned();
        let Scanned::Complete(live) = live else {
            panic!("the live scan of {scope} is not complete");
        };
        let past = whole(desk.history(scope, window).await);
        assert_eq!(past.len(), count, "{scope}: {:?}", named(&past));
        assert_eq!(by_id(&past), by_id(&live), "{scope}");
    }
}

#[tokio::test]
async fn what_happened_between_two_windows_is_in_the_later_one() {
    let note = |n, at| (n, at, json!({"text": "hi"}));
    let mut issue = Issue::new(1, "2026-11-15T00:00:00Z", "2026-12-15T09:00:00Z");
    for (n, at, data) in [
        note(1, "2026-11-30T23:59:59.999999Z"),
        note(2, "2026-12-01T00:00:00Z"),
    ] {
        issue = issue.then(n, "note", dana(), at, data);
    }
    let desk = Desk::new(vec![issue]).await;
    let later = desk.history(PROJECT, window(NOVEMBER.1, NOW)).await;
    assert_eq!(named(&whole(later)), ["sentry:comment:1:1002"]);
    let earlier = desk.history(PROJECT, window("2026-11-15T00:00:00Z", NOVEMBER.1));
    assert_eq!(
        named(&whole(earlier.await)),
        ["sentry:comment:1:1001", "sentry:issue:1"]
    );
}

/// `count` issues that came one after the other in November, each with a comment then.
fn many(count: usize) -> Vec<Issue> {
    let at = |n: usize, minute: usize| {
        format!(
            "2026-11-{:02}T{:02}:{minute:02}:00Z",
            1 + n % 28,
            n / 28 % 24
        )
    };
    (1..=count)
        .map(|n| {
            Issue::new(n, &at(n, 0), "2026-12-15T09:00:00Z").then(
                1,
                "note",
                dana(),
                &at(n, 30),
                json!({"text": "hi"}),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_busy_month_takes_many_pages_and_reads_each_issue_once() {
    let mut issues = many(620);
    // Nothing but its first event, and Sentry says so.
    issues.extend((2001..=2150).map(|id| {
        Issue::new(id, "2026-11-20T08:00:00Z", "2026-11-20T09:00:00Z").now("unresolved", "new")
    }));
    let desk = Desk::with_budget(issues, 60_000).await;
    let events = whole(desk.history(PROJECT, window(NOVEMBER.0, NOVEMBER.1)).await);
    assert_eq!(events.len(), 620 * 2 + 150);
    let (calls, read) = desk.calls();
    assert_eq!((calls.len() - read, read), (8, 620));

    // The window before it has the same issues to look at, and asks nothing about them.
    let october = window("2026-10-01T00:00:00Z", NOVEMBER.0);
    desk.world.lock().unwrap().issues[0].first = "2026-10-20T00:00:00Z".into();
    let events = whole(desk.history(PROJECT, october).await);
    assert_eq!(named(&events), ["sentry:issue:1"]);
    assert_eq!(desk.calls().1, 0);
}

#[tokio::test]
async fn what_was_read_before_a_window_ended_is_read_again() {
    let desk = Desk::new(many(1)).await;
    let read = |to: &'static str| {
        let window = window(NOVEMBER.0, to);
        let limits = Limits::default();
        history(
            &desk.session,
            &desk.memory,
            PROJECT,
            window,
            time(to),
            limits,
        )
    };
    assert_eq!(whole(read(NOVEMBER.1).await.into_past()).len(), 2);
    let issue = many(1).remove(0);
    let text = json!({"text": "still?"});
    desk.world.lock().unwrap().issues[0] =
        issue.then(2, "note", dana(), "2026-12-10T00:00:00Z", text);
    assert_eq!(whole(read(NOW).await.into_past()).len(), 3);
}

#[tokio::test]
async fn more_issues_than_the_pages_hold_make_it_partial() {
    let desk = Desk::with_budget(many(250), 60_000).await;
    let limits = Limits {
        pages: 2,
        ..Limits::default()
    };
    let november = window(NOVEMBER.0, NOVEMBER.1);
    let (events, code, why) = part(desk.history_within(PROJECT, november, limits).await);
    assert_eq!(events.len(), 400);
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(
        why,
        "more than 200 issues of payments-api had events since Nov 1"
    );
}

#[tokio::test]
async fn what_there_was_no_time_for_is_read_the_next_time() {
    let desk = Desk::with_budget(many(30), 60_000).await;
    let limits = Limits {
        time: Duration::ZERO,
        ..Limits::default()
    };
    let november = window(NOVEMBER.0, NOVEMBER.1);
    let (events, _, why) = part(desk.history_within(PROJECT, november, limits).await);
    // Their first events are known without it.
    assert_eq!(events.len(), 30);
    assert_eq!(why, "the activity of 30 issues is still to be read");
    let events = whole(desk.history(PROJECT, november).await);
    assert_eq!(events.len(), 60);
}

#[tokio::test]
async fn more_activity_than_sentry_gives_is_missing_only_where_it_is() {
    let mut issue = Issue::new(1, "2026-10-01T00:00:00Z", "2026-12-15T09:00:00Z");
    for n in 0..120 {
        let at = format!("2026-11-{:02}T{:02}:00:00Z", 1 + n / 5, n % 5);
        issue = issue.then(n, "note", dana(), &at, json!({"text": "hi"}));
    }
    let desk = Desk::new(vec![issue]).await;
    // The oldest that Sentry gives is of November 5.
    let (events, _, why) = part(desk.history(PROJECT, window(NOVEMBER.0, NOVEMBER.1)).await);
    assert_eq!(events.len(), 100);
    assert_eq!(
        why,
        "PAY-1 has more activity in the window than Sentry gives"
    );
    let october = desk.history(PROJECT, window("2026-10-02T00:00:00Z", NOVEMBER.0));
    assert!(part(october.await).0.is_empty());
    let later = window("2026-11-10T00:00:00Z", NOVEMBER.1);
    assert_eq!(whole(desk.history(PROJECT, later).await).len(), 75);
}

#[tokio::test]
async fn before_what_sentry_keeps_the_past_is_lost() {
    let desk = Desk::new(vec![
        Issue::new(1, "2026-09-10T00:00:00Z", "2026-12-15T09:00:00Z"),
        Issue::new(2, "2026-09-20T00:00:00Z", "2026-12-15T09:00:00Z"),
    ])
    .await;
    let kept = Some((
        time("2026-09-16T10:00:00Z"),
        "Sentry keeps 90 days".to_owned(),
    ));
    let across = window("2026-09-01T00:00:00Z", "2026-10-01T00:00:00Z");
    let past = desk.history(PROJECT, across).await;
    assert_eq!(past.since, kept);
    let Scanned::Complete(events) = past.scanned else {
        panic!("not complete: {:?}", past.scanned);
    };
    assert_eq!(named(&events), ["sentry:issue:2"]);
    desk.calls();
    for scope in [PROJECT, "assigned"] {
        let before = window("2026-08-01T00:00:00Z", "2026-09-01T00:00:00Z");
        let past = desk.history(scope, before).await;
        assert_eq!(past.since, kept);
        assert_eq!(past.scanned, Scanned::Complete(Vec::new()));
    }
    assert!(desk.calls().0.is_empty());
}

#[tokio::test]
async fn all_issues_that_are_mine_now_are_read_whatever_their_status() {
    let resolved = |issue: Issue, at| issue.then(1, "set_resolved", zed(), at, json!({}));
    let mut issues = vec![
        // Their last events are older than the window, and one is out of a live scan's sight.
        resolved(
            Issue::new(1, "2026-10-01T00:00:00Z", "2026-10-02T00:00:00Z").now("resolved", ""),
            "2026-11-05T00:00:00Z",
        )
        .mine(),
        resolved(
            Issue::new(2, "2026-10-01T00:00:00Z", "2026-10-02T00:00:00Z").now("ignored", ""),
            "2026-11-06T00:00:00Z",
        )
        .mine(),
        resolved(
            Issue::new(3, "2026-10-01T00:00:00Z", "2026-12-02T00:00:00Z"),
            "2026-11-07T00:00:00Z",
        ),
    ];
    // More than the 50 that a live scan reads.
    issues.extend(many(80).into_iter().map(|mut issue| {
        issue.id += 100;
        issue.mine()
    }));
    let desk = Desk::with_budget(issues, 60_000).await;
    let events = whole(
        desk.history("assigned", window(NOVEMBER.0, NOVEMBER.1))
            .await,
    );
    let resolved = named(&events);
    let resolved = resolved
        .iter()
        .filter(|id| id.starts_with("sentry:activity:"));
    assert_eq!(
        resolved.collect::<Vec<_>>(),
        ["sentry:activity:1:1001", "sentry:activity:2:2001"]
    );
    assert_eq!(events.len(), 2 + 160);
}

#[tokio::test]
async fn the_code_says_whether_to_wait_or_to_ask_for_less() {
    let november = window(NOVEMBER.0, NOVEMBER.1);
    for (status, code) in [
        (401, ErrorCode::Unauthorized),
        (429, ErrorCode::RateLimited),
        (503, ErrorCode::Unavailable),
        (400, ErrorCode::UpstreamError),
    ] {
        let desk = Desk::new(many(3)).await;
        desk.world.lock().unwrap().fail = Some(("/issues/", status));
        match desk.history(PROJECT, november).await.scanned {
            Scanned::Failed(error) => assert_eq!(error.code, code, "{status}"),
            other => panic!("{status}: not failed: {other:?}"),
        }
        // Later on, what was found stays.
        desk.world.lock().unwrap().fail = Some(("/activities/", status));
        let (events, found, why) = part(desk.history(PROJECT, november).await);
        assert_eq!(events.len(), 3, "{status}: {why}");
        assert_eq!(found, code, "{status}");
    }
    // Nobody is there.
    let desk = Desk::new(Vec::new()).await;
    let nobody = Url::parse("http://127.0.0.1:1").unwrap();
    let session = Session {
        sentry: Sentry::new(&nobody, Secret::new(SENTRY_TOKEN), 1200).unwrap(),
        ..desk.session
    };
    let memory = Memory::default();
    let limits = Limits::default();
    let past = history(&session, &memory, PROJECT, november, time(NOW), limits).await;
    match past.into_past().scanned {
        Scanned::Failed(error) => assert_eq!(error.code, ErrorCode::Unavailable),
        other => panic!("not failed: {other:?}"),
    }
}

#[tokio::test]
async fn an_unknown_scope_reads_nothing() {
    let desk = Desk::new(many(1)).await;
    let past = desk.history("project:web", window(NOVEMBER.0, NOVEMBER.1));
    let (events, _, why) = part(past.await);
    assert!(events.is_empty());
    assert_eq!(why, "project:web is not a scope of this bridge");
    assert!(desk.calls().0.is_empty());
}

#[tokio::test]
async fn an_import_leaves_a_live_scan_its_part_of_the_budget() {
    let mut issues = many(60);
    for issue in issues.iter_mut().take(3) {
        issue.substatus = "regressed";
    }
    // One call a second, in bursts of ten. The import has about a minute to go.
    let desk = Desk::with_budget(issues, 60).await;
    let import = desk.history(PROJECT, window(NOVEMBER.0, NOVEMBER.1));
    let live = async {
        // Until the import has used what it may at once.
        while desk.world.lock().unwrap().calls.len() < 5 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let recent = window("2026-12-15T08:00:00Z", NOW);
        let live = scan(&desk.session, PROJECT, recent);
        tokio::time::timeout(Duration::from_millis(900), live).await
    };
    tokio::select! {
        past = import => panic!("the import was done first: {past:?}"),
        live = live => {
            let live = live.expect("the live scan had to wait").into_scanned();
            assert!(matches!(live, Scanned::Complete(_)), "{live:?}");
        }
    }
}

/// The whole way: the SDK's request, beside the live scans.
#[tokio::test]
async fn the_sdk_brings_a_past_window_with_its_note() {
    let world = Shared::default();
    world.lock().unwrap().issues = vec![Issue::new(
        2,
        "2026-09-20T00:00:00Z",
        "2026-12-15T09:58:00Z",
    )];
    let url = fake(&world).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = Sdk::new(SentryBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(FakeClock::manual_at(time(NOW)))
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running.base_url().endpoint("");
    let base = base.trim_end_matches('/');
    let values = json!({
        "base_url": url, "organization": "acme", "projects": ["payments-api"],
        "request_budget_per_min": 600
    });
    let status = put_settings(base, values, json!({"token": SENTRY_TOKEN})).await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 2)
        .await;
    let hello = daemon.of("/v1/hello").pop().unwrap().body;
    assert_eq!(hello["limits"]["history_seconds"], 30 * 86_400);

    let id = "req_01JFAX7Z9Y8X7W6V5U4T3S2R77";
    let call = json!({
        "request_id": id, "kind": "history", "deadline": "2026-12-15T10:11:00Z",
        "params": {"scope": PROJECT, "window": window("2026-09-05T00:00:00Z", "2026-10-01T00:00:00Z")},
    });
    let ask = reqwest::Client::new()
        .post(format!("{base}/v1/requests"))
        .bearer_auth(TOKEN)
        .body(call.to_string());
    assert_eq!(ask.send().await.unwrap().status().as_u16(), 202);
    let answered = |seen: &[testing::Seen]| {
        let reports = reports(seen).into_iter().map(|(_, report)| report);
        reports.into_iter().find(|r| r["request_id"] == id)
    };
    let seen = daemon
        .wait_for(WITHIN, |seen| answered(seen).is_some())
        .await;
    let report = answered(&seen).unwrap();
    assert_eq!(report["status"], "complete", "{report}");
    assert_eq!(report["events"], 1);
    assert_eq!(report["note"], "Sentry keeps 90 days");
    assert_eq!(report["window"]["from"], "2026-09-16T10:00:00Z");
    assert_eq!(report["window"]["to"], "2026-10-01T00:00:00Z");
}
