//! Scans, against a fake GitLab with a few MRs, notes, pushes and pipelines.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines};
use armageddon_proto::{BridgeState, ErrorCode, Secret, StatusPush, Timestamp, Window};
use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use common::*;
use gitlab_bridge::GitLabBridge;
use gitlab_bridge::bridge::Session;
use gitlab_bridge::client::{GitLab, User};
use gitlab_bridge::scan::{ScanCache, scan};
use gitlab_bridge::settings::Config;
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify};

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
    assert_eq!(
        pushed["fields"]["commits"],
        json!(["a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"])
    );
    assert_eq!(pushed["actor"]["name"], "sam");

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

fn custom_session(base_url: &str) -> Session {
    let base_url = reqwest::Url::parse(base_url).unwrap();
    Session {
        gitlab: GitLab::new(&base_url, Secret::new("test-gitlab-token"), 1200).unwrap(),
        me: User {
            id: 42,
            username: "zzz".into(),
            name: "Zed Ward".into(),
        },
        config: Config {
            base_url,
            token: Secret::new("test-gitlab-token"),
            projects: vec!["pay/api".into()],
            interval_minutes: 2,
            budget_per_min: 1200,
        },
        cache: ScanCache::default(),
    }
}

fn make_mr(iid: u64, updated_at: &str) -> Value {
    json!({
        "iid": iid, "project_id": 3,
        "title": format!("MR !{iid}"),
        "state": "opened",
        "created_at": "2026-12-15T08:00:00.000Z",
        "updated_at": updated_at,
        "author": user(42, "zzz", "Zed Ward"),
        "reviewers": [],
        "source_branch": format!("branch-{iid}"), "target_branch": "main", "draft": false,
        "sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
        "web_url": format!("https://gitlab.example.com/pay/api/-/merge_requests/{iid}"),
        "references": {"full": format!("pay/api!{iid}")}
    })
}

#[tokio::test]
async fn concurrent_mr_and_pipeline_scanning_overlaps_in_flight() {
    let mr_barrier = Arc::new(Barrier::new(2));
    let pipe_barrier = Arc::new(Barrier::new(2));
    let app = Router::new().fallback({
        let mr_barrier = mr_barrier.clone();
        let pipe_barrier = pipe_barrier.clone();
        move |uri: Uri| {
            let mr_barrier = mr_barrier.clone();
            let pipe_barrier = pipe_barrier.clone();
            async move {
                let path = uri.path();
                let mut headers = HeaderMap::new();
                headers.insert("x-next-page", HeaderValue::from_static(""));
                let body = match path {
                    "/api/v4/merge_requests" => json!([
                        make_mr(101, "2026-12-15T09:55:00.000Z"),
                        make_mr(102, "2026-12-15T09:56:00.000Z"),
                    ]),
                    "/api/v4/projects/3/merge_requests/101/discussions" => {
                        mr_barrier.wait().await;
                        json!([{"id": "d101", "notes": [note(1010, user(19, "dana", "Dana"), "2026-12-15T09:55:00.000Z", "note 101")]}])
                    }
                    "/api/v4/projects/3/merge_requests/102/discussions" => {
                        mr_barrier.wait().await;
                        json!([{"id": "d102", "notes": [note(1020, user(19, "dana", "Dana"), "2026-12-15T09:56:00.000Z", "note 102")]}])
                    }
                    "/api/v4/projects/3/merge_requests/101/versions"
                    | "/api/v4/projects/3/merge_requests/102/versions" => json!([]),
                    "/api/v4/projects/3/merge_requests/101/pipelines" => json!([
                        {"id": 701, "status": "success", "updated_at": "2026-12-15T09:57:00.000Z"}
                    ]),
                    "/api/v4/projects/3/merge_requests/102/pipelines" => json!([
                        {"id": 702, "status": "success", "updated_at": "2026-12-15T09:58:00.000Z"}
                    ]),
                    "/api/v4/projects/3/pipelines/701" => {
                        pipe_barrier.wait().await;
                        json!({
                            "id": 701, "status": "success", "ref": "branch-101",
                            "sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
                            "finished_at": "2026-12-15T09:57:00.000Z",
                            "web_url": "https://gitlab.example.com/pay/api/-/pipelines/701"
                        })
                    }
                    "/api/v4/projects/3/pipelines/702" => {
                        pipe_barrier.wait().await;
                        json!({
                            "id": 702, "status": "success", "ref": "branch-102",
                            "sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
                            "finished_at": "2026-12-15T09:58:00.000Z",
                            "web_url": "https://gitlab.example.com/pay/api/-/pipelines/702"
                        })
                    }
                    _ => return (StatusCode::NOT_FOUND, headers, "{}".to_owned()),
                };
                (StatusCode::OK, headers, body.to_string())
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let session = custom_session(&url);
    // If either MR discussions or pipeline details were fetched sequentially, the barriers would deadlock.
    let events = tokio::time::timeout(Duration::from_secs(5), async {
        complete(scan(&session, "mine", window()).await.into_scanned())
    })
    .await
    .expect("concurrent scan timed out — MR or pipeline calls did not overlap");

    assert_eq!(
        ids(&events),
        [
            (
                "change.commented".into(),
                "gitlab:note:pay/api!101:1010".into()
            ),
            (
                "change.commented".into(),
                "gitlab:note:pay/api!102:1020".into()
            ),
            (
                "pipeline.succeeded".into(),
                "gitlab:pipeline:pay/api#701:2026-12-15T09:57:00Z".into()
            ),
            (
                "pipeline.succeeded".into(),
                "gitlab:pipeline:pay/api#702:2026-12-15T09:58:00Z".into()
            ),
        ]
    );
}

#[tokio::test]
async fn versions_since_stops_early_and_preserves_initial_push_semantics() {
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let app = Router::new().fallback({
        let calls = calls.clone();
        move |uri: Uri| {
            let calls = calls.clone();
            async move {
                let path = uri.path().to_owned();
                let query = uri.query().unwrap_or_default().to_owned();
                calls.lock().unwrap().push(format!("{path}?{query}"));
                let page: u32 = query
                    .split('&')
                    .find_map(|p| p.strip_prefix("page="))
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(1);
                let mut headers = HeaderMap::new();
                let (body, next) = match (path.as_str(), page) {
                    ("/api/v4/projects/pay%2Fapi/merge_requests", _) => (
                        json!([
                            make_mr(201, "2026-12-15T09:55:00.000Z"),
                            make_mr(202, "2026-12-15T09:55:00.000Z"),
                            make_mr(203, "2026-12-15T09:58:00.000Z"),
                        ]),
                        "",
                    ),
                    (
                        "/api/v4/projects/3/merge_requests/201/discussions"
                        | "/api/v4/projects/3/merge_requests/202/discussions"
                        | "/api/v4/projects/3/merge_requests/203/discussions",
                        _,
                    ) => (json!([]), ""),
                    // MR 201: newest-first across 2 pages; page 1 already crosses 09:50 -> stops before page 2.
                    ("/api/v4/projects/3/merge_requests/201/versions", 1) => (
                        json!([
                            {"id": 30, "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:55:00.000Z"},
                            {"id": 29, "head_commit_sha": "b41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:52:00.000Z"},
                            {"id": 28, "head_commit_sha": "c41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:45:00.000Z"},
                        ]),
                        "2",
                    ),
                    ("/api/v4/projects/3/merge_requests/201/versions", 2) => (
                        json!([
                            {"id": 27, "head_commit_sha": "d41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T08:00:00.000Z"},
                        ]),
                        "",
                    ),
                    // MR 202: single page (!has_older); both in window, so id=1 is excluded as initial push.
                    ("/api/v4/projects/3/merge_requests/202/versions", 1) => (
                        json!([
                            {"id": 2, "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:55:00.000Z"},
                            {"id": 1, "head_commit_sha": "b41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:51:00.000Z"},
                        ]),
                        "",
                    ),
                    // MR 203: ascending (NOT newest-first) across 2 pages -> must NOT stop early!
                    ("/api/v4/projects/3/merge_requests/203/versions", 1) => (
                        json!([
                            {"id": 1, "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:40:00.000Z"},
                            {"id": 2, "head_commit_sha": "b41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:54:00.000Z"},
                        ]),
                        "2",
                    ),
                    ("/api/v4/projects/3/merge_requests/203/versions", 2) => (
                        json!([
                            {"id": 3, "head_commit_sha": "c41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:58:00.000Z"},
                        ]),
                        "",
                    ),
                    _ => return (StatusCode::NOT_FOUND, headers, "{}".to_owned()),
                };
                headers.insert("x-next-page", HeaderValue::from_static(next));
                (StatusCode::OK, headers, body.to_string())
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let session = custom_session(&url);
    let events = complete(
        scan(&session, "project:pay/api", window())
            .await
            .into_scanned(),
    );
    assert_eq!(
        ids(&events),
        [
            (
                "change.updated".into(),
                "gitlab:version:pay/api!201:30".into()
            ),
            (
                "change.updated".into(),
                "gitlab:version:pay/api!201:29".into()
            ),
            (
                "change.updated".into(),
                "gitlab:version:pay/api!202:2".into()
            ),
            (
                "change.updated".into(),
                "gitlab:version:pay/api!203:2".into()
            ),
            (
                "change.updated".into(),
                "gitlab:version:pay/api!203:3".into()
            ),
        ]
    );

    let recorded = calls.lock().unwrap().clone();
    assert!(
        !recorded
            .iter()
            .any(|c| c.contains("/201/versions") && c.contains("page=2")),
        "MR 201 should stop early on page 1: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|c| c.contains("/203/versions") && c.contains("page=2")),
        "MR 203 (not newest-first) must fetch page 2: {recorded:?}"
    );
}

#[tokio::test]
async fn scan_cache_reuses_invalidates_widens_and_bypasses_near_window_end() {
    // 1. Overlapping scopes & repeated scan reuse cached MR discussions/versions and terminal pipeline.
    let world = Shared::default();
    let session = session(&world).await;
    let first = complete(scan(&session, "mine", window()).await.into_scanned());
    let calls_after_first = world.lock().unwrap().calls.len();
    let second = complete(scan(&session, "mine", window()).await.into_scanned());
    assert_eq!(ids(&first), ids(&second));
    let second_calls: Vec<String> = world.lock().unwrap().calls[calls_after_first..].to_vec();
    assert!(
        second_calls.iter().all(|c| !c.contains("/discussions")
            && !c.contains("/versions")
            && !c.contains("/pipelines/77")),
        "second scan should hit MR & pipeline caches: {second_calls:?}"
    );

    let calls_before_project = world.lock().unwrap().calls.len();
    let _project_events = complete(
        scan(&session, "project:pay/api", window())
            .await
            .into_scanned(),
    );
    let project_calls: Vec<String> = world.lock().unwrap().calls[calls_before_project..].to_vec();
    assert!(
        project_calls.iter().all(|c| !c.contains("/120/discussions")
            && !c.contains("/120/versions")
            && !c.contains("/121/discussions")
            && !c.contains("/121/versions")),
        "overlapping project scope should reuse cached !120 and !121: {project_calls:?}"
    );

    // 2. Custom server testing invalidation on updated_at change, versions_covered_since widening,
    // and 2s window.to() safety bypass for both MRs and terminal pipelines.
    struct CacheWorld {
        mr_updated_at: String,
        extra_note: bool,
        pipe_updated_at: String,
        calls: Vec<String>,
    }
    let state = Arc::new(Mutex::new(CacheWorld {
        mr_updated_at: "2026-12-15T09:56:00.000Z".into(),
        extra_note: false,
        pipe_updated_at: "2026-12-15T09:56:00.000Z".into(),
        calls: Vec::new(),
    }));
    let app = Router::new().fallback({
        let state = state.clone();
        move |uri: Uri| {
            let state = state.clone();
            async move {
                let path = uri.path().to_owned();
                let query = uri.query().unwrap_or_default().to_owned();
                let (mr_updated_at, extra_note, pipe_updated_at) = {
                    let mut s = state.lock().unwrap();
                    s.calls.push(format!("{path}?{query}"));
                    (
                        s.mr_updated_at.clone(),
                        s.extra_note,
                        s.pipe_updated_at.clone(),
                    )
                };
                let page: u32 = query
                    .split('&')
                    .find_map(|p| p.strip_prefix("page="))
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(1);
                let mut headers = HeaderMap::new();
                let (body, next) = match (path.as_str(), page) {
                    ("/api/v4/merge_requests", _) => (json!([make_mr(301, &mr_updated_at)]), ""),
                    ("/api/v4/projects/3/merge_requests/301/discussions", _) => {
                        let mut notes = vec![note(
                            3010,
                            user(19, "dana", "Dana"),
                            "2026-12-15T09:56:00.000Z",
                            "initial note",
                        )];
                        if extra_note {
                            notes.push(note(
                                3011,
                                user(19, "dana", "Dana"),
                                "2026-12-15T09:57:00.000Z",
                                "after update",
                            ));
                        }
                        (json!([{"id": "d301", "notes": notes}]), "")
                    }
                    // Multi-page versions: page 1 covers [09:50, ...), page 2 covers 09:45 & initial push.
                    ("/api/v4/projects/3/merge_requests/301/versions", 1) => (
                        json!([
                            {"id": 32, "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:56:00.000Z"},
                            {"id": 31, "head_commit_sha": "b41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:52:00.000Z"},
                        ]),
                        "2",
                    ),
                    ("/api/v4/projects/3/merge_requests/301/versions", 2) => (
                        json!([
                            {"id": 30, "head_commit_sha": "c41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:45:00.000Z"},
                            {"id": 29, "head_commit_sha": "d41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T08:00:00.000Z"},
                        ]),
                        "",
                    ),
                    ("/api/v4/projects/3/merge_requests/301/pipelines", _) => (
                        json!([{"id": 801, "status": "failed", "updated_at": pipe_updated_at}]),
                        "",
                    ),
                    ("/api/v4/projects/3/pipelines/801", _) => (
                        json!({
                            "id": 801, "status": "failed", "ref": "branch-301",
                            "sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
                            "finished_at": pipe_updated_at,
                            "web_url": "https://gitlab.example.com/pay/api/-/pipelines/801"
                        }),
                        "",
                    ),
                    ("/api/v4/projects/3/pipelines/801/jobs", _) => {
                        (json!([{"name": "unit"}]), "")
                    }
                    _ => return (StatusCode::NOT_FOUND, headers, "{}".to_owned()),
                };
                headers.insert("x-next-page", HeaderValue::from_static(next));
                (StatusCode::OK, headers, body.to_string())
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let session = custom_session(&url);
    let win = |from: &str, to: &str| {
        Window::new(
            Timestamp::parse(from).unwrap(),
            Timestamp::parse(to).unwrap(),
        )
        .unwrap()
    };

    // Narrow window [09:55, 10:00): stops on page 1 of versions (v31 @ 09:52 < 09:55), caches entry.
    let narrow = complete(
        scan(
            &session,
            "mine",
            win("2026-12-15T09:55:00Z", "2026-12-15T10:00:00Z"),
        )
        .await
        .into_scanned(),
    );
    assert!(ids(&narrow).contains(&(
        "change.updated".into(),
        "gitlab:version:pay/api!301:32".into()
    )));

    // Wider window [09:40, 10:00) on unchanged updated_at: reuses cached discussions (0 discussion
    // calls!) and widens versions_since to fetch page 2 (picking up v31 and v30, excluding initial v29).
    let before_widen = state.lock().unwrap().calls.len();
    let wide = complete(
        scan(
            &session,
            "mine",
            win("2026-12-15T09:40:00Z", "2026-12-15T10:00:00Z"),
        )
        .await
        .into_scanned(),
    );
    let widen_calls: Vec<String> = state.lock().unwrap().calls[before_widen..].to_vec();
    assert!(
        widen_calls.iter().all(|c| !c.contains("/discussions")),
        "widening should reuse cached discussions: {widen_calls:?}"
    );
    assert!(
        widen_calls
            .iter()
            .any(|c| c.contains("/301/versions") && c.contains("page=2")),
        "widening should fetch older version pages: {widen_calls:?}"
    );
    let wide_ids = ids(&wide);
    for expected in [
        "gitlab:version:pay/api!301:32",
        "gitlab:version:pay/api!301:31",
        "gitlab:version:pay/api!301:30",
    ] {
        assert!(
            wide_ids.iter().any(|(_, id)| id == expected),
            "missing {expected} in {wide_ids:?}"
        );
    }

    // Invalidation when updated_at changes -> re-fetches discussions and sees new note 3011.
    {
        let mut s = state.lock().unwrap();
        s.mr_updated_at = "2026-12-15T09:57:00.000Z".into();
        s.extra_note = true;
    }
    let after_update = complete(
        scan(
            &session,
            "mine",
            win("2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
        )
        .await
        .into_scanned(),
    );
    assert!(ids(&after_update).contains(&(
        "change.commented".into(),
        "gitlab:note:pay/api!301:3011".into()
    )));

    // Bypass within 2s of window.to() for both MR and terminal pipeline.
    {
        let mut s = state.lock().unwrap();
        s.mr_updated_at = "2026-12-15T09:59:59.000Z".into();
        s.pipe_updated_at = "2026-12-15T09:59:59.000Z".into();
    }
    let edge_window = win("2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z");
    let _ = complete(scan(&session, "mine", edge_window).await.into_scanned());
    let before_second_edge = state.lock().unwrap().calls.len();
    let _ = complete(scan(&session, "mine", edge_window).await.into_scanned());
    let edge_calls: Vec<String> = state.lock().unwrap().calls[before_second_edge..].to_vec();
    assert!(
        edge_calls.iter().any(|c| c.contains("/301/discussions")),
        "MR within 2s of window.to() must bypass cache: {edge_calls:?}"
    );
    assert!(
        edge_calls.iter().any(|c| c.contains("/301/versions")),
        "MR versions within 2s of window.to() must bypass cache: {edge_calls:?}"
    );
    assert!(
        edge_calls.iter().any(|c| c.contains("/pipelines/801?")),
        "pipeline within 2s of window.to() must bypass cache: {edge_calls:?}"
    );
    assert!(
        edge_calls.iter().any(|c| c.contains("/pipelines/801/jobs")),
        "failed jobs within 2s of window.to() must bypass cache: {edge_calls:?}"
    );
}

#[tokio::test]
async fn fatal_error_aborts_remaining_concurrent_mr_tasks_and_keeps_completed_events() {
    let first_done = Arc::new(Notify::new());
    let discussion_calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().fallback({
        let first_done = first_done.clone();
        let discussion_calls = discussion_calls.clone();
        move |uri: Uri| {
            let first_done = first_done.clone();
            let discussion_calls = discussion_calls.clone();
            async move {
                let path = uri.path().to_owned();
                let mut headers = HeaderMap::new();
                headers.insert("x-next-page", HeaderValue::from_static(""));
                if path == "/api/v4/projects/pay%2Fapi/merge_requests" {
                    let mrs: Vec<Value> = (1..=20)
                        .map(|i| make_mr(i, "2026-12-15T09:55:00.000Z"))
                        .collect();
                    return (StatusCode::OK, headers, json!(mrs).to_string());
                }
                if path == "/api/v4/projects/3/merge_requests/1/discussions" {
                    discussion_calls.fetch_add(1, Ordering::SeqCst);
                    let body = json!([{"id": "d1", "notes": [note(1001, user(19, "dana", "Dana"), "2026-12-15T09:55:00.000Z", "first ok")]}]);
                    return (StatusCode::OK, headers, body.to_string());
                }
                if path == "/api/v4/projects/3/merge_requests/1/versions" {
                    first_done.notify_one();
                    return (StatusCode::OK, headers, "[]".to_owned());
                }
                if path == "/api/v4/projects/3/merge_requests/2/discussions" {
                    discussion_calls.fetch_add(1, Ordering::SeqCst);
                    // Ensure MR !1 completes before !2 triggers the fatal 429.
                    first_done.notified().await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    return (StatusCode::TOO_MANY_REQUESTS, headers, "{}".to_owned());
                }
                if path.ends_with("/discussions") {
                    discussion_calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    return (StatusCode::OK, headers, "[]".to_owned());
                }
                if path.ends_with("/versions") {
                    return (StatusCode::OK, headers, "[]".to_owned());
                }
                (StatusCode::NOT_FOUND, headers, "{}".to_owned())
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let session = custom_session(&url);
    match scan(&session, "project:pay/api", window())
        .await
        .into_scanned()
    {
        Scanned::Partial(events, error) => {
            assert_eq!(error.code, ErrorCode::RateLimited);
            assert!(
                ids(&events).contains(&(
                    "change.commented".into(),
                    "gitlab:note:pay/api!1:1001".into()
                )),
                "expected completed MR !1 event to be kept: {:?}",
                ids(&events)
            );
            let started = discussion_calls.load(Ordering::SeqCst);
            assert!(
                started < 20,
                "fatal 429 should abort remaining queued MR tasks, but all {started} ran"
            );
        }
        other => panic!("expected Partial(RateLimited), got {other:?}"),
    }
}

#[tokio::test]
async fn multi_commit_push_lists_all_commits_from_html_system_note() {
    let app = Router::new().fallback(move |uri: Uri| async move {
        let path = uri.path();
        let mut headers = HeaderMap::new();
        headers.insert("x-next-page", HeaderValue::from_static(""));
        let body = match path {
            "/api/v4/projects/pay%2Fapi/merge_requests" => {
                json!([make_mr(401, "2026-12-15T09:55:00.000Z")])
            }
            "/api/v4/projects/3/merge_requests/401/discussions" => json!([
                {
                    "id": "d401",
                    "notes": [system(
                        4010,
                        user(12, "sam", "Sam Patel"),
                        "2026-12-15T09:55:01.000Z",
                        "added 4 commits\n\n<ul><li>00001111...00002222 - 2 commits from branch <code>main</code></li><li>1111aaaa - First fix</li><li>a41c9e2f - Retry budget</li></ul>\n\n[Compare with previous version](/pay/api/-/merge_requests/401/diffs?diff_id=42&start_sha=5e0f2a7c)"
                    )]
                }
            ]),
            "/api/v4/projects/3/merge_requests/401/versions" => json!([
                {
                    "id": 42,
                    "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
                    "created_at": "2026-12-15T09:55:00.000Z"
                },
                {
                    "id": 41,
                    "head_commit_sha": "5e0f2a7c9b4d1e6a3f8c0b2d7e9a4c6f1b3d5e80",
                    "created_at": "2026-12-15T08:00:00.000Z"
                }
            ]),
            _ => return (StatusCode::NOT_FOUND, headers, "{}".to_owned()),
        };
        (StatusCode::OK, headers, body.to_string())
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let session = custom_session(&url);
    let events = complete(
        scan(&session, "project:pay/api", window())
            .await
            .into_scanned(),
    );
    let pushed = find(&events, "gitlab:version:pay/api!401:42");
    assert_eq!(pushed["title"], "New commits");
    assert_eq!(pushed["actor"]["name"], "sam");
    assert_eq!(
        pushed["fields"]["commits"],
        json!(["1111aaaa", "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"])
    );
}
