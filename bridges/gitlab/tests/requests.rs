//! Requests, through the SDK, against the fake GitLab: what the Coder and the Reviewer read.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::Level;
use common::*;
use serde_json::{Value, json};

fn id(n: u32) -> String {
    format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}")
}

/// `POST /v1/requests`: the status and the body.
async fn ask(started: &Started, n: u32, kind: &str, params: Value) -> (u16, Value) {
    let body = json!({"request_id": id(n), "kind": kind, "params": params, "deadline": LATER});
    started.post("/v1/requests", &body).await
}

/// The outcome of request `n`, once it is pushed.
async fn outcome(started: &Started, n: u32) -> Value {
    started.outcome(&id(n)).await
}

/// Asks, and gives the outcome of a request that completed.
async fn completed(started: &Started, n: u32, kind: &str, params: Value) -> Value {
    let (status, body) = ask(started, n, kind, params).await;
    assert_eq!(status, 202, "{body}");
    let outcome = outcome(started, n).await;
    assert_eq!(outcome["status"], "completed", "{outcome}");
    outcome
}

/// The events pushed for request `n`.
fn answered(started: &Started, n: u32) -> Vec<Value> {
    started
        .daemon
        .of("/v1/events")
        .iter()
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap_or_default())
        .filter(|e| e["request_id"] == id(n).as_str())
        .collect()
}

fn scanned(started: &Started, id: &str) -> Value {
    started
        .daemon
        .of("/v1/events")
        .iter()
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap_or_default())
        .find(|e| e["id"] == id && e.get("scan_id").is_some())
        .unwrap()
}

/// The Coder starts from `pipeline.failed` and reads the MR and the pipeline with `object`:
/// each must agree with the event.
#[tokio::test]
async fn objects_agree_with_the_failed_pipeline_event() {
    let started = start().await;
    let event = scanned(&started, "gitlab:pipeline:pay/api#77:2026-12-15T09:58:30Z");

    let mr_ref = "gitlab:mr:pay/api!120";
    let mr = completed(&started, 1, "object", json!({"ref": mr_ref})).await;
    assert_eq!(mr["events"], 0);
    let result = &mr["result"];
    assert_eq!(result["ref"], mr_ref);
    assert_eq!(result["title"], "Billing: move to minor units");
    assert_eq!(
        result["url"],
        "https://gitlab.example.com/pay/api/-/merge_requests/120"
    );
    assert_eq!(result["text"], "Closes PAY-7. Amounts are i64 minor units.");
    assert_eq!(result["text_format"], "markdown");
    let fields = &result["fields"];
    assert_eq!(fields["state"], "opened");
    assert_eq!(fields["author"], "zzz");
    assert_eq!(fields["author_id"], "42");
    assert_eq!(fields["head_sha"], HEAD_120);
    assert_eq!(fields["pipeline_status"], "failed");
    assert_eq!(fields["approvals"], 0);
    assert_eq!(fields["approvals_required"], 1);
    for key in [
        "head_sha",
        "source_branch",
        "target_branch",
        "author",
        "author_id",
        "failed_jobs",
    ] {
        assert_eq!(fields[key], event["fields"][key], "{key}");
    }

    let pipeline_ref = event["subject"].as_str().unwrap();
    let pipeline = completed(&started, 2, "object", json!({"ref": pipeline_ref})).await;
    assert_eq!(pipeline["events"], 0);
    let result = &pipeline["result"];
    assert_eq!(result["ref"], pipeline_ref);
    assert_eq!(result["title"], "Pipeline #77");
    assert_eq!(
        result["url"],
        "https://gitlab.example.com/pay/api/-/pipelines/77"
    );
    let fields = &result["fields"];
    assert_eq!(fields["status"], "failed");
    assert_eq!(fields["sha"], HEAD_120);
    assert_eq!(fields["ref"], "billing-minor-units");
    assert_eq!(fields["failed_jobs"], json!(["lint", "test_proration"]));
    assert_eq!(fields["failed_jobs"], event["fields"]["failed_jobs"]);
}

/// The Reviewer reads the MR and its diff: both at the same head.
#[tokio::test]
async fn the_diff_is_the_newest_version_at_the_mr_head() {
    let started = start().await;
    let mr_ref = "gitlab:mr:pay/api!118";
    let mr = completed(&started, 1, "object", json!({"ref": mr_ref})).await;
    let fields = &mr["result"]["fields"];
    assert_eq!(fields["head_sha"], HEAD_118);
    assert_eq!(fields["pipeline_status"], "running");
    assert!(fields.get("failed_jobs").is_none());
    assert_eq!(fields["approvals"], 1);
    assert_eq!(fields["approved_by"], json!(["dana"]));
    assert_eq!(fields["reviewers"], json!(["zzz"]));

    let diff = completed(&started, 2, "change.diff", json!({"ref": mr_ref})).await;
    assert_eq!(diff["events"], 0);
    let result = &diff["result"];
    assert_eq!(result["head_sha"], HEAD_118);
    assert_eq!(
        result["base_sha"],
        "0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e"
    );
    let files: Vec<(&str, &str, Option<&str>)> = result["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap(),
                f["status"].as_str().unwrap(),
                f["old_path"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        files,
        [
            ("src/client.rs", "modified", None),
            ("src/budget.rs", "added", None),
            ("src/retries.rs", "renamed", Some("src/retry.rs")),
            ("src/flag.rs", "deleted", None),
        ]
    );
    assert!(
        result["files"][0]["diff"]
            .as_str()
            .unwrap()
            .starts_with("--- a/src/client.rs\n+++ b/src/client.rs\n@@")
    );
}

/// `thread` gives the whole MR, any time, with the same ids and words as the scans.
#[tokio::test]
async fn a_thread_is_every_event_of_the_mr() {
    let started = start().await;
    let outcome = completed(
        &started,
        1,
        "thread",
        json!({"ref": "gitlab:note:pay/api!118:902"}),
    )
    .await;
    let events = answered(&started, 1);
    assert_eq!(outcome["events"], events.len());
    let ids: Vec<&str> = events.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "gitlab:mr:pay/api!118",
            "gitlab:note:pay/api!118:901",
            "gitlab:note:pay/api!118:902",
            "gitlab:note:pay/api!118:903",
            "gitlab:note:pay/api!118:904",
            "gitlab:note:pay/api!118:905",
            "gitlab:note:pay/api!118:907",
            "gitlab:note:pay/api!118:908",
            "gitlab:version:pay/api!118:12",
        ]
    );
    assert!(events.iter().all(|e| e.get("scope").is_none()));

    let mut from_scan = scanned(&started, "gitlab:note:pay/api!118:905");
    let mut from_thread = events[5].clone();
    for event in [&mut from_scan, &mut from_thread] {
        let event = event.as_object_mut().unwrap();
        for key in ["scope", "scan_id", "request_id", "observed_at"] {
            event.remove(key);
        }
    }
    assert_eq!(from_thread, from_scan);
}

/// A removed line exists only in the old file, so its remark names the side, line and path there.
/// `change.comment` takes them like this.
#[tokio::test]
async fn a_remark_on_a_removed_line_says_which_side_it_is_on() {
    let started = start().await;
    let (old, new) = ("src/client.rs", "src/http/client.rs");
    for (n, lines, expected) in [
        (1, (Some(7), None), json!([old, 7, "old"])),
        (2, (Some(7), Some(9)), json!([new, 9, null])),
        (3, (None, Some(9)), json!([new, 9, null])),
    ] {
        started.world.lock().unwrap().position = Some(json!({
            "old_path": old, "new_path": new, "old_line": lines.0, "new_line": lines.1
        }));
        let about = json!({"ref": "gitlab:mr:pay/api!118"});
        completed(&started, n, "thread", about).await;
        let events = answered(&started, n);
        let remark = events
            .iter()
            .find(|e| e["id"] == "gitlab:note:pay/api!118:908")
            .unwrap();
        let fields = &remark["fields"];
        assert_eq!(
            json!([fields["path"], fields["line"], fields["side"]]),
            expected
        );
    }
}

#[tokio::test]
async fn search_gives_each_mr_once() {
    let started = start().await;
    let params = json!({"query": " retry ", "scope": null, "limit": 5});
    let outcome = completed(&started, 1, "search", params).await;
    assert_eq!(outcome["events"], 2);
    let events = answered(&started, 1);
    let found: Vec<(&str, &str)> = events
        .iter()
        .map(|e| (e["kind"].as_str().unwrap(), e["id"].as_str().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("change.opened", "gitlab:mr:pay/api!118"),
            ("change.opened", "gitlab:mr:pay/api!121"),
        ]
    );
    assert_eq!(events[1]["fields"]["state"], "merged");

    let calls = started.world.lock().unwrap().calls.clone();
    let searched = calls.iter().find(|c| c.contains("search=")).unwrap();
    for part in [
        "search=retry",
        "in=title%2Cdescription",
        "per_page=5",
        "scope=all",
    ] {
        assert!(searched.split(['?', '&']).any(|q| q == part), "{searched}");
    }
}

#[tokio::test]
async fn params_the_bridge_cannot_read_are_refused() {
    let started = start().await;
    let cases = [
        (
            "object",
            json!({"ref": "gitlab:note:pay/api!118:902"}),
            "params.ref",
        ),
        ("object", json!({"ref": "jira:issue:PAY-7"}), "params.ref"),
        (
            "change.diff",
            json!({"ref": "gitlab:pipeline:pay/api#77"}),
            "params.ref",
        ),
        (
            "thread",
            json!({"ref": "gitlab:mr:pay/..!118"}),
            "params.ref",
        ),
        (
            "search",
            json!({"query": "  ", "scope": null, "limit": 5}),
            "params.query",
        ),
        (
            "search",
            json!({"query": "x", "scope": null, "limit": 500}),
            "params.limit",
        ),
        (
            "search",
            json!({"query": "x", "scope": "project:other/app", "limit": 5}),
            "params.scope",
        ),
    ];
    for (n, (kind, params, path)) in (1..).zip(cases) {
        let (status, body) = ask(&started, n, kind, params.clone()).await;
        assert_eq!(status, 422, "{kind} {params}: {body}");
        assert_eq!(body["error"]["code"], "invalid_params", "{body}");
        assert_eq!(body["error"]["problems"][0]["path"], path, "{body}");
    }
}

#[tokio::test]
async fn gitlab_errors_fail_the_request() {
    let started = start().await;
    let (status, _) = ask(
        &started,
        1,
        "object",
        json!({"ref": "gitlab:mr:pay/api!999"}),
    )
    .await;
    assert_eq!(status, 202);
    let missing = outcome(&started, 1).await;
    assert_eq!(missing["status"], "failed");
    assert_eq!(missing["error"]["code"], "not_found");

    started.world.lock().unwrap().fail = Some(("/merge_requests/118", 429));
    let (status, _) = ask(
        &started,
        2,
        "change.diff",
        json!({"ref": "gitlab:mr:pay/api!118"}),
    )
    .await;
    assert_eq!(status, 202);
    let limited = outcome(&started, 2).await;
    assert_eq!(limited["status"], "failed");
    assert_eq!(limited["error"]["code"], "rate_limited");
}

#[tokio::test]
async fn truncated_versions_in_thread_emit_no_push_events_and_log_problem() {
    let started = start().await;
    started.world.lock().unwrap().truncate_versions = true;

    let outcome = completed(
        &started,
        1,
        "thread",
        json!({"ref": "gitlab:mr:pay/api!118"}),
    )
    .await;
    let events = answered(&started, 1);
    assert_eq!(outcome["events"], events.len());
    assert!(
        events.iter().all(|e| e["kind"] != "change.updated"),
        "truncated versions must not emit change.updated push events: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|e| !e["id"].as_str().unwrap().starts_with("gitlab:version:")),
        "truncated versions must not emit version events: {events:?}"
    );
    // MR and discussion events are still returned.
    assert!(
        events.iter().any(|e| e["id"] == "gitlab:mr:pay/api!118"),
        "{events:?}"
    );

    let warnings = started.lines.at(Level::Warn);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("gitlab:mr:pay/api!118 has more pushes than one answer holds")),
        "expected versions truncation warning, got: {warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .all(|w| !w.contains("has more threads than one answer holds")),
        "unexpected discussions truncation warning: {warnings:?}"
    );
}
