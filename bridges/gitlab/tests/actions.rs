//! Actions, through the SDK, against the fake GitLab: comments, approvals and threads.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use gitlab_bridge::actions::RESOLVE;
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

fn posts(started: &Started) -> Vec<(String, Value)> {
    started.world.lock().unwrap().posts.clone()
}

fn both_preconditions(head: &str) -> Value {
    json!({"exists": true, "change_head_sha": head})
}

#[tokio::test]
async fn a_comment_is_written_once_exactly_as_sent() {
    let started = start().await;
    let text = "Looks good, one nit:\n\n- call it `budget`  \n";
    let payload = json!({"change": "gitlab:mr:pay/api!118", "text": text});
    let outcome = act(
        &started,
        1,
        "change.comment",
        payload.clone(),
        both_preconditions(HEAD_118),
    )
    .await;
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    assert_eq!(
        outcome["receipt"],
        json!({
            "external_id": "950",
            "ref": "gitlab:note:pay/api!118:950",
            "url": "https://gitlab.example.com/pay/api/-/merge_requests/118#note_950"
        })
    );
    let written = posts(&started);
    assert_eq!(
        written,
        [(
            "/api/v4/projects/3/merge_requests/118/notes".to_owned(),
            json!({"body": text})
        )]
    );

    // The same key again does nothing more.
    let again = action(1, "change.comment", payload, both_preconditions(HEAD_118));
    let (status, _) = started.post("/v1/actions", &again).await;
    assert!((200..300).contains(&status), "{status}");
    assert_eq!(posts(&started).len(), 1);
}

#[tokio::test]
async fn a_reply_goes_into_the_thread_of_its_comment() {
    let started = start().await;
    let payload = json!({
        "change": "gitlab:mr:pay/api!118", "text": "Done in a41c9e2",
        "in_reply_to": "gitlab:note:pay/api!118:902", "position": null
    });
    let outcome = act(&started, 1, "change.comment", payload, json!({})).await;
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    assert_eq!(outcome["receipt"]["ref"], "gitlab:note:pay/api!118:951");
    assert_eq!(
        posts(&started),
        [(
            "/api/v4/projects/3/merge_requests/118/discussions/d902/notes".to_owned(),
            json!({"body": "Done in a41c9e2"})
        )]
    );
}

#[tokio::test]
async fn an_inline_comment_is_on_the_newest_diff() {
    let started = start().await;
    let on = |path: &str, line: u32| {
        json!({
            "change": "gitlab:mr:pay/api!118", "text": "Why?",
            "position": {"path": path, "line": line, "side": "new"}
        })
    };
    let renamed = act(
        &started,
        1,
        "change.comment",
        on("src/retries.rs", 3),
        both_preconditions(HEAD_118),
    )
    .await;
    assert_eq!(renamed["status"], "succeeded", "{renamed}");
    assert_eq!(renamed["receipt"]["ref"], "gitlab:note:pay/api!118:952");
    let added = act(
        &started,
        2,
        "change.comment",
        on("src/client.rs", 1),
        json!({}),
    )
    .await;
    assert_eq!(added["status"], "succeeded", "{added}");

    let shas = json!({
        "position_type": "text",
        "base_sha": "0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e",
        "start_sha": "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b",
        "head_sha": HEAD_118,
    });
    let with = |extra: Value| {
        let mut position = shas.clone();
        for (k, v) in extra.as_object().unwrap() {
            position[k] = v.clone();
        }
        json!({"body": "Why?", "position": position})
    };
    let path = "/api/v4/projects/3/merge_requests/118/discussions".to_owned();
    assert_eq!(
        posts(&started),
        [
            (
                path.clone(),
                with(json!({
                    "old_path": "src/retry.rs", "new_path": "src/retries.rs",
                    "old_line": 3, "new_line": 3
                }))
            ),
            (
                path,
                with(json!({
                    "old_path": "src/client.rs", "new_path": "src/client.rs", "new_line": 1
                }))
            ),
        ]
    );

    let elsewhere = act(
        &started,
        3,
        "change.comment",
        on("src/main.rs", 1),
        json!({}),
    )
    .await;
    assert_eq!(elsewhere["status"], "rejected");
    assert_eq!(elsewhere["error"]["code"], "invalid_payload");
    assert_eq!(elsewhere["error"]["field"], "payload.position.path");
    assert_eq!(posts(&started).len(), 2);
}

#[tokio::test]
async fn a_failed_precondition_writes_nothing() {
    let started = start().await;
    let payload = json!({"change": "gitlab:mr:pay/api!118", "text": "LGTM"});
    let moved = act(
        &started,
        1,
        "change.comment",
        payload,
        both_preconditions(HEAD_120),
    )
    .await;
    assert_eq!(moved["status"], "rejected");
    assert_eq!(moved["error"]["code"], "precondition_failed");
    assert_eq!(moved["error"]["field"], "preconditions.change_head_sha");
    assert_eq!(moved["error"]["found"], HEAD_118);

    let gone = act(
        &started,
        2,
        "change.approve",
        json!({"change": "gitlab:mr:pay/api!999"}),
        both_preconditions(HEAD_118),
    )
    .await;
    assert_eq!(gone["status"], "rejected");
    assert_eq!(gone["error"]["field"], "preconditions.exists");
    assert!(posts(&started).is_empty());
}

#[tokio::test]
async fn exists_precondition_rejects_false_on_existing_mr_and_invalid_values() {
    let started = start().await;
    let payload = json!({"change": "gitlab:mr:pay/api!118", "text": "LGTM"});

    let exists_false = act(
        &started,
        1,
        "change.comment",
        payload.clone(),
        json!({"exists": false}),
    )
    .await;
    assert_eq!(exists_false["status"], "rejected", "{exists_false}");
    assert_eq!(exists_false["error"]["code"], "precondition_failed");
    assert_eq!(exists_false["error"]["field"], "preconditions.exists");
    assert_eq!(exists_false["error"]["found"], "true");

    let exists_invalid = act(
        &started,
        2,
        "change.comment",
        payload,
        json!({"exists": "yes"}),
    )
    .await;
    assert_eq!(exists_invalid["status"], "rejected", "{exists_invalid}");
    assert_eq!(exists_invalid["error"]["code"], "invalid_payload");

    assert!(posts(&started).is_empty());
}

#[tokio::test]
async fn actions_accept_gitlab_prefixed_object_and_scalar_preconditions() {
    let started = start().await;
    let mr_ref = "gitlab:mr:pay/api!118";
    let payload = json!({"change": mr_ref, "text": "Looks good"});

    let ok = act(
        &started,
        1,
        "change.comment",
        payload.clone(),
        json!({
            "gitlab.exists": {"change": mr_ref, "exists": true},
            "gitlab.head_sha": {"change": mr_ref, "sha": HEAD_118},
        }),
    )
    .await;
    assert_eq!(ok["status"], "succeeded", "{ok}");
    assert_eq!(posts(&started).len(), 1);

    let moved = act(
        &started,
        2,
        "change.comment",
        payload,
        json!({
            "gitlab.head_sha": {"change": mr_ref, "sha": HEAD_120},
        }),
    )
    .await;
    assert_eq!(moved["status"], "rejected", "{moved}");
    assert_eq!(moved["error"]["code"], "precondition_failed");
    assert_eq!(moved["error"]["field"], "preconditions.gitlab.head_sha");
    assert_eq!(moved["error"]["found"], HEAD_118);
    assert_eq!(posts(&started).len(), 1);

    let missing = act(
        &started,
        3,
        "change.approve",
        json!({"change": "gitlab:mr:pay/api!999"}),
        json!({
            "gitlab.exists": {"change": "gitlab:mr:pay/api!999", "exists": true},
        }),
    )
    .await;
    assert_eq!(missing["status"], "rejected", "{missing}");
    assert_eq!(missing["error"]["code"], "precondition_failed");
    assert_eq!(missing["error"]["field"], "preconditions.gitlab.exists");
    assert_eq!(posts(&started).len(), 1);

    let scalar = act(
        &started,
        4,
        "change.approve",
        json!({"change": mr_ref}),
        json!({"gitlab.exists": true, "gitlab.head_sha": HEAD_118}),
    )
    .await;
    assert_eq!(scalar["status"], "succeeded", "{scalar}");
    assert_eq!(posts(&started).len(), 2);
}

#[tokio::test]
async fn an_approval_names_the_head_it_was_checked_at() {
    let started = start().await;
    let approved = act(
        &started,
        1,
        "change.approve",
        json!({"change": "gitlab:mr:pay/api!118"}),
        both_preconditions(HEAD_118),
    )
    .await;
    assert_eq!(approved["status"], "succeeded", "{approved}");
    assert_eq!(approved["receipt"]["ref"], "gitlab:mr:pay/api!118");
    assert_eq!(
        posts(&started),
        [(
            "/api/v4/projects/3/merge_requests/118/approve".to_owned(),
            json!({"sha": HEAD_118})
        )]
    );

    let twice = act(
        &started,
        2,
        "change.approve",
        json!({"change": "gitlab:mr:pay/api!121"}),
        json!({}),
    )
    .await;
    assert_eq!(twice["status"], "failed");
    assert_eq!(twice["error"]["code"], "conflict");
    assert_eq!(posts(&started).len(), 1);
}

fn thread_of(note: &str, resolved: bool) -> Value {
    json!({"comment": format!("gitlab:note:pay/api!{note}"), "resolved": resolved})
}

#[tokio::test]
async fn a_thread_is_resolved_and_reopened_once() {
    let started = start().await;
    let thread = "/api/v4/projects/3/merge_requests/118/discussions/d908";
    let mut written = vec![];
    for (n, resolved, state) in [(1, true, "resolved"), (3, false, "open")] {
        let payload = thread_of("118:908", resolved);
        let head = both_preconditions(HEAD_118);
        let done = act(&started, n, RESOLVE, payload.clone(), head).await;
        assert_eq!(done["status"], "succeeded", "{done}");
        assert_eq!(
            done["receipt"],
            json!({
                "external_id": "908",
                "ref": "gitlab:note:pay/api!118:908",
                "url": "https://gitlab.example.com/pay/api/-/merge_requests/118#note_908"
            })
        );
        written.push((thread.to_owned(), json!({"resolved": resolved})));
        assert_eq!(posts(&started), written);

        // Somebody else can have done it before the person approves.
        let again = act(&started, n + 1, RESOLVE, payload, json!({})).await;
        assert_eq!(again["status"], "failed", "{again}");
        assert_eq!(again["error"]["code"], "conflict");
        assert_eq!(again["error"]["retryable"], false);
        let message = format!("the thread is already {state}");
        assert_eq!(again["error"]["message"], message);
        assert_eq!(posts(&started), written);
    }
}

#[tokio::test]
async fn a_thread_that_cannot_be_resolved_stays_as_it_is() {
    let started = start().await;
    // A comment outside any thread, one that is gone, and a push since the draft.
    let plain = act(&started, 1, RESOLVE, thread_of("118:904", true), json!({})).await;
    assert_eq!(plain["status"], "rejected", "{plain}");
    assert_eq!(plain["error"]["field"], "payload.comment");
    let gone = act(&started, 2, RESOLVE, thread_of("118:999", true), json!({})).await;
    assert_eq!(gone["error"]["code"], "not_found", "{gone}");
    let head = both_preconditions(HEAD_120);
    let moved = act(&started, 3, RESOLVE, thread_of("118:908", true), head).await;
    assert_eq!(moved["error"]["code"], "precondition_failed", "{moved}");
    assert!(posts(&started).is_empty());

    // Only its author and the project's developers may resolve a thread.
    started.world.lock().unwrap().fail = Some(("/discussions/d908", 403));
    let refused = act(&started, 4, RESOLVE, thread_of("118:908", true), json!({})).await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["retryable"], false);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("the account may not"), "{message}");
    started.world.lock().unwrap().fail = Some(("/discussions/d908", 502));
    let lost = act(&started, 5, RESOLVE, thread_of("118:908", true), json!({})).await;
    assert_eq!(lost["status"], "unknown", "{lost}");
}

#[tokio::test]
async fn a_refused_write_fails_and_a_lost_answer_is_unknown() {
    let started = start().await;
    let payload = json!({"change": "gitlab:mr:pay/api!118", "text": "LGTM"});
    started.world.lock().unwrap().fail = Some(("/118/notes", 403));
    let refused = act(&started, 1, "change.comment", payload.clone(), json!({})).await;
    assert_eq!(refused["status"], "failed");
    assert_eq!(refused["error"]["retryable"], false);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("api scope"), "{message}");

    started.world.lock().unwrap().fail = Some(("/118/notes", 502));
    let lost = act(&started, 2, "change.comment", payload, json!({})).await;
    assert_eq!(lost["status"], "unknown", "{lost}");
}

#[tokio::test]
async fn payloads_the_bridge_cannot_do_are_refused() {
    let started = start().await;
    let mr = "gitlab:mr:pay/api!118";
    let cases = [
        (
            "change.approve",
            json!({"change": "gitlab:pipeline:pay/api#77"}),
            "payload.change",
        ),
        (
            "change.comment",
            json!({"change": mr, "text": "  \n"}),
            "payload.text",
        ),
        (
            "change.comment",
            json!({"change": mr, "text": "x", "in_reply_to": "gitlab:note:pay/api!120:5"}),
            "payload.in_reply_to",
        ),
        (
            "change.comment",
            json!({
                "change": mr, "text": "x", "in_reply_to": "gitlab:note:pay/api!118:902",
                "position": {"path": "src/client.rs", "line": 1, "side": "new"}
            }),
            "payload.position",
        ),
        (
            RESOLVE,
            json!({"comment": mr, "resolved": true}),
            "payload.comment",
        ),
        (
            RESOLVE,
            json!({"comment": "gitlab:note:pay/api!118:908"}),
            "payload.resolved",
        ),
    ];
    for (n, (kind, payload, path)) in (1..).zip(cases) {
        let body = action(n, kind, payload.clone(), json!({}));
        let (status, error) = started.post("/v1/actions", &body).await;
        assert_eq!(status, 422, "{payload}: {error}");
        assert_eq!(error["error"]["code"], "invalid_payload", "{error}");
        assert_eq!(error["error"]["problems"][0]["path"], path, "{error}");
    }

    let unchecked = action(
        9,
        "change.comment",
        json!({"change": mr, "text": "x"}),
        json!({"not_replied_since": "2026-12-15T09:00:00Z"}),
    );
    let (status, error) = started.post("/v1/actions", &unchecked).await;
    assert_eq!(status, 422);
    assert_eq!(
        error["error"]["code"], "unsupported_precondition",
        "{error}"
    );
    assert!(posts(&started).is_empty());
}
