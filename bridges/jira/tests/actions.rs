//! Actions, through the SDK, against the fake Jira: comments, moves and assignments.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use serde_json::{Value, json};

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
    (method.to_owned(), path.to_owned(), body)
}

fn in_progress() -> Value {
    json!({"exists": true, "ticket_status": "In Progress"})
}

#[tokio::test]
async fn a_comment_is_written_once_exactly_as_sent() {
    let started = start().await;
    let text = "Fixed in pay/api!123.\nPlease check.\n\n  - the rounding test";
    let payload = json!({"ticket": "jira:issue:PAY-42", "text": text, "text_format": "plain"});
    let outcome = act(
        &started,
        1,
        "ticket.comment",
        payload.clone(),
        in_progress(),
    )
    .await;
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    assert_eq!(
        outcome["receipt"],
        json!({
            "external_id": "10400",
            "ref": "jira:comment:PAY-42:10400",
            "url": format!("{}/browse/PAY-42?focusedCommentId=10400", started.jira)
        })
    );
    let written = writes(&started);
    assert_eq!(written.len(), 1);
    let (method, path, body) = &written[0];
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("POST", "/rest/api/3/issue/PAY-42/comment")
    );
    assert_eq!(jira_bridge::adf::plain(&body["body"]).text, text);
    assert_eq!(
        body["body"]["content"][0]["content"][1]["type"],
        "hardBreak"
    );

    // The same key again does nothing more.
    let again = action(1, "ticket.comment", payload, in_progress());
    let (status, _) = started.post("/v1/actions", &again).await;
    assert!((200..300).contains(&status), "{status}");
    assert_eq!(writes(&started).len(), 1);
}

#[tokio::test]
async fn a_move_goes_by_the_status_it_leads_to() {
    let started = start().await;
    let review = json!({"ticket": "jira:issue:PAY-42", "to_status": "In Review", "comment": null});
    let moved = act(&started, 1, "ticket.transition", review, in_progress()).await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(
        moved["receipt"],
        json!({
            "ref": "jira:issue:PAY-42",
            "url": format!("{}/browse/PAY-42", started.jira)
        })
    );

    let done = json!({"ticket": "jira:issue:PAY-42", "to_status": "done", "comment": "Shipped."});
    let closed = act(&started, 2, "ticket.transition", done, json!({})).await;
    assert_eq!(closed["status"], "succeeded", "{closed}");

    let written = writes(&started);
    let path = "/rest/api/3/issue/PAY-42/transitions";
    assert_eq!(
        written[0],
        write("POST", path, json!({"transition": {"id": "21"}}))
    );
    let (_, _, body) = &written[1];
    assert_eq!(body["transition"], json!({"id": "31"}));
    let comment = &body["update"]["comment"][0]["add"]["body"];
    assert_eq!(jira_bridge::adf::plain(comment).text, "Shipped.");
    assert_eq!(written.len(), 2);
}

/// Jira answers 204 to a comment on a move with no screen, and drops the comment.
#[tokio::test]
async fn a_comment_on_a_move_with_no_screen_is_refused() {
    let started = start().await;
    let payload = json!({
        "ticket": "jira:issue:PAY-42", "to_status": "In Review", "comment": "Fix in pay/api!123."
    });
    let outcome = act(&started, 1, "ticket.transition", payload, in_progress()).await;
    assert_eq!(outcome["status"], "rejected", "{outcome}");
    assert_eq!(outcome["error"]["code"], "invalid_payload");
    assert_eq!(outcome["error"]["field"], "payload.comment");
    assert!(writes(&started).is_empty());
}

#[tokio::test]
async fn a_move_jira_does_not_offer_fails_and_writes_nothing() {
    let started = start().await;
    let cases = [
        ("CHK-311", "Done", "It can move to: nothing"),
        (
            "PAY-57",
            "Done",
            "several moves lead to Done: Won't do, Finish",
        ),
        ("PAY-42", "In Progress", "PAY-42 is already in In Progress"),
        (
            "PAY-42",
            "In Code Review",
            "It can move to: In Review, Done, To Do",
        ),
    ];
    for (n, (issue, to, says)) in (1..).zip(cases) {
        let payload = json!({"ticket": format!("jira:issue:{issue}"), "to_status": to});
        let outcome = act(&started, n, "ticket.transition", payload, json!({})).await;
        assert_eq!(outcome["status"], "failed", "{outcome}");
        assert_eq!(outcome["error"]["code"], "conflict");
        assert_eq!(outcome["error"]["retryable"], false);
        let message = outcome["error"]["message"].as_str().unwrap();
        assert!(message.contains(says), "{message}");
    }
    assert!(writes(&started).is_empty());
}

#[tokio::test]
async fn an_assignment_goes_to_me_or_to_a_user() {
    let started = start().await;
    let to = |who: &str| json!({"ticket": "jira:issue:PAY-57", "assignee": who});
    let pre = json!({"exists": true, "ticket_status": "To Do"});
    let me = act(&started, 1, "ticket.assign", to("me"), pre.clone()).await;
    assert_eq!(me["status"], "succeeded", "{me}");
    assert_eq!(me["receipt"]["ref"], "jira:issue:PAY-57");
    let dana = act(
        &started,
        2,
        "ticket.assign",
        to("jira:user:557058:dana"),
        pre,
    )
    .await;
    assert_eq!(dana["status"], "succeeded", "{dana}");
    let path = "/rest/api/3/issue/PAY-57/assignee";
    assert_eq!(
        writes(&started),
        [
            write("PUT", path, json!({"accountId": ZED})),
            write("PUT", path, json!({"accountId": DANA})),
        ]
    );

    let nobody = act(
        &started,
        3,
        "ticket.assign",
        to("jira:user:557058:nobody"),
        json!({}),
    )
    .await;
    assert_eq!(nobody["status"], "failed", "{nobody}");
    assert_eq!(nobody["error"]["retryable"], false);
    let message = nobody["error"]["message"].as_str().unwrap();
    assert!(message.contains("cannot be assigned issues"), "{message}");
}

#[tokio::test]
async fn a_failed_precondition_writes_nothing() {
    let started = start().await;
    let payload = json!({"ticket": "jira:issue:PAY-42", "text": "Ready for review."});
    let to_do = json!({"exists": true, "ticket_status": "To Do"});
    let moved = act(&started, 1, "ticket.comment", payload, to_do).await;
    assert_eq!(moved["status"], "rejected");
    assert_eq!(moved["error"]["code"], "precondition_failed");
    assert_eq!(moved["error"]["field"], "preconditions.ticket_status");
    assert_eq!(moved["error"]["found"], "In Progress");

    let gone = act(
        &started,
        2,
        "ticket.assign",
        json!({"ticket": "jira:issue:PAY-99", "assignee": "me"}),
        in_progress(),
    )
    .await;
    assert_eq!(gone["status"], "rejected");
    assert_eq!(gone["error"]["field"], "preconditions.exists");

    let exists_false = act(
        &started,
        3,
        "ticket.comment",
        json!({"ticket": "jira:issue:PAY-42", "text": "Should not write."}),
        json!({"exists": false}),
    )
    .await;
    assert_eq!(exists_false["status"], "rejected", "{exists_false}");
    assert_eq!(exists_false["error"]["code"], "precondition_failed");
    assert_eq!(exists_false["error"]["field"], "preconditions.exists");
    assert_eq!(exists_false["error"]["found"], "true");

    let invalid_exists = act(
        &started,
        4,
        "ticket.comment",
        json!({"ticket": "jira:issue:PAY-42", "text": "Should not write."}),
        json!({"exists": "yes"}),
    )
    .await;
    assert_eq!(invalid_exists["status"], "rejected", "{invalid_exists}");
    assert_eq!(invalid_exists["error"]["code"], "invalid_payload");
    assert_eq!(invalid_exists["error"]["field"], "preconditions.exists");

    let prefixed_wrong_status = act(
        &started,
        5,
        "ticket.comment",
        json!({"ticket": "jira:issue:PAY-42", "text": "Should not write."}),
        json!({
            "jira.exists": {"ticket": "jira:issue:PAY-42", "exists": true},
            "jira.ticket_status": {"ticket": "jira:issue:PAY-42", "status": "Done"}
        }),
    )
    .await;
    assert_eq!(
        prefixed_wrong_status["status"], "rejected",
        "{prefixed_wrong_status}"
    );
    assert_eq!(
        prefixed_wrong_status["error"]["code"],
        "precondition_failed"
    );
    assert_eq!(
        prefixed_wrong_status["error"]["field"],
        "preconditions.jira.ticket_status"
    );
    assert_eq!(prefixed_wrong_status["error"]["found"], "In Progress");

    let prefixed_missing = act(
        &started,
        6,
        "ticket.assign",
        json!({"ticket": "jira:issue:PAY-99", "assignee": "me"}),
        json!({"jira.exists": {"ticket": "jira:issue:PAY-99", "exists": true}}),
    )
    .await;
    assert_eq!(prefixed_missing["status"], "rejected", "{prefixed_missing}");
    assert_eq!(prefixed_missing["error"]["code"], "precondition_failed");
    assert_eq!(
        prefixed_missing["error"]["field"],
        "preconditions.jira.exists"
    );
    assert!(writes(&started).is_empty());

    // System-prefixed object preconditions pass when they hold.
    let prefixed_ok = act(
        &started,
        7,
        "ticket.comment",
        json!({"ticket": "jira:issue:PAY-42", "text": "Prefixed ok."}),
        json!({
            "jira.exists": {"ticket": "jira:issue:PAY-42", "exists": true},
            "jira.ticket_status": {"ticket": "jira:issue:PAY-42", "status": "In Progress"}
        }),
    )
    .await;
    assert_eq!(prefixed_ok["status"], "succeeded", "{prefixed_ok}");
    assert_eq!(writes(&started).len(), 1);
}

#[tokio::test]
async fn a_refused_write_fails_and_a_lost_answer_is_unknown() {
    let started = start().await;
    let payload = json!({"ticket": "jira:issue:PAY-42", "text": "LGTM"});
    started.world.lock().unwrap().fail = Some(("/PAY-42/comment", 403));
    let refused = act(&started, 1, "ticket.comment", payload.clone(), json!({})).await;
    assert_eq!(refused["status"], "failed");
    assert_eq!(refused["error"]["retryable"], false);

    started.world.lock().unwrap().fail = Some(("/PAY-42/comment", 401));
    let scoped = act(&started, 2, "ticket.comment", payload.clone(), json!({})).await;
    assert_eq!(scoped["status"], "failed");
    let message = scoped["error"]["message"].as_str().unwrap();
    assert!(message.contains("write:jira-work"), "{message}");

    started.world.lock().unwrap().fail = Some(("/PAY-42/comment", 502));
    let lost = act(&started, 3, "ticket.comment", payload, json!({})).await;
    assert_eq!(lost["status"], "unknown", "{lost}");
}

#[tokio::test]
async fn payloads_the_bridge_cannot_do_are_refused() {
    let started = start().await;
    let issue = "jira:issue:PAY-42";
    let cases = [
        (
            "ticket.comment",
            json!({"ticket": issue, "text": "**bold**", "text_format": "markdown"}),
            "payload.text_format",
        ),
        (
            "ticket.comment",
            json!({"ticket": issue, "text": "  \n"}),
            "payload.text",
        ),
        (
            "ticket.comment",
            json!({"ticket": issue, "text": "x".repeat(32_768)}),
            "payload.text",
        ),
        (
            "ticket.comment",
            json!({"ticket": "jira:comment:PAY-42:10260", "text": "x"}),
            "payload.ticket",
        ),
        (
            "ticket.transition",
            json!({"ticket": issue, "to_status": "Done", "comment": " "}),
            "payload.comment",
        ),
        (
            "ticket.assign",
            json!({"ticket": issue, "assignee": "gitlab:user:42"}),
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
