//! `Hello.preconditions` declarations and read-only `POST /v1/check` on the Jira bridge.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::Sdk;
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{CheckResponse, Hello};
use common::*;
use jira_bridge::JiraBridge;
use reqwest::Url;
use serde_json::{Value, json};

async fn post_check_raw(base: &str, body: &Value) -> (u16, reqwest::header::HeaderMap, Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}/v1/check"))
        .bearer_auth(TOKEN)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.bytes().await.unwrap();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn post_check(started: &Started, preconditions: Value) -> CheckResponse {
    let (status, _, body) =
        post_check_raw(&started.base, &json!({"preconditions": preconditions})).await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}

#[tokio::test]
async fn hello_declares_descriptions_and_jira_preconditions() {
    let started = start().await;
    let seen = started.daemon.of("/v1/hello");
    let hello: Hello = serde_json::from_value(seen.last().unwrap().body.clone()).unwrap();
    assert!(hello.check().is_empty(), "{:?}", hello.check());

    for kind in ["ticket.comment", "ticket.transition", "ticket.assign"] {
        let decl = hello
            .action_kinds
            .iter()
            .find(|a| a.kind.as_str() == kind)
            .unwrap_or_else(|| panic!("missing action kind {kind}"));
        assert!(
            decl.description
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty()),
            "{kind} missing description"
        );
        let pre: Vec<&str> = decl.preconditions.iter().map(|p| p.as_str()).collect();
        assert_eq!(
            pre,
            [
                "exists",
                "ticket_status",
                "jira.exists",
                "jira.ticket_status"
            ],
            "{kind}"
        );
    }

    for kind in ["object", "thread", "search"] {
        let decl = hello
            .request_kinds
            .iter()
            .find(|r| r.kind.as_str() == kind)
            .unwrap_or_else(|| panic!("missing request kind {kind}"));
        assert!(
            decl.description
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty()),
            "{kind} missing description"
        );
    }

    assert_eq!(hello.preconditions.len(), 2);

    let exists = hello
        .preconditions
        .iter()
        .find(|p| p.name.as_str() == "jira.exists")
        .unwrap();
    let exists_for: Vec<&str> = exists.for_actions.iter().map(|a| a.as_str()).collect();
    assert_eq!(
        exists_for,
        ["ticket.comment", "ticket.transition", "ticket.assign"]
    );
    assert_eq!(
        exists.params,
        Some(json!({
            "type": "object",
            "required": ["ticket"],
            "properties": {
                "ticket": {
                    "type": "string",
                    "description": "Jira issue ref"
                },
                "exists": {
                    "type": "boolean",
                    "description": "Whether the Jira issue must exist (defaults to true)"
                }
            }
        }))
    );
    assert_eq!(exists.about, "The Jira issue still exists");
    assert!(exists.default);

    let status = hello
        .preconditions
        .iter()
        .find(|p| p.name.as_str() == "jira.ticket_status")
        .unwrap();
    let status_for: Vec<&str> = status.for_actions.iter().map(|a| a.as_str()).collect();
    assert_eq!(
        status_for,
        ["ticket.comment", "ticket.transition", "ticket.assign"]
    );
    assert_eq!(
        status.params,
        Some(json!({
            "type": "object",
            "required": ["ticket", "status"],
            "properties": {
                "ticket": {
                    "type": "string",
                    "description": "Jira issue ref"
                },
                "status": {
                    "type": "string",
                    "description": "Expected Jira issue status"
                }
            }
        }))
    );
    assert_eq!(status.about, "The Jira issue is still in this status");
    assert!(status.default);
}

#[tokio::test]
async fn check_endpoint_evaluates_jira_preconditions_without_writing() {
    let started = start().await;

    // Empty preconditions -> ok.
    assert_eq!(post_check(&started, json!({})).await, CheckResponse::Ok);

    // Matching jira.exists + jira.ticket_status -> ok, with a single GET for PAY-42.
    let before = started.world.lock().unwrap().calls.len();
    assert_eq!(
        post_check(
            &started,
            json!({
                "jira.exists": {"ticket": "jira:issue:PAY-42", "exists": true},
                "jira.ticket_status": {"ticket": "jira:issue:PAY-42", "status": "In Progress"}
            })
        )
        .await,
        CheckResponse::Ok
    );
    let issue_reads: Vec<String> = started.world.lock().unwrap().calls[before..]
        .iter()
        .filter(|c| c.starts_with("GET /rest/api/3/issue/PAY-42?"))
        .cloned()
        .collect();
    assert_eq!(issue_reads.len(), 1, "{issue_reads:?}");

    // Mismatched jira.ticket_status -> failed with current status in `found`.
    let status_failed = post_check(
        &started,
        json!({
            "jira.ticket_status": {"ticket": "jira:issue:PAY-42", "status": "Done"}
        }),
    )
    .await;
    assert!(
        matches!(
            status_failed,
            CheckResponse::Failed { ref precondition, ref found, message: Some(_) }
                if precondition.as_str() == "jira.ticket_status" && found == "In Progress"
        ),
        "{status_failed:?}"
    );

    // Missing issue -> failed jira.exists with `found == "absent"`.
    let missing_failed = post_check(
        &started,
        json!({
            "jira.exists": {"ticket": "jira:issue:PAY-99", "exists": true}
        }),
    )
    .await;
    assert!(
        matches!(
            missing_failed,
            CheckResponse::Failed { ref precondition, ref found, message: Some(_) }
                if precondition.as_str() == "jira.exists" && found == "absent"
        ),
        "{missing_failed:?}"
    );

    // Existing issue when exists: false -> failed jira.exists with `found == "true"`.
    let exists_false_failed = post_check(
        &started,
        json!({
            "jira.exists": {"ticket": "jira:issue:PAY-42", "exists": false}
        }),
    )
    .await;
    assert!(
        matches!(
            exists_false_failed,
            CheckResponse::Failed { ref precondition, ref found, message: Some(_) }
                if precondition.as_str() == "jira.exists" && found == "true"
        ),
        "{exists_false_failed:?}"
    );

    // Standard names in object form are also accepted.
    assert_eq!(
        post_check(
            &started,
            json!({
                "exists": {"ticket": "jira:issue:PAY-42", "exists": true},
                "ticket_status": {"ticket": "jira:issue:PAY-42", "status": "In Progress"}
            })
        )
        .await,
        CheckResponse::Ok
    );

    // Unknown precondition -> unsupported.
    let unsupported = post_check(&started, json!({"other.unknown": true})).await;
    assert!(
        matches!(
            unsupported,
            CheckResponse::Unsupported { ref precondition, .. }
                if precondition.as_str() == "other.unknown"
        ),
        "{unsupported:?}"
    );

    // Invalid params -> 422 invalid_payload.
    let (status, _, body) = post_check_raw(
        &started.base,
        &json!({"preconditions": {"jira.ticket_status": "In Progress"}}),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["code"], "invalid_payload");

    let (status, _, body) = post_check_raw(
        &started.base,
        &json!({"preconditions": {"jira.exists": {"ticket": "gitlab:mr:pay/api!1"}}}),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["code"], "invalid_payload");

    // Upstream 429 propagates HTTP 429 with Retry-After, and 502 propagates 502.
    {
        let mut w = started.world.lock().unwrap();
        w.fail = Some(("/issue/PAY-42", 429));
        w.retry_after = Some("45".to_owned());
    }
    let (status, headers, body) = post_check_raw(
        &started.base,
        &json!({"preconditions": {"jira.exists": {"ticket": "jira:issue:PAY-42"}}}),
    )
    .await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited");
    assert_eq!(
        headers
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("45")
    );

    {
        let mut w = started.world.lock().unwrap();
        w.fail = Some(("/issue/PAY-42", 502));
        w.retry_after = None;
    }
    let (status, _, body) = post_check_raw(
        &started.base,
        &json!({"preconditions": {"jira.exists": {"ticket": "jira:issue:PAY-42"}}}),
    )
    .await;
    assert_eq!(status, 502, "{body}");
    assert_eq!(body["error"]["code"], "upstream_error");

    // Strictly read-only: zero writes occurred.
    assert!(started.world.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn unconfigured_check_answers_empty_and_unsupported_and_rejects_live_checks() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let bridge = JiraBridge::with_gateway(Url::parse("http://127.0.0.1:9").unwrap());
    let running = Sdk::new(bridge, testing::env(&daemon.url, dir.path()))
        .clock(FakeClock::default())
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running
        .base_url()
        .endpoint("")
        .trim_end_matches('/')
        .to_owned();

    let (status, _, body) = post_check_raw(&base, &json!({"preconditions": {}})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_value::<CheckResponse>(body).unwrap(),
        CheckResponse::Ok
    );

    let (status, _, body) =
        post_check_raw(&base, &json!({"preconditions": {"other.unknown": true}})).await;
    assert_eq!(status, 200, "{body}");
    assert!(matches!(
        serde_json::from_value::<CheckResponse>(body).unwrap(),
        CheckResponse::Unsupported { precondition, .. } if precondition.as_str() == "other.unknown"
    ));

    let (status, _, body) = post_check_raw(
        &base,
        &json!({"preconditions": {"jira.exists": {"ticket": "jira:issue:PAY-42"}}}),
    )
    .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");
}
