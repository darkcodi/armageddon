//! Scans, against a fake Sentry with a few issues and their activity.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{BridgeState, ErrorCode, StatusPush, Timestamp};
use common::*;
use sentry_bridge::scan::scan;
use serde_json::{Value, json};

const PROJECT: &str = "project:payments-api";

#[tokio::test]
async fn a_project_scope_reports_new_and_regressed_issues() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(scan(&session, PROJECT, window()).await.into_scanned());

    assert_eq!(
        ids(&events),
        pairs_of(&[
            ("alert.fired", "sentry:issue:4001"),
            ("ticket.assigned", "sentry:activity:4002:9003"),
            ("alert.fired", "sentry:activity:4002:9004"),
            ("ticket.commented", "sentry:comment:4002:9005"),
        ])
    );

    let new = find(&events, "sentry:issue:4001");
    assert_eq!(new["scope"], PROJECT);
    assert_eq!(new["subject"], "sentry:issue:4001");
    assert_eq!(
        new["subject_title"],
        "PAYMENTS-API-1A TimeoutError: read timed out"
    );
    assert_eq!(new["title"], "TimeoutError: read timed out");
    assert_eq!(new["occurred_at"], "2026-12-15T09:55:00.123456Z");
    assert_eq!(new["url"], "https://acme.sentry.io/issues/4001/");
    assert_eq!(
        new["location"],
        json!({
            "label": "payments-api",
            "ref": "sentry:project:payments-api",
            "url": "https://acme.sentry.io/issues/?project=101"
        })
    );
    assert!(new.get("actor").is_none());
    let fields = &new["fields"];
    for (key, value) in [
        ("reason", json!("new")),
        ("severity", json!("high")),
        ("alert_name", json!("TimeoutError: read timed out")),
        ("count", json!(12)),
        ("user_count", json!(3)),
        ("status", json!("unresolved")),
        ("substatus", json!("new")),
        ("level", json!("error")),
        ("priority", json!("high")),
        ("culprit", json!("payments.client in send")),
        ("short_id", json!("PAYMENTS-API-1A")),
        ("project", json!("payments-api")),
        ("first_seen", json!("2026-12-15T09:55:00.123456Z")),
        ("last_seen", json!("2026-12-15T09:58:00Z")),
        ("is_unhandled", json!(true)),
    ] {
        assert_eq!(fields[key], value, "{key}");
    }

    let assigned = find(&events, "sentry:activity:4002:9003");
    assert_eq!(assigned["title"], "Assigned to zward");
    assert_eq!(assigned["actor"]["name"], "dana");
    assert_eq!(assigned["actor"]["display_name"], "Dana Kim");
    assert_eq!(assigned["fields"]["assignee"], "zward");
    assert_eq!(assigned["fields"]["assignee_id"], "42");
    assert_eq!(assigned["fields"]["assignee_type"], "user");
    assert_eq!(
        assigned["url"],
        "https://acme.sentry.io/issues/4002/activity/"
    );

    let regressed = find(&events, "sentry:activity:4002:9004");
    assert_eq!(regressed["title"], "Regressed in api@1.4.2");
    assert_eq!(regressed["fields"]["reason"], "regressed");
    assert_eq!(regressed["fields"]["version"], "api@1.4.2");
    assert_eq!(regressed["fields"]["severity"], "medium");
    assert!(regressed.get("actor").is_none());

    let comment = find(&events, "sentry:comment:4002:9005");
    assert_eq!(comment["text"], "@zward this is back after PAY-42");
    assert_eq!(comment["mentions_me"], true);
    assert_eq!(comment["refs"], json!(["jira:issue:PAY-42"]));
    assert_eq!(comment["context"].as_array().unwrap().len(), 1);
    assert_eq!(comment["context"][0]["id"], "sentry:comment:4002:9001");
    assert_eq!(comment["context"][0]["text"], "Seen once, watching");

    let all = serde_json::to_string(&events.iter().map(json_of).collect::<Vec<_>>()).unwrap();
    assert!(!all.contains("example.com"), "an email in {all}");

    let calls = calls(&world);
    let listed: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("GET /api/0/organizations/acme/issues/?"))
        .collect();
    assert_eq!(listed.len(), 2, "{calls:?}");
    for part in [
        "query=lastSeen:>=2026-12-15T09:50:00Z",
        "sort=new",
        "statsPeriod=90d",
        "project=101",
        "environment=production",
        "limit=100",
    ] {
        assert!(
            listed[0].split(['?', '&']).any(|q| q == part),
            "{part}: {}",
            listed[0]
        );
    }
    assert!(listed[1].ends_with("&cursor=0:2:0"), "{}", listed[1]);
    // A new and an ongoing issue hold no activity worth a call.
    let read: Vec<&String> = calls
        .iter()
        .filter(|c| c.contains("/activities/"))
        .collect();
    assert_eq!(
        read,
        ["GET /api/0/organizations/acme/issues/4002/activities/?"]
    );
}

#[tokio::test]
async fn the_assigned_scope_reads_the_activity_of_open_and_resolved_issues() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(scan(&session, "assigned", window()).await.into_scanned());

    assert_eq!(
        ids(&events),
        pairs_of(&[
            ("ticket.assigned", "sentry:activity:4002:9003"),
            ("alert.fired", "sentry:activity:4002:9004"),
            ("ticket.commented", "sentry:comment:4002:9005"),
            ("alert.resolved", "sentry:activity:4004:9102"),
        ])
    );
    assert!(
        events
            .iter()
            .all(|e| e.scope.as_ref().unwrap().as_str() == "assigned")
    );

    let resolved = find(&events, "sentry:activity:4004:9102");
    assert_eq!(resolved["title"], "Resolved in web@2.0.0");
    assert_eq!(resolved["actor"]["is_me"], true);
    assert_eq!(resolved["actor"]["name"], "zward");
    assert_eq!(resolved["location"]["label"], "web");
    let fields = &resolved["fields"];
    assert_eq!(fields["resolution"], "in_release");
    assert_eq!(fields["version"], "web@2.0.0");
    assert_eq!(fields["status"], "resolved");
    assert_eq!(fields["severity"], "critical");
    assert_eq!(fields["assignee"], "payments");
    assert_eq!(fields["count"], 5);

    let calls = calls(&world);
    let listed: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("GET /api/0/organizations/acme/issues/?"))
        .collect();
    assert_eq!(listed.len(), 2, "{calls:?}");
    for (call, parts) in listed.iter().zip([
        [
            "query=assigned:[me,my_teams] is:unresolved",
            "statsPeriod=90d",
            "limit=50",
        ],
        [
            "query=assigned:[me,my_teams] is:resolved",
            "statsPeriod=14d",
            "limit=20",
        ],
    ]) {
        let fixed = ["sort=date", "collapse=stats", "collapse=lifetime"];
        for part in parts.into_iter().chain(fixed) {
            assert!(call.split(['?', '&']).any(|q| q == part), "{part}: {call}");
        }
        assert!(!call.contains("project="), "{call}");
        assert!(!call.contains("environment="), "{call}");
    }
}

#[tokio::test]
async fn a_second_scan_gives_the_same_events() {
    let world = Shared::default();
    let session = session(&world).await;
    for scope in ["assigned", PROJECT] {
        let first = complete(scan(&session, scope, window()).await.into_scanned());
        let second = complete(scan(&session, scope, window()).await.into_scanned());
        let first: Vec<Value> = first.iter().map(json_of).collect();
        let second: Vec<Value> = second.iter().map(json_of).collect();
        assert_eq!(first, second, "{scope}");
    }
}

#[tokio::test]
async fn a_failing_issue_makes_the_scan_partial_and_keeps_the_rest() {
    let world = Shared::default();
    world.lock().unwrap().fail = Some(("/4002/activities/", 500));
    let session = session(&world).await;
    match scan(&session, PROJECT, window()).await.into_scanned() {
        Scanned::Partial(events, error) => {
            assert_eq!(
                ids(&events),
                pairs_of(&[("alert.fired", "sentry:issue:4001")])
            );
            assert_eq!(error.code, ErrorCode::UpstreamError);
            assert!(
                error.message.starts_with("PAYMENTS-API-0F: "),
                "{}",
                error.message
            );
            assert!(error.message.contains("HTTP 500"), "{}", error.message);
        }
        other => panic!("not partial: {other:?}"),
    }
}

#[tokio::test]
async fn too_many_assigned_issues_make_the_scan_partial() {
    let world = Shared::default();
    world.lock().unwrap().more_assigned = true;
    let session = session(&world).await;
    match scan(&session, "assigned", window()).await.into_scanned() {
        Scanned::Partial(events, error) => {
            assert_eq!(events.len(), 4);
            assert_eq!(
                error.message,
                "more than 50 open issues are assigned to you: read the 50 seen last"
            );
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
        world.lock().unwrap().fail = Some(("/issues/", status));
        let session = session(&world).await;
        match scan(&session, "assigned", window()).await.into_scanned() {
            Scanned::Failed(error) => assert_eq!(error.code, code, "{status}"),
            other => panic!("{status}: not failed: {other:?}"),
        }
    }
}

#[tokio::test]
async fn an_unknown_scope_is_partial_and_empty() {
    let world = Shared::default();
    let session = session(&world).await;
    match scan(&session, "project:web", window()).await.into_scanned() {
        Scanned::Partial(events, error) => {
            assert!(events.is_empty());
            assert_eq!(error.message, "project:web is not a scope of this bridge");
        }
        other => panic!("not partial: {other:?}"),
    }
    assert!(calls(&world).is_empty());
}

/// The SDK runs the scans: each scope's first window is one interval back, and the events go
/// before their report (SPEC §11.2, §17.1).
#[tokio::test]
async fn the_sdk_pushes_each_scope_events_before_its_report() {
    let started = start().await;
    let seen = started.daemon.seen();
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
    assert_eq!(
        scopes,
        [
            (
                "assigned".to_owned(),
                vec![
                    "sentry:comment:4002:9005".to_owned(),
                    "sentry:activity:4004:9102".to_owned()
                ]
            ),
            (
                PROJECT.to_owned(),
                vec![
                    "sentry:issue:4001".to_owned(),
                    "sentry:comment:4002:9005".to_owned()
                ]
            ),
        ]
    );
}

#[tokio::test]
async fn a_rate_limited_scan_surfaces_retry_after_until_and_recovers_on_success() {
    let started = start().await;
    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/issues/", 429));
        world.retry_after = Some("120");
    }

    // Trigger the next scheduled scan pass at 2026-12-15T10:05:00Z.
    started.clock.advance(Duration::from_secs(300));
    started
        .daemon
        .wait_for(WITHIN, |seen| {
            reports(seen).len() >= 4
                && seen
                    .iter()
                    .any(|s| s.path == "/v1/status" && s.body["state"] == "degraded")
        })
        .await;

    let degraded: StatusPush = started
        .daemon
        .of("/v1/status")
        .into_iter()
        .map(|s| serde_json::from_value::<StatusPush>(s.body).unwrap())
        .rfind(|s| s.state == BridgeState::Degraded)
        .unwrap();
    assert_eq!(degraded.message.as_deref(), Some("Rate-limited by Sentry"));
    assert_eq!(
        degraded.until,
        Some(Timestamp::parse("2026-12-15T10:07:00Z").unwrap())
    );

    {
        let mut world = started.world.lock().unwrap();
        world.fail = None;
        world.retry_after = None;
    }

    // The next scan succeeds and clears the rate-limited status.
    started.clock.advance(Duration::from_secs(300));
    started
        .daemon
        .wait_for(WITHIN, |seen| {
            seen.iter()
                .any(|s| s.path == "/v1/status" && s.body["state"] == "ok")
        })
        .await;

    let recovered: StatusPush = started
        .daemon
        .of("/v1/status")
        .into_iter()
        .map(|s| serde_json::from_value::<StatusPush>(s.body).unwrap())
        .rfind(|s| s.state == BridgeState::Ok)
        .unwrap();
    assert_eq!(recovered.until, None);
}
