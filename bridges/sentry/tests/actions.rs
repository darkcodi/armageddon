//! Actions, through the SDK, against the fake Sentry: comments, statuses and assignments.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use serde_json::{Value, json};

const ISSUES: &str = "/api/0/organizations/acme/issues";

fn key(n: u32) -> String {
    format!("act_01JFAX3K6Q0W8M9V2B7N4C5D{n:02}")
}

fn action(n: u32, kind: &str, payload: Value, preconditions: Value) -> Value {
    json!({
        "idempotency_key": key(n), "kind": kind, "payload": payload,
        "preconditions": preconditions, "deadline": LATER
    })
}

/// Sends the action, and gives its outcome.
async fn act(started: &Started, n: u32, kind: &str, payload: Value, pre: Value) -> Value {
    let (status, body) = started
        .post("/v1/actions", &action(n, kind, payload, pre))
        .await;
    assert_eq!(status, 202, "{body}");
    started.outcome(&key(n)).await
}

fn writes(started: &Started) -> Vec<(String, String, Value)> {
    started.world.lock().unwrap().writes.clone()
}

fn write(method: &str, path: &str, body: Value) -> (String, String, Value) {
    (method.to_owned(), format!("{ISSUES}{path}"), body)
}

fn unresolved() -> Value {
    json!({"exists": true, "ticket_status": "unresolved"})
}

fn message(outcome: &Value) -> &str {
    outcome["error"]["message"].as_str().unwrap()
}

#[tokio::test]
async fn a_comment_is_written_once_exactly_as_sent() {
    let started = start().await;
    let text = "Fixed in pay/api!123.\nPlease check.\n\n  - the `amount` test";
    let payload = json!({"ticket": "sentry:issue:4002", "text": text, "text_format": "markdown"});
    let outcome = act(&started, 1, "ticket.comment", payload.clone(), unresolved()).await;
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    assert_eq!(
        outcome["receipt"],
        json!({
            "external_id": "9501",
            "ref": "sentry:comment:4002:9501",
            "url": "https://acme.sentry.io/issues/4002/activity/"
        })
    );
    assert_eq!(
        writes(&started),
        [write("POST", "/4002/comments/", json!({"text": text}))]
    );

    // The same key again does nothing more.
    let again = action(1, "ticket.comment", payload, unresolved());
    let (status, _) = started.post("/v1/actions", &again).await;
    assert!((200..300).contains(&status), "{status}");
    assert_eq!(writes(&started).len(), 1);
}

#[tokio::test]
async fn a_status_is_set_as_sentry_buttons_set_it() {
    let started = start().await;
    let to = |issue: &str, status: &str, comment: Value| json!({"ticket": format!("sentry:issue:{issue}"), "to_status": status, "comment": comment});
    let resolved = act(
        &started,
        1,
        "ticket.transition",
        to("4002", "Resolved", Value::Null),
        json!({"exists": true, "ticket_status": "Unresolved"}),
    )
    .await;
    assert_eq!(resolved["status"], "succeeded", "{resolved}");
    assert_eq!(
        resolved["receipt"],
        json!({"ref": "sentry:issue:4002", "url": "https://acme.sentry.io/issues/4002/"})
    );

    let note = "Noise from the load test.";
    let archived = act(
        &started,
        2,
        "ticket.transition",
        to("4001", "archived", json!(note)),
        json!({}),
    )
    .await;
    assert_eq!(archived["status"], "succeeded", "{archived}");

    let reopened = act(
        &started,
        3,
        "ticket.transition",
        to("4004", "unresolved", Value::Null),
        json!({"ticket_status": "resolved"}),
    )
    .await;
    assert_eq!(reopened["status"], "succeeded", "{reopened}");

    let next = to("4002", "resolved_in_next_release", Value::Null);
    let later = act(&started, 4, "ticket.transition", next, json!({})).await;
    assert_eq!(later["status"], "succeeded", "{later}");

    let archive = json!({
        "status": "ignored", "substatus": "archived_until_escalating", "statusDetails": {}
    });
    assert_eq!(
        writes(&started),
        [
            write("PUT", "/4002/", json!({"status": "resolved"})),
            write("PUT", "/4001/", archive),
            write("POST", "/4001/comments/", json!({"text": note})),
            write("PUT", "/4004/", json!({"status": "unresolved"})),
            write("PUT", "/4002/", json!({"status": "resolvedInNextRelease"})),
        ]
    );
}

#[tokio::test]
async fn a_status_the_issue_has_already_is_a_conflict() {
    let started = start().await;
    let cases = [
        ("4004", "resolved", "WEB-7 is already resolved"),
        (
            "4004",
            "Resolved In Next Release",
            "WEB-7 is already resolved",
        ),
        (
            "4001",
            "unresolved",
            "PAYMENTS-API-1A is already unresolved",
        ),
    ];
    for (n, (issue, status, expected)) in (1..).zip(cases) {
        let payload = json!({"ticket": format!("sentry:issue:{issue}"), "to_status": status});
        let outcome = act(&started, n, "ticket.transition", payload, json!({})).await;
        assert_eq!(outcome["status"], "failed", "{outcome}");
        assert_eq!(outcome["error"]["code"], "conflict");
        assert_eq!(outcome["error"]["retryable"], false);
        assert_eq!(message(&outcome), expected);
    }
    assert!(writes(&started).is_empty());
}

/// Sentry sets a status and adds a comment in two writes.
#[tokio::test]
async fn a_failed_comment_after_a_new_status_is_unknown() {
    let started = start().await;
    started.world.lock().unwrap().fail = Some(("/4001/comments/", 403));
    let payload = json!({
        "ticket": "sentry:issue:4001", "to_status": "resolved", "comment": "Fixed in api@1.4.3."
    });
    let outcome = act(&started, 1, "ticket.transition", payload, unresolved()).await;
    assert_eq!(outcome["status"], "unknown", "{outcome}");
    let message = message(&outcome);
    assert!(
        message.contains("set PAYMENTS-API-1A to resolved, but the comment failed"),
        "{message}"
    );
    assert_eq!(
        writes(&started),
        [write("PUT", "/4001/", json!({"status": "resolved"}))]
    );
}

#[tokio::test]
async fn an_assignment_goes_to_me_a_user_or_a_team() {
    let started = start().await;
    let to = |who: &str| json!({"ticket": "sentry:issue:4001", "assignee": who});
    for (n, who) in (1..).zip(["me", "sentry:user:19", "sentry:team:7"]) {
        let outcome = act(&started, n, "ticket.assign", to(who), unresolved()).await;
        assert_eq!(outcome["status"], "succeeded", "{who}: {outcome}");
        assert_eq!(outcome["receipt"]["ref"], "sentry:issue:4001");
    }
    assert_eq!(
        writes(&started),
        [
            write("PUT", "/4001/", json!({"assignedTo": "user:42"})),
            write("PUT", "/4001/", json!({"assignedTo": "user:19"})),
            write("PUT", "/4001/", json!({"assignedTo": "team:7"})),
        ]
    );

    let stranger = act(
        &started,
        4,
        "ticket.assign",
        to("sentry:user:99"),
        json!({}),
    )
    .await;
    assert_eq!(stranger["status"], "failed", "{stranger}");
    assert_eq!(stranger["error"]["retryable"], false);
    assert_eq!(
        message(&stranger),
        "Sentry refused the write: assignedTo: Cannot assign to non-team member"
    );
}

#[tokio::test]
async fn a_failed_precondition_writes_nothing() {
    let started = start().await;
    let payload = json!({"ticket": "sentry:issue:4002", "text": "Ready for review."});
    let resolved = json!({"exists": true, "ticket_status": "resolved"});
    let moved = act(&started, 1, "ticket.comment", payload, resolved).await;
    assert_eq!(moved["status"], "rejected");
    assert_eq!(moved["error"]["code"], "precondition_failed");
    assert_eq!(moved["error"]["field"], "preconditions.ticket_status");
    assert_eq!(moved["error"]["found"], "unresolved");

    let archived = json!({"ticket_status": "archived"});
    let reopen = json!({"ticket": "sentry:issue:4004", "to_status": "unresolved"});
    let not_archived = act(&started, 2, "ticket.transition", reopen, archived).await;
    assert_eq!(not_archived["status"], "rejected");
    assert_eq!(not_archived["error"]["found"], "resolved");

    let gone = act(
        &started,
        3,
        "ticket.assign",
        json!({"ticket": "sentry:issue:4999", "assignee": "me"}),
        unresolved(),
    )
    .await;
    assert_eq!(gone["status"], "rejected");
    assert_eq!(gone["error"]["field"], "preconditions.exists");
    assert!(writes(&started).is_empty());
}

#[tokio::test]
async fn exists_false_and_non_bool_exists_are_rejected_without_writing() {
    let started = start().await;
    let payload = json!({"ticket": "sentry:issue:4002", "text": "Should not be written."});

    let existing = act(
        &started,
        1,
        "ticket.comment",
        payload.clone(),
        json!({"exists": false}),
    )
    .await;
    assert_eq!(existing["status"], "rejected", "{existing}");
    assert_eq!(
        existing["error"]["code"], "precondition_failed",
        "{existing}"
    );
    assert_eq!(
        existing["error"]["field"], "preconditions.exists",
        "{existing}"
    );
    assert_eq!(existing["error"]["found"], "true", "{existing}");

    let invalid = act(
        &started,
        2,
        "ticket.comment",
        payload,
        json!({"exists": "yes"}),
    )
    .await;
    assert_eq!(invalid["status"], "rejected", "{invalid}");
    assert_eq!(invalid["error"]["code"], "invalid_payload", "{invalid}");
    assert!(writes(&started).is_empty());
}

#[tokio::test]
async fn a_refused_write_fails_and_a_lost_answer_is_unknown() {
    let started = start().await;
    let payload = json!({"ticket": "sentry:issue:4002", "text": "LGTM"});
    started.world.lock().unwrap().fail = Some(("/4002/comments/", 403));
    let refused = act(&started, 1, "ticket.comment", payload.clone(), json!({})).await;
    assert_eq!(refused["status"], "failed");
    assert_eq!(refused["error"]["retryable"], false);
    assert!(message(&refused).contains("event:write"), "{refused}");

    started.world.lock().unwrap().fail = Some(("/4002/comments/", 502));
    let lost = act(&started, 2, "ticket.comment", payload.clone(), json!({})).await;
    assert_eq!(lost["status"], "unknown", "{lost}");

    started.world.lock().unwrap().fail = None;
    let first = act(&started, 3, "ticket.comment", payload.clone(), json!({})).await;
    assert_eq!(first["status"], "succeeded", "{first}");
    let twice = act(&started, 4, "ticket.comment", payload, json!({})).await;
    assert_eq!(twice["status"], "failed", "{twice}");
    assert_eq!(
        message(&twice),
        "Sentry refused the write: You have already posted that comment."
    );
}

#[tokio::test]
async fn payloads_the_bridge_cannot_do_are_refused() {
    let started = start().await;
    let issue = "sentry:issue:4002";
    let cases = [
        (
            "ticket.comment",
            json!({"ticket": issue, "text": "  \n"}),
            "payload.text",
        ),
        (
            "ticket.comment",
            json!({"ticket": "sentry:comment:4002:9005", "text": "x"}),
            "payload.ticket",
        ),
        (
            "ticket.transition",
            json!({"ticket": issue, "to_status": "Done"}),
            "payload.to_status",
        ),
        (
            "ticket.transition",
            json!({"ticket": issue, "to_status": "resolved", "comment": " "}),
            "payload.comment",
        ),
        (
            "ticket.assign",
            json!({"ticket": issue, "assignee": "gitlab:user:42"}),
            "payload.assignee",
        ),
        (
            "ticket.assign",
            json!({"ticket": issue, "assignee": "sentry:project:101"}),
            "payload.assignee",
        ),
    ];
    for (n, (kind, payload, path)) in (1..).zip(cases) {
        let body = action(n, kind, payload.clone(), json!({}));
        let (status, error) = started.post("/v1/actions", &body).await;
        assert_eq!(status, 422, "{kind}: {error}");
        assert_eq!(error["error"]["code"], "invalid_payload", "{error}");
        assert_eq!(error["error"]["problems"][0]["path"], path, "{error}");
    }

    let unchecked = action(
        9,
        "ticket.comment",
        json!({"ticket": issue, "text": "x"}),
        json!({"not_replied_since": "2026-12-15T09:00:00Z"}),
    );
    let (status, error) = started.post("/v1/actions", &unchecked).await;
    assert_eq!(status, 422);
    assert_eq!(
        error["error"]["code"], "unsupported_precondition",
        "{error}"
    );
    assert!(writes(&started).is_empty());
}
