//! Requests, through the SDK, against the fake Jira.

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

/// `object` gives the issue as it is now, with the fields the scan's events carry.
#[tokio::test]
async fn an_object_agrees_with_the_scanned_events() {
    let started = start().await;
    let event = scanned(&started, "jira:comment:PAY-42:10288");

    let issue = completed(&started, 1, "object", json!({"ref": "jira:issue:PAY-42"})).await;
    assert_eq!(issue["events"], 0);
    let result = &issue["result"];
    assert_eq!(result["ref"], "jira:issue:PAY-42");
    assert_eq!(result["title"], "PAY-42 Refund rounding");
    assert_eq!(result["url"], format!("{}/browse/PAY-42", started.jira));
    assert_eq!(result["text"], "Partial refunds round half up.");
    assert_eq!(result["text_format"], "plain");
    let fields = &result["fields"];
    assert_eq!(fields["status"], "In Progress");
    assert_eq!(fields["assignee"], ZED);
    assert_eq!(fields["assignee_name"], "Zed Ward");
    assert_eq!(fields["labels"], json!(["refunds"]));
    assert_eq!(fields, &event["fields"]);

    let other = completed(&started, 2, "object", json!({"ref": "jira:issue:CHK-311"})).await;
    let result = &other["result"];
    assert_eq!(
        result["title"],
        "CHK-311 3DS challenge times out under load"
    );
    assert!(result.get("text").is_none());
    assert_eq!(result["fields"]["status"], "In Review");
    assert_eq!(result["fields"]["assignee"], PRIYA);

    let calls = started.world.lock().unwrap().calls.clone();
    let read = calls
        .iter()
        .find(|c| c.starts_with("GET /rest/api/3/issue/PAY-42?"))
        .unwrap();
    let fields = param(read.split_once('?').unwrap().1, "fields").unwrap();
    assert!(fields.starts_with("summary,status,"), "{fields}");
}

/// `thread` gives the whole issue, any time, with the same ids and words as the scans.
#[tokio::test]
async fn a_thread_is_every_event_of_the_issue() {
    let started = start().await;
    let before = started.world.lock().unwrap().calls.len();
    let ref_ = "jira:comment:PAY-42:10260";
    let outcome = completed(&started, 1, "thread", json!({"ref": ref_})).await;
    let events = answered(&started, 1);
    assert_eq!(outcome["events"], events.len());
    // The creation, its assignee, 150 old edits, the two edits and three comments.
    assert_eq!(events.len(), 157);
    let ids: Vec<&str> = events.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(ids[0], "jira:issue:PAY-42");
    let expected_old: Vec<String> = (0..150)
        .map(|i| format!("jira:changelog:PAY-42:{}", 30_000 + i))
        .collect();
    assert_eq!(ids[1..151], expected_old);
    assert_eq!(
        ids[151..],
        [
            "jira:changelog:PAY-42:40230",
            "jira:changelog:PAY-42:40240",
            "jira:assignment:PAY-42:created",
            "jira:comment:PAY-42:10231",
            "jira:comment:PAY-42:10260",
            "jira:comment:PAY-42:10288",
        ]
    );
    assert!(events.iter().all(|e| e.get("scope").is_none()));

    let mut from_scan = scanned(&started, "jira:comment:PAY-42:10288");
    let mut from_thread = events[156].clone();
    for event in [&mut from_scan, &mut from_thread] {
        let event = event.as_object_mut().unwrap();
        for key in ["scope", "scan_id", "request_id", "observed_at"] {
            event.remove(key);
        }
    }
    assert_eq!(from_thread, from_scan);

    // The thread reads the whole changelog: the first page, then back from the last one,
    // reusing page 0 instead of re-fetching startAt=0.
    let calls = started.world.lock().unwrap().calls.clone();
    let pages: Vec<(String, String)> = calls[before..]
        .iter()
        .filter(|c| c.contains("/issue/PAY-42/changelog?"))
        .map(|c| {
            let query = c.split_once('?').unwrap().1;
            (
                param(query, "startAt").unwrap(),
                param(query, "maxResults").unwrap(),
            )
        })
        .collect();
    assert_eq!(pages, pairs(&[("0", "100"), ("52", "100")]));
}

#[tokio::test]
async fn a_thread_of_a_reassigned_issue_keeps_its_first_assignee() {
    let started = start().await;
    completed(&started, 1, "thread", json!({"ref": "jira:issue:CHK-311"})).await;
    let found: Vec<(String, String)> = answered(&started, 1)
        .iter()
        .map(|e| {
            (
                e["kind"].as_str().unwrap().to_owned(),
                e["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        found,
        pairs(&[
            ("ticket.created", "jira:issue:CHK-311"),
            ("ticket.transitioned", "jira:changelog:CHK-311:40280"),
            ("ticket.assigned", "jira:changelog:CHK-311:40280:assigned"),
            ("ticket.mentioned", "jira:changelog:CHK-311:40281"),
            ("ticket.assigned", "jira:assignment:CHK-311:created"),
        ])
    );
}

#[tokio::test]
async fn search_gives_each_issue_as_its_creation() {
    let started = start().await;
    let params = json!({"query": " refund (rounding) ", "scope": null, "limit": 5});
    let outcome = completed(&started, 1, "search", params).await;
    assert_eq!(outcome["events"], 2);
    let events = answered(&started, 1);
    let found: Vec<(&str, &str, &str)> = events
        .iter()
        .map(|e| {
            (
                e["kind"].as_str().unwrap(),
                e["id"].as_str().unwrap(),
                e["occurred_at"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                "ticket.created",
                "jira:issue:PAY-57",
                "2026-12-15T09:56:00Z"
            ),
            (
                "ticket.created",
                "jira:issue:PAY-42",
                "2026-12-10T08:00:00Z"
            ),
        ]
    );
    assert_eq!(events[1]["fields"]["status"], "In Progress");

    let params = json!({"query": "refund", "scope": "assigned", "limit": 100});
    completed(&started, 2, "search", params).await;

    let calls = started.world.lock().unwrap().calls.clone();
    let searches: Vec<String> = calls
        .iter()
        .filter(|c| c.contains("/search/jql?"))
        .map(|c| c.split_once('?').unwrap().1.to_owned())
        .filter(|q| param(q, "jql").unwrap().contains("text ~"))
        .collect();
    assert_eq!(searches.len(), 2, "{calls:?}");
    assert_eq!(
        param(&searches[0], "jql").unwrap(),
        "text ~ \"refund rounding\" ORDER BY updated DESC"
    );
    assert_eq!(param(&searches[0], "maxResults").unwrap(), "5");
    assert_eq!(
        param(&searches[1], "jql").unwrap(),
        "assignee = currentUser() AND text ~ \"refund\" ORDER BY updated DESC"
    );
    assert_eq!(param(&searches[1], "maxResults").unwrap(), "100");
}

#[tokio::test]
async fn params_the_bridge_cannot_read_are_refused() {
    let started = start().await;
    let cases = [
        (
            "object",
            json!({"ref": "jira:comment:PAY-42:10260"}),
            "params.ref",
        ),
        (
            "object",
            json!({"ref": "gitlab:mr:pay/api!1"}),
            "params.ref",
        ),
        ("thread", json!({"ref": "jira:issue:pay-42"}), "params.ref"),
        (
            "thread",
            json!({"ref": "jira:issue:PAY-42/comment"}),
            "params.ref",
        ),
        (
            "search",
            json!({"query": "  ", "scope": null, "limit": 5}),
            "params.query",
        ),
        (
            "search",
            json!({"query": "\"*\" ()", "scope": null, "limit": 5}),
            "params.query",
        ),
        (
            "search",
            json!({"query": "x", "scope": null, "limit": 500}),
            "params.limit",
        ),
        (
            "search",
            json!({"query": "x", "scope": "project:OPS", "limit": 5}),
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
async fn jira_errors_fail_the_request() {
    let started = start().await;
    let (status, _) = ask(&started, 1, "object", json!({"ref": "jira:issue:PAY-99"})).await;
    assert_eq!(status, 202);
    let missing = outcome(&started, 1).await;
    assert_eq!(missing["status"], "failed");
    assert_eq!(missing["error"]["code"], "not_found");

    started.world.lock().unwrap().fail = Some(("/issue/PAY-42", 429));
    let (status, _) = ask(&started, 2, "thread", json!({"ref": "jira:issue:PAY-42"})).await;
    assert_eq!(status, 202);
    let limited = outcome(&started, 2).await;
    assert_eq!(limited["status"], "failed");
    assert_eq!(limited["error"]["code"], "rate_limited");
}
