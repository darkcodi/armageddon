//! Windows of an import, against a fake Jira with months of issues, which searches, sorts and
//! pages as Jira does.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Past, Scanned};
use armageddon_proto::{ErrorCode, Event, Secret, Timestamp, Window};
use axum::Router;
use axum::http::{StatusCode, Uri};
use common::*;
use jira_bridge::bridge::Session;
use jira_bridge::client::Jira;
use jira_bridge::scan::{history, scan};
use jira_bridge::settings::Config;
use serde_json::{Value, json};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const MINUTE: Duration = Duration::from_secs(60);
const SCOPES: [&str; 3] = ["assigned", "watching", "project:PAY"];

/// So many seconds before now.
fn ago(seconds: u64) -> Timestamp {
    let at = now().as_jiff().checked_sub(Duration::from_secs(seconds));
    Timestamp::from(at.unwrap())
}

/// The same, as Jira writes it.
fn jira_time(seconds: u64) -> String {
    let at = ago(seconds).to_string();
    format!("{}.000+0000", at.trim_end_matches('Z'))
}

fn between(from: u64, to: u64) -> Window {
    Window::new(ago(from), ago(to)).unwrap()
}

/// An issue of the person's. All times are in seconds before now.
#[derive(Clone, Default)]
struct Ticket {
    n: u64,
    created: u64,
    updated: u64,
    /// Ids and times, oldest first.
    edits: Vec<(u64, u64)>,
    comments: Vec<(u64, u64)>,
}

impl Ticket {
    fn json(&self) -> Value {
        json!({
            "id": self.n.to_string(), "key": format!("PAY-{}", self.n),
            "fields": {
                "summary": format!("Issue {}", self.n), "status": {"name": "To Do"},
                "assignee": zed(), "reporter": dana(), "creator": dana(),
                "project": {"key": "PAY"}, "labels": [],
                "created": jira_time(self.created), "updated": jira_time(self.updated),
            }
        })
    }
}

/// What the fake says about the project itself.
#[derive(Clone, Copy, Default, PartialEq)]
enum Project {
    #[default]
    Open,
    Archived,
    Hidden,
}

#[derive(Default)]
struct Board {
    tickets: Vec<Ticket>,
    project: Project,
    calls: Vec<String>,
    /// Answers every call whose path holds the text with this status.
    fail: Option<(&'static str, u16)>,
    /// How long it thinks about an issue's comments.
    slow: Duration,
    /// Its search has every issue on every page, and never ends.
    endless: bool,
}

type Shared = Arc<Mutex<Board>>;

/// The minutes in `field op -123m`.
fn minutes(jql: &str, condition: &str) -> Option<u64> {
    let (_, rest) = jql.split_once(condition)?;
    rest.split_once('m')?.0.parse().ok()
}

impl Board {
    fn search(&self, query: &str) -> Value {
        let jql = param(query, "jql").unwrap();
        let since = minutes(&jql, "updated >= -").unwrap() * 60;
        let before = minutes(&jql, "created < -").map_or(0, |m| m * 60);
        let mut found: Vec<&Ticket> = self.tickets.iter().collect();
        found.retain(|t| t.updated <= since && (before == 0 || t.created > before));
        found.sort_by_key(|t| std::cmp::Reverse(t.created));
        if jql.ends_with("ORDER BY created DESC, key DESC") {
            found.reverse();
        } else {
            assert!(jql.ends_with("ORDER BY created ASC, key ASC"), "{jql}");
        }
        let start: usize = param(query, "nextPageToken").map_or(0, |t| t.parse().unwrap());
        let count: usize = param(query, "maxResults").unwrap().parse().unwrap();
        let end = start + count;
        let more = self.endless || found.len() > end;
        let skip = if self.endless { 0 } else { start };
        let page: Vec<Value> = found
            .into_iter()
            .skip(skip)
            .take(count)
            .map(Ticket::json)
            .collect();
        let mut answer = json!({"issues": page, "isLast": !more});
        if more {
            answer["nextPageToken"] = json!(end.to_string());
        }
        answer
    }

    fn answer(&self, path: &str, query: &str) -> Option<Value> {
        match path {
            "myself" => return Some(zed()),
            "search/jql" => return Some(self.search(query)),
            "project/PAY" if self.project == Project::Hidden => return None,
            "project/PAY" => {
                let archived = self.project == Project::Archived;
                return Some(json!({"key": "PAY", "archived": archived}));
            }
            _ => {}
        }
        let (key, what) = path.strip_prefix("issue/PAY-")?.split_once('/')?;
        let ticket = self.tickets.iter().find(|t| t.n.to_string() == key)?;
        let page = |all: Vec<Value>, name: &str| {
            let number = |name| param(query, name).unwrap().parse::<usize>().unwrap();
            let (start, count) = (number("startAt"), number("maxResults"));
            let total = all.len();
            let items: Vec<Value> = all.into_iter().skip(start).take(count).collect();
            json!({"startAt": start, "maxResults": count, "total": total, name: items})
        };
        Some(match what {
            "changelog" => {
                let edits = ticket.edits.iter().map(|(id, at)| {
                    let item = json!({"field": "priority", "fromString": "Low", "toString": "High"});
                    json!({"id": id.to_string(), "author": dana(), "created": jira_time(*at), "items": [item]})
                });
                page(edits.collect(), "values")
            }
            "comment" => {
                assert_eq!(param(query, "orderBy").unwrap(), "-created");
                let comments = ticket.comments.iter().rev().map(|(id, at)| {
                    let body = doc(vec![json!([text("Any news?")])]);
                    json!({"id": id.to_string(), "author": dana(), "created": jira_time(*at), "body": body})
                });
                page(comments.collect(), "comments")
            }
            _ => return None,
        })
    }
}

async fn serve(board: Shared, uri: Uri) -> (StatusCode, String) {
    let path = uri.path().trim_start_matches("/rest/api/3/").to_owned();
    let slow = {
        let mut board = board.lock().unwrap();
        board
            .calls
            .push(format!("{path}?{}", uri.query().unwrap_or_default()));
        if let Some((part, status)) = board.fail
            && path.contains(part)
        {
            return (StatusCode::from_u16(status).unwrap(), "{}".into());
        }
        board.slow
    };
    if path.ends_with("/comment") {
        tokio::time::sleep(slow).await;
    }
    let answer = board
        .lock()
        .unwrap()
        .answer(&path, uri.query().unwrap_or_default());
    match answer {
        Some(body) => (StatusCode::OK, body.to_string()),
        None => (StatusCode::NOT_FOUND, "{}".into()),
    }
}

async fn connect(board: &Shared, budget: u32) -> Arc<Session> {
    let app = Router::new().fallback({
        let board = board.clone();
        move |uri: Uri| serve(board.clone(), uri)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let url = reqwest::Url::parse(&url).unwrap();
    let token = Secret::new(API_TOKEN);
    let (jira, me) = Jira::connect(&url, &url, EMAIL, token.clone(), budget)
        .await
        .unwrap();
    let config = Config {
        site: reqwest::Url::parse(SITE).unwrap(),
        email: EMAIL.into(),
        token,
        projects: vec!["PAY".into()],
        interval_minutes: 5,
        budget_per_min: budget,
    };
    Arc::new(Session::new(jira, me, config))
}

fn board(tickets: Vec<Ticket>) -> Shared {
    let board = Board {
        tickets,
        ..Default::default()
    };
    Arc::new(Mutex::new(board))
}

/// A quarter of work: an issue every three days, each done after four, and one that has been
/// there all the time and was changed again yesterday.
fn quarter() -> Vec<Ticket> {
    let mut tickets: Vec<Ticket> = (1..=29)
        .map(|n| {
            let created = 90 * DAY - n * 3 * DAY + 5 * HOUR;
            let after = |time: u64| created - time.min(created);
            Ticket {
                n,
                created,
                updated: after(4 * DAY),
                edits: vec![(n * 100, after(DAY)), (n * 100 + 1, after(4 * DAY))],
                comments: vec![(n * 100 + 2, after(2 * DAY)), (n * 100 + 3, after(3 * DAY))],
            }
        })
        .collect();
    let every_week = |first: u64| (1..=17).map(move |n| (first + n, 120 * DAY - n * 7 * DAY));
    tickets.push(Ticket {
        n: 500,
        created: 120 * DAY,
        updated: DAY,
        edits: every_week(50_000).collect(),
        comments: every_week(51_000).collect(),
    });
    tickets
}

fn calls(board: &Shared, part: &str) -> usize {
    let board = board.lock().unwrap();
    board.calls.iter().filter(|c| c.contains(part)).count()
}

async fn past(session: &Arc<Session>, scope: &str, window: Window) -> Scanned {
    let result = history(session, scope, window, now(), MINUTE).await;
    let Past { scanned, since } = result.into_past();
    assert_eq!(since, None);
    scanned
}

/// By id, as an import reads the newest first.
fn by_id(events: Vec<Event>) -> BTreeMap<String, Value> {
    let count = events.len();
    let all: BTreeMap<_, _> = events
        .iter()
        .map(|e| (e.id.as_str().to_owned(), json_of(e)))
        .collect();
    assert_eq!(all.len(), count, "an event came twice");
    all
}

fn partial(scanned: Scanned) -> (Vec<Event>, ErrorCode, String) {
    match scanned {
        Scanned::Partial(events, error) => (events, error.code, error.message),
        other => panic!("not partial: {other:?}"),
    }
}

fn failed(scanned: Scanned) -> (ErrorCode, String) {
    match scanned {
        Scanned::Failed(error) => (error.code, error.message),
        other => panic!("not failed: {other:?}"),
    }
}

/// 90 days come in seven windows. Each has what a live scan of it would find, down to the
/// content, and together they have every event once.
#[tokio::test]
async fn ninety_days_in_windows_are_what_a_live_scan_finds() {
    let step = 14 * DAY;
    for scope in SCOPES {
        let board = board(quarter());
        let session = connect(&board, 1200).await;
        let mut found = BTreeMap::new();
        let mut windows = 0;
        let mut to = 0;
        while to < 90 * DAY {
            let from = (to + step).min(90 * DAY);
            let window = between(from, to);
            let events = by_id(complete(past(&session, scope, window).await));
            let live = connect(&board, 1200).await;
            let live = scan(&live, scope, window, now()).await.into_scanned();
            assert_eq!(events, by_id(complete(live)), "{scope} {window:?}");
            for (id, event) in events {
                assert!(found.insert(id.clone(), event).is_none(), "{id} came twice");
            }
            windows += 1;
            to = from;
        }
        assert_eq!(windows, 7);
        let whole = connect(&board, 1200).await;
        let whole = scan(&whole, scope, between(90 * DAY, 0), now()).await;
        assert_eq!(found, by_id(complete(whole.into_scanned())), "{scope}");
        assert!(found.len() > 150, "{scope}: {}", found.len());
    }
}

/// What was read for one window is there for the next, older one, as long as the issue stays as
/// it is.
#[tokio::test]
async fn an_issue_in_many_windows_is_read_once() {
    let board = board(quarter());
    let session = connect(&board, 1200).await;
    for n in 0..6 {
        let window = between((n + 1) * 14 * DAY, n * 14 * DAY);
        complete(past(&session, "project:PAY", window).await);
    }
    assert_eq!(calls(&board, "PAY-500/changelog"), 1);
    assert_eq!(calls(&board, "PAY-500/comment"), 1);
    // A scan of another place finds it there too.
    complete(past(&session, "assigned", between(28 * DAY, 14 * DAY)).await);
    assert_eq!(calls(&board, "PAY-500/changelog"), 1);

    // It is read again once it has changed.
    board.lock().unwrap().tickets.last_mut().unwrap().updated = HOUR;
    complete(past(&session, "assigned", between(28 * DAY, 14 * DAY)).await);
    assert_eq!(calls(&board, "PAY-500/changelog"), 2);
}

/// A list that was only read back to its window's start isn't taken for the whole one by the
/// window before.
#[tokio::test]
async fn a_long_history_is_read_further_for_an_older_window() {
    // Six a day.
    let many: Vec<(u64, u64)> = (0..300).map(|n| (n, (300 - n) * 4 * HOUR)).collect();
    let edited = Ticket {
        n: 1,
        created: 60 * DAY,
        updated: HOUR,
        edits: many.clone(),
        ..Default::default()
    };
    let discussed = Ticket {
        n: 2,
        edits: vec![],
        comments: many,
        ..edited.clone()
    };
    let board = board(vec![edited, discussed]);
    let session = connect(&board, 1200).await;
    for n in 0..3 {
        let window = between((n + 1) * 14 * DAY, n * 14 * DAY);
        let events = complete(past(&session, "assigned", window).await);
        assert_eq!(events.len(), 14 * 12, "window {n}");
    }
}

/// An old issue that somebody commented on yesterday still has its events of back then. One that
/// was created after the window costs nothing.
#[tokio::test]
async fn what_changed_later_is_read_and_what_came_later_is_not() {
    let old = Ticket {
        n: 1,
        created: 70 * DAY,
        updated: DAY,
        comments: vec![(10, 50 * DAY), (11, DAY)],
        ..Default::default()
    };
    let new = Ticket {
        n: 2,
        created: 42 * DAY,
        updated: DAY,
        comments: vec![(12, DAY)],
        ..Default::default()
    };
    // Jira's search has it, being right only to a few minutes.
    let gone = Ticket {
        n: 3,
        created: 80 * DAY,
        updated: 56 * DAY + 60,
        ..Default::default()
    };
    let board = board(vec![old, new, gone]);
    let session = connect(&board, 1200).await;
    let events = complete(past(&session, "assigned", between(56 * DAY, 42 * DAY)).await);
    assert_eq!(
        ids(&events),
        pairs(&[("ticket.commented", "jira:comment:PAY-1:10")])
    );
    let calls_of = |n: u64| calls(&board, &format!("issue/PAY-{n}/"));
    assert_eq!((calls_of(1), calls_of(2), calls_of(3)), (2, 0, 0));

    let board = board.lock().unwrap();
    let search = board.calls.iter().find(|c| c.contains("search")).unwrap();
    let jql = param(search.split_once('?').unwrap().1, "jql").unwrap();
    // 56 days and three minutes: the margin, and the time that the search may take.
    assert_eq!(
        jql,
        "assignee = currentUser() AND updated >= -80643m AND created < -60478m \
         ORDER BY created DESC, key DESC"
    );
}

/// An event at the instant where two windows meet is in the later one only, whatever its kind.
#[tokio::test]
async fn an_event_where_two_windows_meet_is_in_the_later_one() {
    let edge = 30 * DAY;
    let busy = Ticket {
        n: 1,
        created: 40 * DAY,
        updated: edge,
        edits: vec![(10, edge + 1), (11, edge)],
        comments: vec![(12, edge + 1), (13, edge)],
    };
    let new = Ticket {
        n: 2,
        created: edge,
        updated: edge,
        ..Default::default()
    };
    let session = connect(&board(vec![busy, new]), 1200).await;
    let short = |events: Vec<Event>| -> Vec<String> { by_id(events).into_keys().collect() };
    let earlier = past(&session, "assigned", between(edge + 14 * DAY, edge)).await;
    assert_eq!(
        short(complete(earlier)),
        [
            "jira:assignment:PAY-1:created",
            "jira:changelog:PAY-1:10",
            "jira:comment:PAY-1:12",
            "jira:issue:PAY-1",
        ]
    );
    let later = past(&session, "assigned", between(edge, edge - 14 * DAY)).await;
    assert_eq!(
        short(complete(later)),
        [
            "jira:assignment:PAY-2:created",
            "jira:changelog:PAY-1:11",
            "jira:comment:PAY-1:13",
            "jira:issue:PAY-2",
        ]
    );
}

/// The search goes three times as far as that of a live scan, and says so when there is more.
#[tokio::test]
async fn a_list_that_is_cut_leaves_the_window_open() {
    let ticket = |n| Ticket {
        n,
        created: 40 * DAY,
        updated: DAY,
        comments: vec![(n, 35 * DAY)],
        ..Default::default()
    };
    let board = board((1..=3).map(ticket).collect());
    board.lock().unwrap().endless = true;
    let session = connect(&board, 1200).await;
    let window = between(44 * DAY, 30 * DAY);
    let (events, code, why) = partial(past(&session, "watching", window).await);
    assert_eq!(calls(&board, "search/jql"), 30);
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(why, "more than 90 issues changed since then");
    let found = ids(&events);
    assert!(found.contains(&("ticket.commented".into(), "jira:comment:PAY-2:2".into())));
}

/// When the time is up, what was read counts, and so does what the list alone tells of the
/// rest: the newest are read first.
#[tokio::test]
async fn a_window_with_too_much_in_it_gives_what_could_be_read_in_time() {
    let ticket = |n: u64| Ticket {
        n,
        created: 40 * DAY - n * HOUR,
        updated: DAY,
        comments: vec![(n, 31 * DAY)],
        ..Default::default()
    };
    let board = board((1..=24).map(ticket).collect());
    board.lock().unwrap().slow = Duration::from_millis(800);
    let session = connect(&board, 1200).await;
    let window = between(44 * DAY, 30 * DAY);
    let time = Duration::from_millis(1300);
    let result = history(&session, "assigned", window, now(), time).await;
    let (events, code, why) = partial(result.into_past().scanned);
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(
        why,
        "too many issues changed since then to read them in time"
    );
    let of = |events: &[Event], kind: &str| -> Vec<u64> {
        let events = events.iter().filter(|e| e.kind.as_str() == kind);
        let mut numbers: Vec<u64> = events
            .map(|e| {
                let subject = e.subject.as_str();
                subject.rsplit_once('-').unwrap().1.parse().unwrap()
            })
            .collect();
        numbers.sort_unstable();
        numbers
    };
    assert_eq!(of(&events, "ticket.created"), (1..=24).collect::<Vec<_>>());
    assert_eq!(
        of(&events, "ticket.commented"),
        (17..=24).collect::<Vec<_>>()
    );

    // The next try starts from what is read already.
    let result = history(&session, "assigned", window, now(), time).await;
    let (events, ..) = partial(result.into_past().scanned);
    assert_eq!(
        of(&events, "ticket.commented"),
        (9..=24).collect::<Vec<_>>()
    );
    assert_eq!(calls(&board, "PAY-24/comment"), 1);
}

/// A live scan beside an import finds its share of the budget free, and both keep to it.
#[tokio::test]
async fn an_import_leaves_a_live_scan_its_share_of_the_budget() {
    let old = |n| Ticket {
        n,
        created: 40 * DAY,
        updated: 20 * DAY,
        ..Default::default()
    };
    let mut tickets: Vec<Ticket> = (1..=200).map(old).collect();
    tickets.push(Ticket {
        n: 900,
        created: DAY,
        updated: 60,
        comments: vec![(9000, 60)],
        ..Default::default()
    });
    let board = board(tickets);
    // Twenty at once, then two each second.
    let began = Instant::now();
    let session = connect(&board, 120).await;
    let import = {
        let session = session.clone();
        let window = between(44 * DAY, 30 * DAY);
        let time = Duration::from_secs(4);
        tokio::spawn(async move { history(&session, "project:PAY", window, now(), time).await })
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let read = calls(&board, "");
    assert!((9..=15).contains(&read), "{read}");

    let live = Instant::now();
    let events = scan(&session, "assigned", between(300, 0), now()).await;
    assert_eq!(complete(events.into_scanned()).len(), 1);
    assert!(
        live.elapsed() < Duration::from_secs(1),
        "{:?}",
        live.elapsed()
    );
    assert!(!import.is_finished());

    let (events, _, why) = partial(import.await.unwrap().into_past().scanned);
    assert!(events.len() >= 200);
    assert!(why.starts_with("too many issues"), "{why}");
    let most = 20 + began.elapsed().as_secs() as usize * 2 + 2;
    assert!(calls(&board, "") <= most);
}

/// The coordinator waits out an outage, a rate limit and a refused token, and asks for less
/// after other errors. A live scan reports as it always did.
#[tokio::test]
async fn an_import_says_why_it_got_nothing() {
    let window = between(14 * DAY, 0);
    for (status, code) in [
        (401, ErrorCode::Unauthorized),
        (429, ErrorCode::RateLimited),
        (503, ErrorCode::Unavailable),
        (500, ErrorCode::UpstreamError),
        (400, ErrorCode::UpstreamError),
    ] {
        for scope in SCOPES {
            let board = board(quarter());
            board.lock().unwrap().fail = Some(("search/jql", status));
            let session = connect(&board, 1200).await;
            let (got, _) = failed(past(&session, scope, window).await);
            assert_eq!(got, code, "{scope} {status}");
        }
    }
}

/// Jira's search may refuse a project that the person can't see any more, or find nothing in it.
/// Neither is an empty window.
#[tokio::test]
async fn a_project_out_of_reach_is_said_to_be() {
    let window = between(14 * DAY, 0);
    let hidden = "Jira doesn't show you PAY. You may have lost access to it.";
    let archived = "PAY is archived, and Jira's search leaves it out.";
    for (project, fail, why) in [
        (Project::Hidden, Some(("search/jql", 400)), hidden),
        (Project::Hidden, None, hidden),
        (Project::Archived, None, archived),
    ] {
        let board = board(vec![]);
        {
            let mut board = board.lock().unwrap();
            board.project = project;
            board.fail = fail;
        }
        let session = connect(&board, 1200).await;
        let expected = (ErrorCode::NotFound, why.to_owned());
        assert_eq!(
            failed(past(&session, "project:PAY", window).await),
            expected
        );
        // The other places don't depend on it, and a live scan doesn't look.
        if fail.is_none() {
            assert!(complete(past(&session, "assigned", window).await).is_empty());
            let looked = calls(&board, "project/PAY");
            let live = scan(&session, "project:PAY", window, now()).await;
            assert!(complete(live.into_scanned()).is_empty());
            assert_eq!(calls(&board, "project/PAY"), looked);
        }
    }

    // One that is only quiet, or whose own page the token can't read, had nothing.
    let quiet = board(vec![]);
    let session = connect(&quiet, 1200).await;
    assert!(complete(past(&session, "project:PAY", window).await).is_empty());
    quiet.lock().unwrap().fail = Some(("project/PAY", 401));
    assert!(complete(past(&session, "project:PAY", window).await).is_empty());
}

/// What an import had read when Jira stopped it still counts. One issue that can't be read
/// doesn't stop it.
#[tokio::test]
async fn an_import_keeps_what_it_has() {
    let window = between(14 * DAY, 0);
    for (part, status, code) in [
        ("/changelog", 429, ErrorCode::RateLimited),
        ("/changelog", 401, ErrorCode::Unauthorized),
        ("PAY-500/comment", 500, ErrorCode::UpstreamError),
    ] {
        let board = board(quarter());
        board.lock().unwrap().fail = Some((part, status));
        let session = connect(&board, 1200).await;
        let (events, got, _) = partial(past(&session, "assigned", window).await);
        assert_eq!(got, code, "{part} {status}");
        let ids: Vec<&str> = events.iter().map(|e| e.id.as_str()).collect();
        assert!(ids.contains(&"jira:issue:PAY-28"), "{ids:?}");
        let rest = ids.contains(&"jira:changelog:PAY-27:2700");
        assert_eq!(rest, status == 500, "{ids:?}");
    }
}

const PAST: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R01";

/// Asks the running bridge for a window of a project's past, and gives the report.
async fn import(started: &Started) -> Value {
    let window = json!({"from": "2026-12-15T09:50:00Z", "to": "2026-12-15T09:57:00Z"});
    let params = json!({"scope": "project:PAY", "window": window});
    let call = json!({"request_id": PAST, "kind": "history", "params": params, "deadline": LATER});
    let (status, body) = started.post("/v1/requests", &call).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(started.outcome(PAST).await["status"], "completed");
    let reports = reports(&started.daemon.seen());
    let mut reports = reports.into_iter().filter(|(_, r)| r["request_id"] == PAST);
    reports.next().unwrap().1
}

/// The bridge says that it can import two weeks at once, and does.
#[tokio::test]
async fn the_sdk_answers_a_history_request() {
    let started = start().await;
    let hello = started.daemon.of("/v1/hello").pop().unwrap().body;
    assert_eq!(hello["limits"]["history_seconds"], 14 * DAY);
    let report = import(&started).await;
    assert_eq!(report["status"], "complete", "{report}");
    assert_eq!(report["scope"], "project:PAY");
    let events: Vec<Value> = (started.daemon.of("/v1/events").iter())
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap())
        .filter(|e| e["request_id"] == PAST)
        .collect();
    let mut ids: Vec<&str> = events.iter().map(|e| e["id"].as_str().unwrap()).collect();
    ids.sort_unstable();
    // The comment from the moment the window ends isn't in it.
    assert_eq!(
        ids,
        [
            "jira:assignment:PAY-57:created",
            "jira:changelog:PAY-42:40230",
            "jira:changelog:PAY-42:40240",
            "jira:comment:PAY-42:10260",
            "jira:issue:PAY-57",
        ]
    );
    assert_eq!(report["events"], ids.len());
}

#[tokio::test]
async fn a_rate_limited_import_is_told_to_the_daemon() {
    let started = start().await;
    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/search/jql", 429));
        world.retry_after = Some("120".into());
    }
    let report = import(&started).await;
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error"]["code"], "rate_limited");
    let limited = |seen: &[armageddon_bridge::testing::Seen]| {
        (seen.iter()).any(|s| {
            s.path == "/v1/status"
                && s.body["state"] == "degraded"
                && s.body["until"] == "2026-12-15T10:02:00Z"
        })
    };
    started.daemon.wait_for(WITHIN, limited).await;
}
