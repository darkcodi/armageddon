//! Scans, against a fake GitLab with a few MRs, notes, pushes and pipelines.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use armageddon_bridge::sdk::{Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines};
use armageddon_proto::{BridgeState, ErrorCode, StatusPush, Timestamp};
use common::*;
use gitlab_bridge::GitLabBridge;
use gitlab_bridge::scan::scan;
use serde_json::{Value, json};

#[tokio::test]
async fn reviews_report_requests_comments_approvals_and_pushes() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(scan(&session, "reviews", window()).await.into_scanned());

    let kinds: Vec<(&str, &str)> = vec![
        ("change.review_requested", "gitlab:note:pay/api!118:901"),
        ("change.commented", "gitlab:note:pay/api!118:902"),
        ("change.commented", "gitlab:note:pay/api!118:903"),
        ("change.approved", "gitlab:note:pay/api!118:905"),
        ("change.commented", "gitlab:note:pay/api!118:908"),
        ("change.updated", "gitlab:version:pay/api!118:12"),
    ];
    let expected: Vec<(String, String)> = kinds
        .into_iter()
        .map(|(k, i)| (k.to_owned(), i.to_owned()))
        .collect();
    assert_eq!(ids(&events), expected);

    let asked = find(&events, "gitlab:note:pay/api!118:902");
    assert_eq!(asked["scope"], "reviews");
    assert_eq!(asked["subject"], "gitlab:mr:pay/api!118");
    assert_eq!(
        asked["subject_title"],
        "!118 Retry budget for the payment client"
    );
    assert_eq!(asked["mentions_me"], true);
    assert_eq!(asked["refs"], json!(["jira:issue:PAY-42"]));
    assert_eq!(asked["actor"]["name"], "dana");
    assert_eq!(asked["fields"]["resolved"], false);
    assert_eq!(asked["fields"]["author"], "sam");
    assert_eq!(asked["fields"]["reviewers"], json!(["zzz"]));
    assert_eq!(
        asked["url"],
        "https://gitlab.example.com/pay/api/-/merge_requests/118#note_902"
    );
    assert_eq!(
        asked["location"],
        json!({"label": "pay/api", "ref": "gitlab:project:pay/api", "url": "https://gitlab.example.com/pay/api"})
    );

    let reply = find(&events, "gitlab:note:pay/api!118:903");
    assert_eq!(reply["actor"]["is_me"], true);
    assert_eq!(reply["context"][0]["id"], "gitlab:note:pay/api!118:902");

    let inline = find(&events, "gitlab:note:pay/api!118:908");
    assert_eq!(inline["fields"]["path"], "src/client.rs");
    assert_eq!(inline["fields"]["line"], 118);

    let pushed = find(&events, "gitlab:version:pay/api!118:12");
    assert_eq!(
        pushed["fields"]["head_sha"],
        "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"
    );

    let calls = world.lock().unwrap().calls.clone();
    let listed = calls
        .iter()
        .find(|c| c.starts_with("GET /api/v4/merge_requests?"))
        .unwrap();
    for part in [
        "reviewer_id=42",
        "order_by=created_at",
        "sort=asc",
        "updated_after=2026-12-15T09%3A50%3A00Z",
    ] {
        assert!(listed.split(['?', '&']).any(|q| q == part), "{listed}");
    }
}

#[tokio::test]
async fn mine_reports_opened_merged_and_a_failed_pipeline_for_the_coder() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(scan(&session, "mine", window()).await.into_scanned());
    let pipeline = "gitlab:pipeline:pay/api#77:2026-12-15T09:58:30Z";
    assert_eq!(
        ids(&events),
        [
            ("change.opened".into(), "gitlab:mr:pay/api!120".into()),
            (
                "change.merged".into(),
                "gitlab:state:pay/api!121:merged".into()
            ),
            ("pipeline.failed".into(), pipeline.to_owned()),
        ]
    );

    let opened = find(&events, "gitlab:mr:pay/api!120");
    assert_eq!(opened["title"], "Billing: move to minor units");
    assert_eq!(opened["text"], "Closes PAY-7. Amounts are i64 minor units.");
    assert_eq!(opened["refs"], json!(["jira:issue:PAY-7"]));
    assert_eq!(opened["actor"]["is_me"], true);
    assert_eq!(opened["fields"]["draft"], true);

    let merged = find(&events, "gitlab:state:pay/api!121:merged");
    assert_eq!(merged["actor"]["name"], "dana");
    assert_eq!(merged["fields"]["state"], "merged");

    let failed = find(&events, pipeline);
    assert_eq!(failed["subject"], "gitlab:pipeline:pay/api#77");
    assert_eq!(failed["occurred_at"], "2026-12-15T09:58:30Z");
    assert_eq!(failed["title"], "Pipeline failed: lint, test_proration");
    assert!(failed.get("actor").is_none());
    assert_eq!(
        failed["refs"],
        json!([
            "gitlab:mr:pay/api!120",
            "gitlab:commit:pay/api@c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018"
        ])
    );
    let head = "c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018";
    let fields = &failed["fields"];
    for (key, value) in [
        ("sha", head),
        ("head_sha", head),
        ("ref", "billing-minor-units"),
        ("source_branch", "billing-minor-units"),
        ("target_branch", "main"),
        ("author", "zzz"),
        ("author_id", "42"),
        ("status", "failed"),
        ("pipeline_status", "failed"),
    ] {
        assert_eq!(fields[key], value, "{key}");
    }
    assert_eq!(fields["failed_jobs"], json!(["lint", "test_proration"]));
}

#[tokio::test]
async fn a_project_scope_reports_every_mr_in_it_without_pipelines() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(
        scan(&session, "project:pay/api", window())
            .await
            .into_scanned(),
    );
    assert_eq!(events.len(), 8);
    assert!(
        events
            .iter()
            .all(|e| !e.kind.as_str().starts_with("pipeline."))
    );
    assert!(
        events
            .iter()
            .all(|e| e.scope.as_ref().unwrap().as_str() == "project:pay/api")
    );
}

#[tokio::test]
async fn a_second_scan_gives_the_same_events() {
    let world = Shared::default();
    let session = session(&world).await;
    for scope in ["mine", "reviews", "project:pay/api"] {
        let first = complete(scan(&session, scope, window()).await.into_scanned());
        let second = complete(scan(&session, scope, window()).await.into_scanned());
        let first: Vec<Value> = first.iter().map(json_of).collect();
        let second: Vec<Value> = second.iter().map(json_of).collect();
        assert_eq!(first, second, "{scope}");
    }
}

#[tokio::test]
async fn a_failing_mr_makes_the_scan_partial_and_keeps_the_rest() {
    let world = Shared::default();
    world.lock().unwrap().fail = Some(("/118/discussions", 500));
    let session = session(&world).await;
    match scan(&session, "reviews", window()).await.into_scanned() {
        Scanned::Partial(events, error) => {
            assert_eq!(
                ids(&events),
                [(
                    "change.updated".into(),
                    "gitlab:version:pay/api!118:12".into()
                )]
            );
            assert_eq!(error.code, ErrorCode::UpstreamError);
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
        world.lock().unwrap().fail = Some(("/merge_requests", status));
        let session = session(&world).await;
        match scan(&session, "mine", window()).await.into_scanned() {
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
    let gitlab = fake_gitlab(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(Timestamp::parse("2026-12-15T10:00:00Z").unwrap());
    let running = Sdk::new(GitLabBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(clock)
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running.base_url().endpoint("");
    let base = base.trim_end_matches('/');
    let values = json!({"base_url": gitlab, "projects": ["pay/api"]});
    let status = put_settings(base, values, json!({"token": "test-gitlab-token"})).await;
    assert_eq!(status, 200);

    let seen = daemon
        .wait_for(Duration::from_secs(10), |seen| reports(seen).len() >= 3)
        .await;
    let mut scopes = Vec::new();
    for (at, report) in reports(&seen) {
        assert_eq!(report["status"], "complete", "{report}");
        assert_eq!(report["window"]["from"], "2026-12-15T09:58:00Z");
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
                "mine".to_owned(),
                vec!["gitlab:pipeline:pay/api#77:2026-12-15T09:58:30Z".to_owned()]
            ),
            (
                "project:pay/api".to_owned(),
                vec!["gitlab:note:pay/api!118:905".to_owned()]
            ),
            (
                "reviews".to_owned(),
                vec!["gitlab:note:pay/api!118:905".to_owned()]
            ),
        ]
    );
}

#[tokio::test]
async fn a_rate_limited_scan_sets_degraded_until_and_clears_on_recovery() {
    let world = Shared::default();
    {
        let mut w = world.lock().unwrap();
        w.fail = Some(("/merge_requests", 429));
        w.retry_after = Some(120);
    }
    let gitlab = fake_gitlab(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let start_at = Timestamp::parse("2026-12-15T10:00:00Z").unwrap();
    let expected_until = Timestamp::parse("2026-12-15T10:02:00Z").unwrap();
    let clock = FakeClock::manual_at(start_at);
    let running = Sdk::new(GitLabBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(clock.clone())
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running.base_url().endpoint("");
    let base = base.trim_end_matches('/');
    let values = json!({"base_url": gitlab});
    let status = put_settings(base, values, json!({"token": "test-gitlab-token"})).await;
    assert_eq!(status, 200);

    let statuses = |seen: &[armageddon_bridge::testing::Seen]| -> Vec<StatusPush> {
        seen.iter()
            .filter(|s| s.path == "/v1/status")
            .filter_map(|s| serde_json::from_value::<StatusPush>(s.body.clone()).ok())
            .collect()
    };

    let seen = daemon
        .wait_for(Duration::from_secs(10), |seen| {
            statuses(seen)
                .iter()
                .any(|s| s.state == BridgeState::Degraded)
        })
        .await;
    let degraded = statuses(&seen)
        .into_iter()
        .find(|s| s.state == BridgeState::Degraded)
        .unwrap();
    assert_eq!(degraded.until, Some(expected_until));
    assert_eq!(degraded.message.as_deref(), Some("Rate-limited by GitLab"));

    // Wait for the initial failing scans to settle before recovering.
    daemon
        .wait_for(Duration::from_secs(10), |seen| reports(seen).len() >= 2)
        .await;

    {
        let mut w = world.lock().unwrap();
        w.fail = None;
        w.retry_after = None;
    }
    clock.advance(Duration::from_secs(120));

    let seen = daemon
        .wait_for(Duration::from_secs(10), |seen| {
            statuses(seen).iter().any(|s| s.state == BridgeState::Ok)
        })
        .await;
    let recovered = statuses(&seen)
        .into_iter()
        .rfind(|s| s.state == BridgeState::Ok)
        .unwrap();
    assert_eq!(recovered.until, None);
    assert_eq!(recovered.message, None);
}
