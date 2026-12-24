//! Windows of an import, against a fake GitLab with months of merge requests, which filters,
//! sorts and pages its lists as GitLab does.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Past, Scanned};
use armageddon_proto::{ErrorCode, Event, Secret, Timestamp, Window};
use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use common::*;
use gitlab_bridge::bridge::Session;
use gitlab_bridge::client::GitLab;
use gitlab_bridge::scan::{history, scan};
use serde_json::{Value, json};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const MINUTE: Duration = Duration::from_secs(60);
const SCOPES: [&str; 3] = ["mine", "reviews", "project:pay/api"];

fn now() -> Timestamp {
    Timestamp::parse("2026-12-15T10:00:00Z").unwrap()
}

/// So many seconds before now.
fn ago(seconds: u64) -> Timestamp {
    let at = now().as_jiff().checked_sub(Duration::from_secs(seconds));
    Timestamp::from(at.unwrap())
}

fn between(from: u64, to: u64) -> Window {
    Window::new(ago(from), ago(to)).unwrap()
}

/// An MR of the person's, reviewed by them too. All times are in seconds before now.
#[derive(Clone, Default)]
struct Mr {
    iid: u64,
    created: u64,
    updated: u64,
    merged: Option<u64>,
    /// Comments and pushes: ids and times.
    notes: Vec<(u64, u64)>,
    pushes: Vec<(u64, u64)>,
    /// Ids, and when each began and ended.
    pipelines: Vec<(u64, u64, u64)>,
}

impl Mr {
    fn json(&self) -> Value {
        json!({
            "iid": self.iid, "project_id": 3, "title": format!("MR {}", self.iid),
            "state": if self.merged.is_some() { "merged" } else { "opened" },
            "created_at": ago(self.created), "updated_at": ago(self.updated),
            "merged_at": self.merged.map(ago),
            "author": user(42, "zzz", "Zed Ward"), "reviewers": [user(42, "zzz", "Zed Ward")],
            "source_branch": "work", "target_branch": "main",
            "web_url": format!("https://gitlab.example.com/pay/api/-/merge_requests/{}", self.iid),
            "references": {"full": format!("pay/api!{}", self.iid)}
        })
    }
}

#[derive(Default)]
struct Repo {
    mrs: Vec<Mr>,
    calls: Vec<String>,
    /// Answers every call whose path holds the text with this status.
    fail: Option<(&'static str, u16)>,
    /// How long it thinks about an MR's threads.
    slow: Duration,
    /// Its list of MRs has all of them on every page, and never ends.
    endless: bool,
}

type Shared = Arc<Mutex<Repo>>;

impl Repo {
    fn answer(&self, path: &str, query: &HashMap<String, String>) -> Option<Vec<Value>> {
        let time = |name: &str| query.get(name).map(|t| Timestamp::parse(t).unwrap());
        if path.ends_with("/merge_requests") {
            let (after, before) = (time("updated_after"), time("created_before"));
            let opened = query.get("state").is_some_and(|s| s == "opened");
            let mut mrs: Vec<&Mr> = self.mrs.iter().collect();
            mrs.retain(|mr| {
                after.is_none_or(|t| ago(mr.updated) >= t)
                    && before.is_none_or(|t| ago(mr.created) <= t)
                    && (!opened || mr.merged.is_none())
            });
            mrs.sort_by_key(|mr| std::cmp::Reverse(mr.created));
            if query["sort"] == "desc" {
                mrs.reverse();
            }
            return Some(mrs.into_iter().map(Mr::json).collect());
        }
        let rest = path.strip_prefix("/api/v4/projects/3/")?;
        if let Some(id) = rest.strip_prefix("pipelines/") {
            let id: u64 = id.parse().ok()?;
            let mut all = self.mrs.iter().flat_map(|mr| &mr.pipelines);
            let (_, _, ended) = all.find(|(i, ..)| *i == id)?;
            return Some(vec![json!({
                "id": id, "status": "success", "ref": "work", "sha": HEAD_118,
                "finished_at": ago(*ended),
                "web_url": format!("https://gitlab.example.com/pay/api/-/pipelines/{id}")
            })]);
        }
        let (iid, what) = rest.strip_prefix("merge_requests/")?.split_once('/')?;
        let mr = self.mrs.iter().find(|mr| mr.iid.to_string() == iid)?;
        let dana = || user(19, "dana", "Dana Kim");
        Some(match what {
            "discussions" => (mr.notes.iter())
                .map(|(id, at)| {
                    let note = note(*id, dana(), &ago(*at).to_string(), "Looks good");
                    json!({"id": format!("d{id}"), "notes": [note]})
                })
                .collect(),
            "versions" => (mr.pushes.iter().rev())
                .chain([&(1, mr.created)])
                .map(|(id, at)| json!({"id": id, "head_commit_sha": HEAD_118, "created_at": ago(*at)}))
                .collect(),
            "pipelines" => (mr.pipelines.iter().rev())
                .map(|(id, began, ended)| {
                    json!({"id": id, "status": "success", "created_at": ago(*began), "updated_at": ago(*ended)})
                })
                .collect(),
            _ => return None,
        })
    }
}

async fn serve(repo: Shared, uri: Uri) -> (StatusCode, HeaderMap, String) {
    let url = reqwest::Url::parse(&format!("http://gitlab{uri}")).unwrap();
    let path = uri.path().to_owned();
    let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
    let slow = {
        let mut repo = repo.lock().unwrap();
        repo.calls.push(uri.to_string());
        if let Some((part, status)) = repo.fail
            && path.contains(part)
        {
            let status = StatusCode::from_u16(status).unwrap();
            return (status, HeaderMap::new(), "{}".into());
        }
        repo.slow
    };
    if path.ends_with("/discussions") {
        tokio::time::sleep(slow).await;
    }
    let repo = repo.lock().unwrap();
    let Some(all) = repo.answer(&path, &query) else {
        return (StatusCode::NOT_FOUND, HeaderMap::new(), "{}".into());
    };
    if path.contains("/3/pipelines/") {
        return (StatusCode::OK, HeaderMap::new(), all[0].to_string());
    }
    let number = |name: &str, or: usize| query.get(name).map_or(or, |n| n.parse().unwrap());
    let (page, size) = (number("page", 1), number("per_page", 20));
    let endless = repo.endless && path.ends_with("/merge_requests");
    let more = endless || all.len() > page * size;
    let skip = if endless { 0 } else { (page - 1) * size };
    let items: Vec<Value> = all.into_iter().skip(skip).take(size).collect();
    let next = if more {
        (page + 1).to_string()
    } else {
        String::new()
    };
    let mut headers = HeaderMap::new();
    headers.insert("x-next-page", HeaderValue::from_str(&next).unwrap());
    (StatusCode::OK, headers, Value::from(items).to_string())
}

async fn connect(repo: &Shared, budget: u32) -> Session {
    let app = Router::new().fallback({
        let repo = repo.clone();
        move |uri: Uri| serve(repo.clone(), uri)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut session = session(&common::Shared::default()).await;
    let url = reqwest::Url::parse(&url).unwrap();
    session.gitlab = GitLab::new(&url, Secret::new("test-gitlab-token"), budget).unwrap();
    session
}

fn repo(mrs: Vec<Mr>) -> Shared {
    let repo = Repo {
        mrs,
        ..Default::default()
    };
    Arc::new(Mutex::new(repo))
}

/// A quarter of work: an MR every three days, each merged after four, and one that has been
/// open all the time and was changed again yesterday.
fn quarter() -> Vec<Mr> {
    let mut mrs: Vec<Mr> = (1..=29)
        .map(|n| {
            let created = 90 * DAY - n * 3 * DAY + 5 * HOUR;
            let after = |time: u64| created - time.min(created);
            Mr {
                iid: n,
                created,
                updated: after(4 * DAY),
                merged: Some(after(4 * DAY)),
                notes: vec![(n * 100, after(DAY)), (n * 100 + 1, after(3 * DAY))],
                pushes: vec![(n * 100 + 2, after(2 * DAY))],
                pipelines: vec![(n * 100 + 3, after(HOUR), after(HOUR - 600))],
            }
        })
        .collect();
    let every_week = |first: u64| (1..=17).map(move |n| (first + n, 120 * DAY - n * 7 * DAY));
    mrs.push(Mr {
        iid: 500,
        created: 120 * DAY,
        updated: DAY,
        merged: None,
        notes: every_week(50_000).collect(),
        pushes: every_week(51_000).collect(),
        pipelines: every_week(52_000)
            .map(|(id, at)| (id, at, at - 900))
            .collect(),
    });
    mrs
}

fn calls(repo: &Shared, part: &str) -> usize {
    let repo = repo.lock().unwrap();
    repo.calls.iter().filter(|c| c.contains(part)).count()
}

async fn past(session: &Session, scope: &str, window: Window) -> Scanned {
    let result = history(session, scope, window, now(), MINUTE).await;
    let Past { scanned, since } = result.into_past(scope);
    assert_eq!(since, None);
    scanned
}

/// By id, as the source of the events doesn't order them.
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

/// 90 days come in seven windows. Each has what a live scan of it would find, down to the
/// content, and together they have every event once.
#[tokio::test]
async fn ninety_days_in_windows_are_what_a_live_scan_finds() {
    let step = 14 * DAY;
    for scope in SCOPES {
        let repo = repo(quarter());
        let session = connect(&repo, 1200).await;
        let mut found = BTreeMap::new();
        let mut windows = 0;
        let mut to = 0;
        while to < 90 * DAY {
            let from = (to + step).min(90 * DAY);
            let window = between(from, to);
            let events = by_id(complete(past(&session, scope, window).await));
            let live = connect(&repo, 1200).await;
            let live = complete(scan(&live, scope, window).await.into_scanned());
            assert_eq!(events, by_id(live), "{scope} {window:?}");
            for (id, event) in events {
                assert!(found.insert(id.clone(), event).is_none(), "{id} came twice");
            }
            windows += 1;
            to = from;
        }
        assert_eq!(windows, 7);
        let whole = connect(&repo, 1200).await;
        let whole = complete(
            scan(&whole, scope, between(90 * DAY, 0))
                .await
                .into_scanned(),
        );
        assert_eq!(found, by_id(whole), "{scope}");
        assert!(found.len() > 120, "{scope}: {}", found.len());
    }
}

/// What was read for one window is there for the next, as long as the MR stays as it is.
#[tokio::test]
async fn an_mr_in_many_windows_is_read_once() {
    let repo = repo(quarter());
    let session = connect(&repo, 1200).await;
    for n in 0..6 {
        let window = between((n + 1) * 14 * DAY, n * 14 * DAY);
        complete(past(&session, "project:pay/api", window).await);
    }
    assert_eq!(calls(&repo, "/500/discussions"), 1);
    assert_eq!(calls(&repo, "/500/versions"), 1);
    // A scan of another place finds it there too.
    complete(past(&session, "reviews", between(28 * DAY, 14 * DAY)).await);
    assert_eq!(calls(&repo, "/500/discussions"), 1);

    // It is read again once it has changed.
    repo.lock().unwrap().mrs.last_mut().unwrap().updated = HOUR;
    complete(past(&session, "reviews", between(28 * DAY, 14 * DAY)).await);
    assert_eq!(calls(&repo, "/500/discussions"), 2);
}

/// An old MR that somebody commented on yesterday still has its events of back then. One that
/// was opened after the window costs nothing.
#[tokio::test]
async fn what_changed_later_is_read_and_what_came_later_is_not() {
    let old = Mr {
        iid: 1,
        created: 70 * DAY,
        updated: DAY,
        merged: None,
        notes: vec![(10, 50 * DAY), (11, DAY)],
        pushes: vec![],
        // The second began in the window's last hour. The third is from after it.
        pipelines: vec![
            (20, 60 * DAY, 59 * DAY),
            (21, 42 * DAY + HOUR, 42 * DAY - HOUR),
            (22, 41 * DAY, 40 * DAY),
        ],
    };
    let new = Mr {
        iid: 2,
        created: 42 * DAY,
        updated: DAY,
        notes: vec![(12, DAY)],
        pipelines: vec![(23, 41 * DAY, 40 * DAY)],
        ..Default::default()
    };
    let gone = Mr {
        iid: 3,
        created: 80 * DAY,
        updated: 70 * DAY,
        merged: Some(70 * DAY),
        ..Default::default()
    };
    let repo = repo(vec![old, new, gone]);
    let session = connect(&repo, 1200).await;
    let events = complete(past(&session, "mine", between(56 * DAY, 42 * DAY)).await);
    assert_eq!(
        ids(&events),
        [("change.commented".into(), "gitlab:note:pay/api!1:10".into())]
    );
    let calls_of = |iid: u64| calls(&repo, &format!("/merge_requests/{iid}/"));
    assert_eq!((calls_of(1), calls_of(2), calls_of(3)), (3, 0, 0));
    // Only the one that was at work then can have ended in the window.
    assert_eq!(calls(&repo, "/3/pipelines/"), 1);
    assert_eq!(calls(&repo, "/3/pipelines/21"), 1);

    let repo = repo.lock().unwrap();
    let lists: Vec<&String> = (repo.calls.iter())
        .filter(|c| c.starts_with("/api/v4/merge_requests?"))
        .collect();
    assert_eq!(lists.len(), 2);
    let to = ago(42 * DAY).to_string().replace(':', "%3A");
    let from = ago(56 * DAY).to_string().replace(':', "%3A");
    for list in lists {
        assert!(list.contains(&format!("created_before={to}")), "{list}");
        let opened = list.contains("state=opened");
        assert_ne!(opened, list.contains(&format!("updated_after={from}")));
    }
}

/// An event at the instant where two windows meet is in the later one only, whatever its kind.
#[tokio::test]
async fn an_event_where_two_windows_meet_is_in_the_later_one() {
    let edge = 30 * DAY;
    let mr = |iid, created, merged| Mr {
        iid,
        created,
        updated: merged,
        merged: Some(merged),
        ..Default::default()
    };
    let mut busy = mr(1, 40 * DAY, 20 * DAY);
    busy.notes = vec![(10, edge), (11, edge + 1)];
    busy.pushes = vec![(12, edge)];
    busy.pipelines = vec![(13, edge + HOUR, edge), (14, edge + HOUR, edge + 1)];
    let repo = repo(vec![busy, mr(2, edge, edge - DAY), mr(3, 40 * DAY, edge)]);
    let session = connect(&repo, 1200).await;
    let earlier = complete(past(&session, "mine", between(edge + 14 * DAY, edge)).await);
    let later = complete(past(&session, "mine", between(edge, edge - 14 * DAY)).await);
    let short = |events: &[Event]| -> Vec<String> {
        let mut ids: Vec<String> = (events.iter())
            .map(|e| e.id.as_str().split(['!', '#']).nth(1).unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    };
    let ended = format!("14:{}", ago(edge + 1));
    assert_eq!(short(&earlier), ["1", ended.as_str(), "1:11", "3"]);
    let ended = format!("13:{}", ago(edge));
    let expected = [
        ended.as_str(),
        "1:10",
        "1:12",
        "1:merged",
        "2",
        "2:merged",
        "3:merged",
    ];
    assert_eq!(short(&later), expected);
}

/// The pipelines of an old window are far down the list, where a live scan never looks. A list
/// that is cut before it gets there leaves the window open.
#[tokio::test]
async fn pipelines_of_an_old_window_are_found_or_said_to_be_missing() {
    let mr = |hourly: u64| Mr {
        iid: 1,
        created: 60 * DAY,
        updated: HOUR,
        pipelines: (0..hourly)
            .map(|n| (1000 + n, (hourly - n) * HOUR, (hourly - n) * HOUR - 600))
            .collect(),
        ..Default::default()
    };
    // One an hour for 300 hours, and the window is ten hours long.
    let hours = between(200 * HOUR, 190 * HOUR);
    let many = repo(vec![mr(300)]);
    let session = connect(&many, 1200).await;
    let events = complete(past(&session, "mine", hours).await);
    assert_eq!(events.len(), 10);
    assert_eq!(calls(&many, "/1/pipelines"), 3);
    assert_eq!(calls(&many, "/3/pipelines/"), 10);

    let window = between(700 * HOUR, 690 * HOUR);
    let too_many = repo(vec![mr(720)]);
    let session = connect(&too_many, 1200).await;
    let (events, code, why) = partial(past(&session, "mine", window).await);
    assert!(events.is_empty());
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(why, "pay/api!1 has too many new pipelines");
    assert_eq!(calls(&too_many, "/3/pipelines/"), 0);
}

/// A pipeline that was over before its MR was opened is in no window, wherever that one ends.
#[tokio::test]
async fn a_pipeline_from_before_its_mr_is_in_no_window() {
    let mr = Mr {
        iid: 1,
        created: 30 * DAY,
        updated: DAY,
        pipelines: vec![
            (10, 30 * DAY + HOUR, 30 * DAY + 600),
            (11, 30 * DAY + 60, 30 * DAY - 600),
        ],
        ..Default::default()
    };
    let session = connect(&repo(vec![mr]), 1200).await;
    let around = complete(past(&session, "mine", between(32 * DAY, 28 * DAY)).await);
    let of_pipelines = |events: &[Event]| -> Vec<String> {
        let events = events.iter().filter(|e| e.kind.as_str().starts_with("pip"));
        events.map(|e| e.subject.as_str().to_owned()).collect()
    };
    assert_eq!(of_pipelines(&around), ["gitlab:pipeline:pay/api#11"]);
    let before = complete(past(&session, "mine", between(32 * DAY, 30 * DAY)).await);
    assert!(before.is_empty());
}

/// The list goes three times as far as that of a live scan, and says so when there is more.
#[tokio::test]
async fn a_list_that_is_cut_leaves_the_window_open() {
    let mr = |iid| Mr {
        iid,
        created: 40 * DAY,
        updated: DAY,
        notes: vec![(iid, 35 * DAY)],
        ..Default::default()
    };
    let repo = repo((1..=3).map(mr).collect());
    repo.lock().unwrap().endless = true;
    let session = connect(&repo, 1200).await;
    let window = between(44 * DAY, 30 * DAY);
    let (events, code, why) = partial(past(&session, "reviews", window).await);
    assert_eq!(calls(&repo, "/merge_requests?"), 30);
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(why, "more than 90 merge requests changed since then");
    assert!(ids(&events).contains(&("change.commented".into(), "gitlab:note:pay/api!2:2".into())));
}

/// When the time is up, what was read counts, and so does what the list alone tells of the
/// rest: the newest are read first.
#[tokio::test]
async fn a_window_with_too_much_in_it_gives_what_could_be_read_in_time() {
    let mr = |iid: u64| Mr {
        iid,
        created: 40 * DAY - iid * HOUR,
        updated: DAY,
        notes: vec![(iid, 31 * DAY)],
        ..Default::default()
    };
    let repo = repo((1..=24).map(mr).collect());
    repo.lock().unwrap().slow = Duration::from_millis(800);
    let session = connect(&repo, 1200).await;
    let window = between(44 * DAY, 30 * DAY);
    let time = Duration::from_millis(1300);
    let result = history(&session, "mine", window, now(), time).await;
    let (events, code, why) = partial(result.into_past("mine").scanned);
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(
        why,
        "too many merge requests changed since then to read them in time"
    );
    let of = |events: &[Event], kind: &str| -> Vec<u64> {
        let events = events.iter().filter(|e| e.kind.as_str() == kind);
        let mut iids: Vec<u64> = events
            .map(|e| {
                let subject = e.subject.as_str();
                subject.rsplit_once('!').unwrap().1.parse().unwrap()
            })
            .collect();
        iids.sort_unstable();
        iids
    };
    assert_eq!(of(&events, "change.opened"), (1..=24).collect::<Vec<_>>());
    assert_eq!(
        of(&events, "change.commented"),
        (17..=24).collect::<Vec<_>>()
    );

    // The next try starts from what is read already.
    let result = history(&session, "mine", window, now(), time).await;
    let (events, ..) = partial(result.into_past("mine").scanned);
    assert_eq!(
        of(&events, "change.commented"),
        (9..=24).collect::<Vec<_>>()
    );
    assert_eq!(calls(&repo, "/24/discussions"), 1);
}

/// A live scan beside an import finds its share of the budget free, and both keep to it.
#[tokio::test]
async fn an_import_leaves_a_live_scan_its_share_of_the_budget() {
    let old = |iid| Mr {
        iid,
        created: 40 * DAY,
        updated: 20 * DAY,
        ..Default::default()
    };
    let mut mrs: Vec<Mr> = (1..=200).map(old).collect();
    mrs.push(Mr {
        iid: 900,
        created: DAY,
        updated: 60,
        notes: vec![(9000, 60)],
        ..Default::default()
    });
    let repo = repo(mrs);
    // Twenty at once, then two each second.
    let session = connect(&repo, 120).await;
    let began = Instant::now();
    let import = {
        let session = session.clone();
        let window = between(44 * DAY, 30 * DAY);
        let time = Duration::from_secs(4);
        tokio::spawn(async move { history(&session, "project:pay/api", window, now(), time).await })
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let read = calls(&repo, "/api/v4/");
    assert!((9..=14).contains(&read), "{read}");

    let live = Instant::now();
    let events = scan(&session, "reviews", between(300, 0)).await;
    assert_eq!(complete(events.into_scanned()).len(), 1);
    assert!(
        live.elapsed() < Duration::from_secs(1),
        "{:?}",
        live.elapsed()
    );
    assert!(!import.is_finished());

    let (events, _, why) = partial(import.await.unwrap().into_past("project:pay/api").scanned);
    assert_eq!(events.len(), 200);
    assert!(why.starts_with("too many merge requests"), "{why}");
    let most = 20 + began.elapsed().as_secs() as usize * 2 + 2;
    assert!(calls(&repo, "/api/v4/") <= most);
}

fn failed(scanned: Scanned) -> (ErrorCode, String) {
    match scanned {
        Scanned::Failed(error) => (error.code, error.message),
        other => panic!("not failed: {other:?}"),
    }
}

/// The coordinator waits out an outage, a rate limit and a refused token, and doesn't ask again
/// for a project that is out of reach. A live scan reports as it always did.
#[tokio::test]
async fn an_import_says_why_it_got_nothing() {
    let window = between(14 * DAY, 0);
    for (scope, status, code) in [
        ("mine", 401, ErrorCode::Unauthorized),
        ("mine", 429, ErrorCode::RateLimited),
        ("mine", 503, ErrorCode::Unavailable),
        ("mine", 500, ErrorCode::UpstreamError),
        ("mine", 403, ErrorCode::UpstreamError),
        ("project:pay/api", 403, ErrorCode::NotFound),
        ("project:pay/api", 404, ErrorCode::NotFound),
    ] {
        let repo = repo(quarter());
        repo.lock().unwrap().fail = Some(("/merge_requests", status));
        let session = connect(&repo, 1200).await;
        let (got, why) = failed(past(&session, scope, window).await);
        assert_eq!(got, code, "{status}");
        if code == ErrorCode::NotFound {
            let expected = "GitLab doesn't show you pay/api. You may have lost access to it.";
            assert_eq!(why, expected);
        }
    }

    // Nobody answers at all.
    let mut session = connect(&repo(vec![]), 1200).await;
    let nowhere = reqwest::Url::parse("http://127.0.0.1:1").unwrap();
    session.gitlab = GitLab::new(&nowhere, Secret::new("test-gitlab-token"), 1200).unwrap();
    let (code, _) = failed(past(&session, "mine", window).await);
    assert_eq!(code, ErrorCode::Unavailable);
}

/// What an import had read when GitLab stopped it still counts. One MR that can't be read
/// doesn't stop it.
#[tokio::test]
async fn an_import_keeps_what_it_has() {
    let window = between(14 * DAY, 0);
    for (part, status, code) in [
        ("/versions", 429, ErrorCode::RateLimited),
        ("/versions", 401, ErrorCode::Unauthorized),
        ("/500/discussions", 500, ErrorCode::UpstreamError),
    ] {
        let repo = repo(quarter());
        repo.lock().unwrap().fail = Some((part, status));
        let session = connect(&repo, 1200).await;
        let (events, got, _) = partial(past(&session, "mine", window).await);
        assert_eq!(got, code, "{part} {status}");
        let ids: Vec<&str> = events.iter().map(|e| e.id.as_str()).collect();
        assert!(ids.contains(&"gitlab:mr:pay/api!28"), "{ids:?}");
        let rest = ids.contains(&"gitlab:note:pay/api!28:2800");
        assert_eq!(rest, status == 500, "{ids:?}");
    }
}

const PAST: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R01";

/// Asks the running bridge for a window of a project's past, and gives the report.
async fn import(started: &Started) -> Value {
    let window = json!({"from": "2026-12-15T09:50:00Z", "to": "2026-12-15T09:58:00Z"});
    let params = json!({"scope": "project:pay/api", "window": window});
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
    assert_eq!(report["scope"], "project:pay/api");
    let events: Vec<Value> = (started.daemon.of("/v1/events").iter())
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap())
        .filter(|e| e["request_id"] == PAST)
        .collect();
    let ids: Vec<&str> = events.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(report["events"], ids.len());
    assert!(ids.contains(&"gitlab:mr:pay/api!120"), "{ids:?}");
    // It was approved as the window ended.
    assert!(!ids.contains(&"gitlab:note:pay/api!118:905"), "{ids:?}");
}

#[tokio::test]
async fn a_rate_limited_import_is_told_to_the_daemon() {
    let started = start().await;
    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/merge_requests", 429));
        world.retry_after = Some(120);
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
