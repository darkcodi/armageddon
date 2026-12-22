//! Scans, against a fake Jira with a few issues, edits and comments.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::{Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines};
use armageddon_proto::ErrorCode;
use common::*;
use jira_bridge::JiraBridge;
use jira_bridge::scan::scan;
use serde_json::{Value, json};

#[tokio::test]
async fn assigned_reports_moves_edits_mentions_comments_and_a_new_subtask() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(
        scan(&session, "assigned", window(), now())
            .await
            .into_scanned(),
    );

    assert_eq!(
        ids(&events),
        pairs(&[
            ("ticket.transitioned", "jira:changelog:PAY-42:40230"),
            ("ticket.updated", "jira:changelog:PAY-42:40240"),
            ("ticket.mentioned", "jira:comment:PAY-42:10260"),
            ("ticket.commented", "jira:comment:PAY-42:10288"),
            ("ticket.created", "jira:issue:PAY-57"),
            ("ticket.assigned", "jira:assignment:PAY-57:created"),
            ("ticket.commented", "jira:comment:PAY-57:10301"),
        ])
    );

    let moved = find(&events, "jira:changelog:PAY-42:40230");
    assert_eq!(moved["scope"], "assigned");
    assert_eq!(moved["subject"], "jira:issue:PAY-42");
    assert_eq!(moved["subject_title"], "PAY-42 Refund rounding");
    assert_eq!(moved["title"], "To Do → In Progress");
    assert_eq!(moved["occurred_at"], "2026-12-15T09:52:00Z");
    assert_eq!(moved["actor"]["id"], ZED);
    assert_eq!(moved["actor"]["is_me"], true);
    assert_eq!(moved["url"], "https://example.atlassian.net/browse/PAY-42");
    assert_eq!(
        moved["location"],
        json!({"label": "PAY", "ref": "jira:project:PAY", "url": "https://example.atlassian.net/browse/PAY"})
    );
    let fields = &moved["fields"];
    assert_eq!(fields["status"], "In Progress");
    assert_eq!(fields["from_status"], "To Do");
    assert_eq!(fields["to_status"], "In Progress");
    assert_eq!(fields["priority"], "High");
    assert_eq!(fields["issue_type"], "Task");
    assert_eq!(fields["assignee"], ZED);
    assert_eq!(fields["assignee_name"], "Zed Ward");
    assert_eq!(fields["reporter"], DANA);
    assert_eq!(fields["reporter_name"], "Dana Kim");
    assert_eq!(fields["project"], "PAY");
    assert_eq!(fields["summary"], "Refund rounding");
    assert_eq!(fields["labels"], json!(["refunds"]));
    assert_eq!(fields["due"], "2026-12-20");

    let edited = find(&events, "jira:changelog:PAY-42:40240");
    assert_eq!(edited["title"], "Changed priority, labels, description");
    assert_eq!(
        edited["fields"]["changed"],
        json!(["priority", "labels", "description"])
    );
    assert_eq!(edited["actor"]["name"], "Dana Kim");

    let asked = find(&events, "jira:comment:PAY-42:10260");
    assert_eq!(asked["mentions_me"], true);
    assert_eq!(
        asked["text"],
        "@Zed Ward can you check the rounding in the MR?"
    );
    assert_eq!(asked["refs"], json!(["gitlab:mr:pay/api!123"]));
    assert_eq!(
        asked["url"],
        "https://example.atlassian.net/browse/PAY-42?focusedCommentId=10260"
    );

    let reply = find(&events, "jira:comment:PAY-42:10288");
    assert_ne!(reply["mentions_me"], true);
    assert_eq!(reply["refs"], json!(["gitlab:mr:pay/api!123"]));
    let context: Vec<&Value> = reply["context"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["id"])
        .collect();
    assert_eq!(
        context,
        [
            "jira:issue:PAY-42",
            "jira:comment:PAY-42:10231",
            "jira:comment:PAY-42:10260"
        ]
    );
    assert_eq!(
        reply["context"][0]["text"],
        "Partial refunds round half up."
    );

    let created = find(&events, "jira:issue:PAY-57");
    assert_eq!(created["title"], "Refund webhook retries");
    assert_eq!(created["text"], "Retry with backoff, as CHK-311 did.");
    assert_eq!(created["actor"]["name"], "Dana Kim");
    assert_eq!(created["fields"]["parent"], "PAY-42");
    assert_eq!(
        created["refs"],
        json!(["jira:issue:PAY-42", "jira:issue:CHK-311"])
    );

    let given = find(&events, "jira:assignment:PAY-57:created");
    assert_eq!(given["occurred_at"], "2026-12-15T09:56:00Z");
    assert_eq!(given["title"], "Assigned to Zed Ward");
    assert_eq!(given["fields"]["assignee"], ZED);

    let bot = find(&events, "jira:comment:PAY-57:10301");
    assert_eq!(bot["actor"]["is_bot"], true);

    let calls = calls(&world);
    let searches: Vec<&String> = calls
        .iter()
        .filter(|c| c.contains("/search/jql?"))
        .collect();
    assert_eq!(searches.len(), 2, "{calls:?}");
    let first = searches[0].split_once('?').unwrap().1;
    assert_eq!(
        param(first, "jql").unwrap(),
        "assignee = currentUser() AND updated >= -12m ORDER BY created ASC, key ASC"
    );
    assert_eq!(
        param(first, "fields").unwrap(),
        "summary,status,priority,issuetype,assignee,reporter,creator,project,parent,labels,\
         duedate,created,updated,description"
    );
    let second = searches[1].split_once('?').unwrap().1;
    assert_eq!(param(second, "nextPageToken").unwrap(), "page-2");

    let changelog: Vec<(u64, u64)> = calls
        .iter()
        .filter(|c| c.contains("/issue/PAY-42/changelog?"))
        .map(|c| {
            let query = c.split_once('?').unwrap().1;
            let n = |name| param(query, name).unwrap().parse().unwrap();
            (n("startAt"), n("maxResults"))
        })
        .collect();
    assert_eq!(changelog, [(0, 100), (52, 100)]);
}

#[tokio::test]
async fn watching_reports_a_move_a_reassignment_and_a_mention_in_the_description() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(
        scan(&session, "watching", window(), now())
            .await
            .into_scanned(),
    );

    assert_eq!(
        ids(&events),
        pairs(&[
            ("ticket.transitioned", "jira:changelog:PAY-42:40230"),
            ("ticket.updated", "jira:changelog:PAY-42:40240"),
            ("ticket.mentioned", "jira:comment:PAY-42:10260"),
            ("ticket.commented", "jira:comment:PAY-42:10288"),
            ("ticket.transitioned", "jira:changelog:CHK-311:40280"),
            ("ticket.assigned", "jira:changelog:CHK-311:40280:assigned"),
            ("ticket.mentioned", "jira:changelog:CHK-311:40281"),
        ])
    );

    let moved = find(&events, "jira:changelog:CHK-311:40280");
    assert_eq!(moved["occurred_at"], "2026-12-15T09:53:00Z");
    assert_eq!(moved["title"], "In Progress → In Review");

    let away = find(&events, "jira:changelog:CHK-311:40280:assigned");
    assert_eq!(away["title"], "Assigned to Priya Nair");
    assert_eq!(away["fields"]["assignee"], PRIYA);
    assert_eq!(away["fields"]["assignee_name"], "Priya Nair");
    assert_eq!(away["fields"]["previous_assignee"], ZED);
    assert_eq!(away["fields"]["previous_assignee_name"], "Zed Ward");

    let mentioned = find(&events, "jira:changelog:CHK-311:40281");
    assert_eq!(mentioned["mentions_me"], true);
    assert_eq!(mentioned["title"], "Mentioned you in the description");
    assert_eq!(mentioned["actor"]["name"], "Dana Kim");
    assert_eq!(mentioned["scope"], "watching");
}

#[tokio::test]
async fn a_project_scope_reports_every_issue_in_it() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(
        scan(&session, "project:PAY", window(), now())
            .await
            .into_scanned(),
    );
    assert_eq!(events.len(), 7);
    assert!(
        events
            .iter()
            .all(|e| e.scope.as_ref().unwrap().as_str() == "project:PAY")
    );
    let calls = calls(&world);
    let first = calls.iter().find(|c| c.contains("/search/jql?")).unwrap();
    let jql = param(first.split_once('?').unwrap().1, "jql").unwrap();
    assert!(
        jql.starts_with("project = \"PAY\" AND updated >= -12m"),
        "{jql}"
    );
}

#[tokio::test]
async fn a_scope_the_bridge_does_not_have_reads_nothing() {
    let world = Shared::default();
    let session = session(&world).await;
    for scope in ["mine", "project:pay", "project:PAY\" OR project = \"X"] {
        match scan(&session, scope, window(), now()).await.into_scanned() {
            Scanned::Partial(events, error) => {
                assert!(events.is_empty(), "{scope}");
                assert_eq!(error.code, ErrorCode::UpstreamError);
            }
            other => panic!("{scope}: not partial: {other:?}"),
        }
    }
    assert!(calls(&world).is_empty());
}

#[tokio::test]
async fn a_second_scan_gives_the_same_events() {
    let world = Shared::default();
    let session = session(&world).await;
    for scope in ["assigned", "watching", "project:PAY"] {
        let first = complete(scan(&session, scope, window(), now()).await.into_scanned());
        let second = complete(scan(&session, scope, window(), now()).await.into_scanned());
        let first: Vec<Value> = first.iter().map(json_of).collect();
        let second: Vec<Value> = second.iter().map(json_of).collect();
        assert_eq!(first, second, "{scope}");
    }
}

#[tokio::test]
async fn a_failing_issue_makes_the_scan_partial_and_keeps_the_rest() {
    let world = Shared::default();
    world.lock().unwrap().fail = Some(("/issue/PAY-42/comment", 500));
    let session = session(&world).await;
    match scan(&session, "assigned", window(), now())
        .await
        .into_scanned()
    {
        Scanned::Partial(events, error) => {
            assert_eq!(
                ids(&events),
                pairs(&[
                    ("ticket.transitioned", "jira:changelog:PAY-42:40230"),
                    ("ticket.updated", "jira:changelog:PAY-42:40240"),
                    ("ticket.created", "jira:issue:PAY-57"),
                    ("ticket.assigned", "jira:assignment:PAY-57:created"),
                    ("ticket.commented", "jira:comment:PAY-57:10301"),
                ])
            );
            assert_eq!(error.code, ErrorCode::UpstreamError);
            assert!(error.message.starts_with("PAY-42: "), "{}", error.message);
            assert!(error.message.contains("HTTP 500"), "{}", error.message);
        }
        other => panic!("not partial: {other:?}"),
    }
}

#[tokio::test]
async fn a_refused_token_or_a_rate_limit_fails_the_scan() {
    for (status, code) in [
        (401, ErrorCode::Unauthorized),
        (429, ErrorCode::RateLimited),
        (502, ErrorCode::UpstreamError),
    ] {
        let world = Shared::default();
        world.lock().unwrap().fail = Some(("/search/jql", status));
        let session = session(&world).await;
        match scan(&session, "assigned", window(), now())
            .await
            .into_scanned()
        {
            Scanned::Failed(error) => assert_eq!(error.code, code, "{status}"),
            other => panic!("{status}: not failed: {other:?}"),
        }
    }
}

/// The SDK runs the scans: each scope's first window is one interval back, and the events go
/// before their report (SPEC §11.2, §17.1).
#[tokio::test]
async fn the_sdk_pushes_each_scope_events_before_its_report() {
    let world = Shared::default();
    let jira = fake_jira(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let gateway = reqwest::Url::parse(&jira).unwrap();
    let running = Sdk::new(
        JiraBridge::with_gateway(gateway),
        testing::env(&daemon.url, dir.path()),
    )
    .clock(clock)
    .log(Lines::default().log())
    .start()
    .await
    .unwrap();
    let base = running.base_url().endpoint("");
    let base = base.trim_end_matches('/');
    let values = json!({"site": jira, "email": EMAIL, "projects": ["PAY"], "interval_minutes": 5});
    let status = put_settings(base, values, json!({"api_token": API_TOKEN})).await;
    assert_eq!(status, 200);

    let seen = daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 3)
        .await;
    let mut scopes = Vec::new();
    for (at, report) in reports(&seen) {
        assert_eq!(report["status"], "complete", "{report}");
        assert_eq!(report["window"]["from"], "2026-12-15T09:55:00Z");
        assert_eq!(report["window"]["to"], "2026-12-15T10:00:00Z");
        let scan_id = report["scan_id"].as_str().unwrap();
        let mut ids = Vec::new();
        for (i, push) in seen
            .iter()
            .enumerate()
            .filter(|(_, s)| s.path == "/v1/events")
        {
            for event in push.body["events"].as_array().unwrap() {
                if event["scan_id"] == scan_id {
                    assert!(i < at, "an event of {scan_id} came after its report");
                    ids.push(event["id"].as_str().unwrap().to_owned());
                }
            }
        }
        assert_eq!(report["events"], ids.len());
        scopes.push((report["scope"].as_str().unwrap().to_owned(), ids));
    }
    scopes.sort();
    let in_pay = vec![
        "jira:changelog:PAY-42:40240".to_owned(),
        "jira:comment:PAY-42:10288".to_owned(),
        "jira:issue:PAY-57".to_owned(),
        "jira:assignment:PAY-57:created".to_owned(),
        "jira:comment:PAY-57:10301".to_owned(),
    ];
    assert_eq!(
        scopes,
        [
            ("assigned".to_owned(), in_pay.clone()),
            ("project:PAY".to_owned(), in_pay),
            (
                "watching".to_owned(),
                vec![
                    "jira:changelog:PAY-42:40240".to_owned(),
                    "jira:comment:PAY-42:10288".to_owned(),
                    "jira:changelog:CHK-311:40281".to_owned(),
                ]
            ),
        ]
    );
}

#[tokio::test]
async fn rate_limit_surfaces_retry_after_until_and_clears_on_recovery() {
    let world = Shared::default();
    {
        let mut w = world.lock().unwrap();
        w.fail = Some(("/search/jql", 429));
        w.retry_after = Some("120".to_owned());
    }
    let jira = fake_jira(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let gateway = reqwest::Url::parse(&jira).unwrap();
    let running = Sdk::new(
        JiraBridge::with_gateway(gateway),
        testing::env(&daemon.url, dir.path()),
    )
    .clock(clock.clone())
    .log(Lines::default().log())
    .start()
    .await
    .unwrap();
    let base = running.base_url().endpoint("");
    let base = base.trim_end_matches('/');
    let values = json!({"site": jira, "email": EMAIL, "projects": ["PAY"], "interval_minutes": 5});
    let status = put_settings(base, values, json!({"api_token": API_TOKEN})).await;
    assert_eq!(status, 200);

    let seen = daemon
        .wait_for(WITHIN, |seen| {
            reports(seen).len() >= 3
                && seen
                    .iter()
                    .any(|s| s.path == "/v1/status" && s.body["state"] == "degraded")
        })
        .await;
    let degraded = seen
        .iter()
        .rfind(|s| s.path == "/v1/status" && s.body["state"] == "degraded")
        .unwrap();
    assert_eq!(degraded.body["until"], "2026-12-15T10:02:00Z");

    {
        let mut w = world.lock().unwrap();
        w.fail = None;
        w.retry_after = None;
    }
    clock.advance(std::time::Duration::from_secs(300));
    let seen = daemon
        .wait_for(WITHIN, |seen| {
            seen.iter()
                .any(|s| s.path == "/v1/status" && s.body["state"] == "ok")
        })
        .await;
    let recovered = seen
        .iter()
        .rfind(|s| s.path == "/v1/status" && s.body["state"] == "ok")
        .unwrap();
    assert!(recovered.body.get("until").is_none(), "{}", recovered.body);
}

async fn custom_session(app: axum::Router) -> std::sync::Arc<jira_bridge::bridge::Session> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = reqwest::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let token = armageddon_proto::Secret::new(API_TOKEN);
    let (jira, me) = jira_bridge::client::Jira::connect(&url, &url, EMAIL, token.clone(), 1200)
        .await
        .unwrap();
    std::sync::Arc::new(jira_bridge::bridge::Session::new(
        jira,
        me,
        jira_bridge::settings::Config {
            site: reqwest::Url::parse(SITE).unwrap(),
            email: EMAIL.into(),
            token,
            projects: vec!["PAY".into()],
            interval_minutes: 5,
            budget_per_min: 1200,
        },
    ))
}

fn synthetic_issue(n: usize, updated: &str) -> Value {
    json!({
        "id": format!("{}", 10_000 + n),
        "key": format!("PAY-{n}"),
        "fields": {
            "summary": format!("Issue {n}"),
            "status": {"name": "In Progress"},
            "assignee": zed(),
            "reporter": dana(),
            "creator": dana(),
            "project": {"key": "PAY"},
            "labels": [],
            "created": "2026-12-10T08:00:00.000+0000",
            "updated": updated,
        }
    })
}

fn synthetic_changelog(n: usize) -> Value {
    json!({
        "startAt": 0,
        "maxResults": 100,
        "total": 1,
        "isLast": true,
        "values": [{
            "id": format!("{}", 50_000 + n),
            "author": dana(),
            "created": "2026-12-15T09:55:00.000+0000",
            "items": [{
                "field": "priority",
                "fieldtype": "jira",
                "fieldId": "priority",
                "from": "3",
                "fromString": "Medium",
                "to": "2",
                "toString": "High"
            }]
        }]
    })
}

fn synthetic_comments(n: usize, at: &str) -> Value {
    json!({
        "startAt": 0,
        "maxResults": 100,
        "total": 1,
        "isLast": true,
        "comments": [{
            "id": format!("{}", 60_000 + n),
            "author": dana(),
            "created": at,
            "updated": at,
            "body": doc(vec![json!([text(&format!("Comment on PAY-{n}"))])])
        }]
    })
}

#[tokio::test]
async fn scan_fetches_issues_and_endpoints_concurrently_in_deterministic_order() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::Router;
    use axum::extract::State;
    use axum::http::{StatusCode, Uri};

    #[derive(Default)]
    struct Metrics {
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    async fn handler(State(metrics): State<Arc<Metrics>>, uri: Uri) -> (StatusCode, String) {
        let path = uri.path();
        if path == "/rest/api/3/myself" {
            return (StatusCode::OK, zed().to_string());
        }
        if path == "/rest/api/3/search/jql" {
            let issues: Vec<Value> = (1..=6)
                .map(|n| synthetic_issue(n, "2026-12-15T09:56:00.000+0000"))
                .collect();
            return (
                StatusCode::OK,
                json!({"issues": issues, "isLast": true}).to_string(),
            );
        }
        let rest = path.strip_prefix("/rest/api/3/issue/PAY-").unwrap();
        let (num, what) = rest.split_once('/').unwrap();
        let n: usize = num.parse().unwrap();

        let current = metrics.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        metrics.max_in_flight.fetch_max(current, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        metrics.in_flight.fetch_sub(1, Ordering::SeqCst);

        let body = match what {
            "changelog" => synthetic_changelog(n),
            "comment" => synthetic_comments(n, "2026-12-15T09:56:00.000+0000"),
            _ => return (StatusCode::NOT_FOUND, "{}".into()),
        };
        (StatusCode::OK, body.to_string())
    }

    let metrics = Arc::new(Metrics::default());
    let app = Router::new().fallback(handler).with_state(metrics.clone());
    let session = custom_session(app).await;

    let events = complete(
        scan(&session, "assigned", window(), now())
            .await
            .into_scanned(),
    );

    let peak = metrics.max_in_flight.load(Ordering::SeqCst);
    assert!(
        peak >= 4,
        "expected concurrent issue & changelog/comment requests, peak in-flight was {peak}"
    );
    assert!(peak <= 16, "expected bounded concurrency, peak was {peak}");

    let expected: Vec<(String, String)> = (1..=6)
        .flat_map(|n| {
            [
                (
                    "ticket.updated".to_owned(),
                    format!("jira:changelog:PAY-{n}:{}", 50_000 + n),
                ),
                (
                    "ticket.commented".to_owned(),
                    format!("jira:comment:PAY-{n}:{}", 60_000 + n),
                ),
            ]
        })
        .collect();
    assert_eq!(ids(&events), expected);
}

#[tokio::test]
async fn scan_cache_hits_invalidates_on_update_and_bypasses_earlier_or_fresh_windows() {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::State;
    use axum::http::{StatusCode, Uri};

    struct MockState {
        updated: String,
        comments: Vec<Value>,
        detail_calls: Vec<String>,
    }

    async fn handler(State(state): State<Arc<Mutex<MockState>>>, uri: Uri) -> (StatusCode, String) {
        let path = uri.path();
        if path == "/rest/api/3/myself" {
            return (StatusCode::OK, zed().to_string());
        }
        let mut s = state.lock().unwrap();
        if path == "/rest/api/3/search/jql" {
            let issue = synthetic_issue(42, &s.updated);
            return (
                StatusCode::OK,
                json!({"issues": [issue], "isLast": true}).to_string(),
            );
        }
        s.detail_calls.push(path.to_owned());
        match path {
            "/rest/api/3/issue/PAY-42/changelog" => (
                StatusCode::OK,
                json!({"startAt": 0, "maxResults": 100, "total": 0, "isLast": true, "values": []})
                    .to_string(),
            ),
            "/rest/api/3/issue/PAY-42/comment" => (
                StatusCode::OK,
                json!({
                    "startAt": 0,
                    "maxResults": 100,
                    "total": s.comments.len(),
                    "isLast": true,
                    "comments": s.comments,
                })
                .to_string(),
            ),
            _ => (StatusCode::NOT_FOUND, "{}".into()),
        }
    }

    let make_comment = |id: &str, created: &str, body_text: &str| {
        json!({
            "id": id,
            "author": dana(),
            "created": created,
            "updated": created,
            "body": doc(vec![json!([text(body_text)])])
        })
    };

    let state = Arc::new(Mutex::new(MockState {
        updated: "2026-12-15T09:57:00.000+0000".to_owned(),
        comments: vec![
            make_comment("20002", "2026-12-15T09:57:00.000+0000", "Recent comment"),
            make_comment("20001", "2026-12-15T09:35:00.000+0000", "Older comment"),
        ],
        detail_calls: Vec::new(),
    }));
    let app = Router::new().fallback(handler).with_state(state.clone());
    let session = custom_session(app).await;

    // 1. Initial scan over [09:50, 10:00] misses cache and fetches changelog + comments.
    let w1 = armageddon_proto::Window::new(at("2026-12-15T09:50:00Z"), now()).unwrap();
    let e1 = complete(scan(&session, "assigned", w1, now()).await.into_scanned());
    assert_eq!(
        ids(&e1),
        pairs(&[("ticket.commented", "jira:comment:PAY-42:20002")])
    );
    assert_eq!(state.lock().unwrap().detail_calls.len(), 2);

    // 2. Overlapping scope scan over [09:55, 10:00] (window.from >= cached_since) hits cache.
    state.lock().unwrap().detail_calls.clear();
    let w2 = armageddon_proto::Window::new(at("2026-12-15T09:55:00Z"), now()).unwrap();
    let e2 = complete(scan(&session, "watching", w2, now()).await.into_scanned());
    assert_eq!(
        ids(&e2),
        pairs(&[("ticket.commented", "jira:comment:PAY-42:20002")])
    );
    assert_eq!(e2[0].scope.as_ref().unwrap().as_str(), "watching");
    assert!(
        state.lock().unwrap().detail_calls.is_empty(),
        "expected cache hit with zero detail fetches"
    );

    // 3. Earlier catch-up window [09:30, 10:00] (window.from < cached_since) bypasses cache.
    let w_early = armageddon_proto::Window::new(at("2026-12-15T09:30:00Z"), now()).unwrap();
    let e3 = complete(
        scan(&session, "assigned", w_early, now())
            .await
            .into_scanned(),
    );
    assert_eq!(
        ids(&e3),
        pairs(&[
            ("ticket.commented", "jira:comment:PAY-42:20001"),
            ("ticket.commented", "jira:comment:PAY-42:20002"),
        ])
    );
    assert_eq!(state.lock().unwrap().detail_calls.len(), 2);

    // 4. Changing issue `updated` invalidates the cache and picks up the new comment.
    {
        let mut s = state.lock().unwrap();
        s.detail_calls.clear();
        s.updated = "2026-12-15T09:58:00.000+0000".to_owned();
        s.comments.insert(
            0,
            make_comment("20003", "2026-12-15T09:58:00.000+0000", "Brand new"),
        );
    }
    let e4 = complete(scan(&session, "assigned", w2, now()).await.into_scanned());
    assert_eq!(
        ids(&e4),
        pairs(&[
            ("ticket.commented", "jira:comment:PAY-42:20002"),
            ("ticket.commented", "jira:comment:PAY-42:20003"),
        ])
    );
    assert_eq!(state.lock().unwrap().detail_calls.len(), 2);

    // 5. Issue updated within 2s of window.to() is never cached (avoids same-second writes).
    {
        let mut s = state.lock().unwrap();
        s.detail_calls.clear();
        s.updated = "2026-12-15T09:59:59.000+0000".to_owned();
    }
    let _ = complete(scan(&session, "assigned", w2, now()).await.into_scanned());
    let _ = complete(scan(&session, "assigned", w2, now()).await.into_scanned());
    assert_eq!(
        state.lock().unwrap().detail_calls.len(),
        4,
        "expected both scans to bypass cache when updated is within 2s of window.to()"
    );
}

#[tokio::test]
async fn scan_fails_fast_on_fatal_error_while_keeping_collected_events() {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::Router;
    use axum::extract::State;
    use axum::http::{StatusCode, Uri};

    async fn handler(
        State(touched): State<Arc<Mutex<HashSet<usize>>>>,
        uri: Uri,
    ) -> (StatusCode, String) {
        let path = uri.path();
        if path == "/rest/api/3/myself" {
            return (StatusCode::OK, zed().to_string());
        }
        if path == "/rest/api/3/search/jql" {
            let issues: Vec<Value> = (1..=20)
                .map(|n| synthetic_issue(n, "2026-12-15T09:55:00.000+0000"))
                .collect();
            return (
                StatusCode::OK,
                json!({"issues": issues, "isLast": true}).to_string(),
            );
        }
        let rest = path.strip_prefix("/rest/api/3/issue/PAY-").unwrap();
        let (num, what) = rest.split_once('/').unwrap();
        let n: usize = num.parse().unwrap();
        touched.lock().unwrap().insert(n);

        if n == 1 {
            let body = match what {
                "changelog" => synthetic_changelog(n),
                "comment" => synthetic_comments(n, "2026-12-15T09:56:00.000+0000"),
                _ => return (StatusCode::NOT_FOUND, "{}".into()),
            };
            return (StatusCode::OK, body.to_string());
        }
        if n == 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            return (StatusCode::TOO_MANY_REQUESTS, "{}".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let body = match what {
            "changelog" => synthetic_changelog(n),
            "comment" => synthetic_comments(n, "2026-12-15T09:56:00.000+0000"),
            _ => return (StatusCode::NOT_FOUND, "{}".into()),
        };
        (StatusCode::OK, body.to_string())
    }

    let touched = Arc::new(Mutex::new(HashSet::new()));
    let app = Router::new().fallback(handler).with_state(touched.clone());
    let session = custom_session(app).await;

    match scan(&session, "assigned", window(), now())
        .await
        .into_scanned()
    {
        Scanned::Partial(events, error) => {
            assert_eq!(error.code, ErrorCode::RateLimited);
            assert!(
                ids(&events).contains(&(
                    "ticket.commented".to_owned(),
                    "jira:comment:PAY-1:60001".to_owned()
                )),
                "expected collected PAY-1 events to be preserved: {:?}",
                ids(&events)
            );
        }
        other => panic!("expected partial on mid-scan 429, got {other:?}"),
    }

    let count = touched.lock().unwrap().len();
    assert!(
        count < 20,
        "expected fail-fast to stop spawning remaining issues, touched {count} of 20"
    );
}
