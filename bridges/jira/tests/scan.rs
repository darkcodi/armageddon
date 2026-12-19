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
