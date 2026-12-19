//! Requests, through the SDK, against the fake Sentry: what the Coder reads to fix an issue.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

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

/// The Coder starts from an event of the issue and reads it with `object`: the stack trace to
/// fix, and fields that agree with the event.
#[tokio::test]
async fn object_gives_the_issue_and_its_stack_trace() {
    let started = start().await;
    let event = scanned(&started, "sentry:comment:4002:9005");

    let issue = completed(&started, 1, "object", json!({"ref": event["subject"]})).await;
    assert_eq!(issue["events"], 0);
    let result = &issue["result"];
    assert_eq!(result["ref"], "sentry:issue:4002");
    assert_eq!(result["title"], "KeyError: 'amount'");
    assert_eq!(result["url"], "https://acme.sentry.io/issues/4002/");
    assert_eq!(result["text_format"], "markdown");
    assert_eq!(
        result["text"],
        "**ValueError**: bad payload\n\n\
         **KeyError**: 'amount'\n\n```\n\
         payments/billing.py:42 in charge\n    amount = payload['amount']\n```"
    );
    let fields = &result["fields"];
    for (key, value) in [
        ("first_release", "api@1.2.0"),
        ("last_release", "api@1.4.2"),
        ("environment", "production"),
        ("release", "api@1.4.2"),
        ("latest_event_id", "e2c1f0d4a9b84c4e8f0a1b2c3d4e5f60"),
        ("latest_event_at", "2026-12-15T09:57:00Z"),
    ] {
        assert_eq!(fields[key], value, "{key}");
    }
    for key in [
        "alert_name",
        "severity",
        "count",
        "status",
        "substatus",
        "level",
        "priority",
        "culprit",
        "short_id",
        "project",
        "user_count",
        "first_seen",
        "last_seen",
        "assignee",
    ] {
        assert!(fields.get(key).is_some(), "{key}");
        assert_eq!(fields[key], event["fields"][key], "{key}");
    }
    let all = result.to_string();
    for private in ["4242", "payer@", "zed@example.com", "api.example.com"] {
        assert!(!all.contains(private), "{private} in {all}");
    }
}

#[tokio::test]
async fn an_issue_without_events_is_still_read() {
    let started = start().await;
    let issue = completed(&started, 1, "object", json!({"ref": "sentry:issue:4001"})).await;
    let result = &issue["result"];
    assert_eq!(result["title"], "TimeoutError: read timed out");
    assert!(result.get("text").is_none(), "{result}");
    assert_eq!(result["fields"]["status"], "unresolved");
    assert!(result["fields"].get("latest_event_id").is_none());
}

#[tokio::test]
async fn a_thread_is_every_event_of_the_issue() {
    let started = start().await;
    let outcome = completed(
        &started,
        1,
        "thread",
        json!({"ref": "sentry:comment:4002:9005"}),
    )
    .await;
    let events = answered(&started, 1);
    assert_eq!(outcome["events"], events.len());
    let ids: Vec<(&str, &str)> = events
        .iter()
        .map(|e| (e["kind"].as_str().unwrap(), e["id"].as_str().unwrap()))
        .collect();
    assert_eq!(
        ids,
        [
            ("alert.fired", "sentry:issue:4002"),
            ("ticket.commented", "sentry:comment:4002:9001"),
            ("alert.resolved", "sentry:activity:4002:9002"),
            ("ticket.assigned", "sentry:activity:4002:9003"),
            ("alert.fired", "sentry:activity:4002:9004"),
            ("ticket.commented", "sentry:comment:4002:9005"),
        ]
    );
    assert!(events.iter().all(|e| e.get("scope").is_none()));

    let mut from_scan = scanned(&started, "sentry:comment:4002:9005");
    let mut from_thread = events[5].clone();
    for event in [&mut from_scan, &mut from_thread] {
        let event = event.as_object_mut().unwrap();
        for key in ["scope", "scan_id", "request_id", "observed_at"] {
            event.remove(key);
        }
    }
    assert_eq!(from_thread, from_scan);
}

#[tokio::test]
async fn search_takes_sentry_syntax_and_the_scope() {
    let started = start().await;
    let params = json!({"query": " TimeoutError ", "scope": null, "limit": 5});
    let outcome = completed(&started, 1, "search", params).await;
    assert_eq!(outcome["events"], 1);
    let found = answered(&started, 1);
    assert_eq!(found[0]["kind"], "alert.fired");
    assert_eq!(found[0]["id"], "sentry:issue:4001");
    assert_eq!(found[0]["fields"]["reason"], "new");

    let params = json!({"query": "KeyError", "scope": "assigned", "limit": null});
    let outcome = completed(&started, 2, "search", params).await;
    assert_eq!(outcome["events"], 1);
    let found = answered(&started, 2);
    assert_eq!(found[0]["id"], "sentry:issue:4002");
    assert_eq!(found[0]["occurred_at"], "2026-11-01T08:00:00Z");

    let calls = calls(&started.world);
    let searched: Vec<&String> = calls
        .iter()
        .filter(|c| c.contains("query=TimeoutError") || c.contains("] KeyError"))
        .collect();
    assert_eq!(searched.len(), 2, "{calls:?}");
    for (call, limit) in searched.iter().zip(["limit=5", "limit=50"]) {
        for part in ["sort=date", "statsPeriod=90d", limit] {
            assert!(call.split(['?', '&']).any(|q| q == part), "{part}: {call}");
        }
    }
    let every = searched[0].split(['?', '&']).any(|q| q == "project=-1");
    assert!(every, "{}", searched[0]);
    assert!(!searched[1].contains("project="), "{}", searched[1]);
}

#[tokio::test]
async fn params_the_bridge_cannot_read_are_refused() {
    let started = start().await;
    let cases = [
        (
            "object",
            json!({"ref": "sentry:comment:4002:9005"}),
            "params.ref",
        ),
        ("object", json!({"ref": "jira:issue:PAY-7"}), "params.ref"),
        (
            "object",
            json!({"ref": "sentry:issue:PAYMENTS-API-0F"}),
            "params.ref",
        ),
        (
            "thread",
            json!({"ref": "sentry:issue:../4002"}),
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
            json!({"query": "x", "scope": "project:web", "limit": 5}),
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
async fn sentry_errors_fail_the_request() {
    let started = start().await;
    let (status, _) = ask(&started, 1, "object", json!({"ref": "sentry:issue:4999"})).await;
    assert_eq!(status, 202);
    let missing = outcome(&started, 1).await;
    assert_eq!(missing["status"], "failed");
    assert_eq!(missing["error"]["code"], "not_found");

    started.world.lock().unwrap().fail = Some(("/issues/4002/", 429));
    let (status, _) = ask(&started, 2, "thread", json!({"ref": "sentry:issue:4002"})).await;
    assert_eq!(status, 202);
    let limited = outcome(&started, 2).await;
    assert_eq!(limited["status"], "failed");
    assert_eq!(limited["error"]["code"], "rate_limited");
}

#[tokio::test]
async fn a_server_error_on_latest_event_fails_the_object_request() {
    let started = start().await;
    started.world.lock().unwrap().fail = Some(("/events/latest/", 500));

    let (status, _) = ask(&started, 1, "object", json!({"ref": "sentry:issue:4002"})).await;
    assert_eq!(status, 202);
    let failed = outcome(&started, 1).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["error"]["code"], "upstream_error", "{failed}");
}
