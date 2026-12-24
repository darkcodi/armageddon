//! Open precondition declarations in `Hello` and read-only `POST /v1/check`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::Sdk;
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{CheckResponse, Hello};
use common::*;
use gitlab_bridge::GitLabBridge;
use gitlab_bridge::actions::RESOLVE;
use serde_json::{Value, json};

async fn post_check(base: &str, body: &Value) -> (u16, Option<String>, Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}/v1/check"))
        .bearer_auth(TOKEN)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = response.bytes().await.unwrap();
    (
        status,
        retry_after,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn hello_declares_descriptions_and_gitlab_preconditions() {
    let started = start().await;
    let hello: Hello = started
        .daemon
        .of("/v1/hello")
        .into_iter()
        .filter_map(|seen| serde_json::from_value::<Hello>(seen.body).ok())
        .next_back()
        .unwrap();
    assert!(hello.check().is_empty(), "{:?}", hello.check());

    for kind in ["change.comment", "change.approve", RESOLVE] {
        let decl = hello
            .action_kinds
            .iter()
            .find(|a| a.kind.as_str() == kind)
            .unwrap();
        assert!(
            decl.description.as_deref().is_some_and(|d| !d.is_empty()),
            "{kind} missing description"
        );
        let names: Vec<&str> = decl.preconditions.iter().map(|p| p.as_str()).collect();
        assert_eq!(
            names,
            [
                "exists",
                "change_head_sha",
                "gitlab.exists",
                "gitlab.head_sha"
            ],
            "{kind}"
        );
    }

    for kind in ["object", "change.diff", "thread", "search"] {
        let decl = hello
            .request_kinds
            .iter()
            .find(|r| r.kind.as_str() == kind)
            .unwrap();
        assert!(
            decl.description.as_deref().is_some_and(|d| !d.is_empty()),
            "{kind} missing description"
        );
    }

    assert_eq!(hello.preconditions.len(), 2);

    let exists = hello
        .preconditions
        .iter()
        .find(|p| p.name.as_str() == "gitlab.exists")
        .unwrap();
    assert_eq!(
        exists
            .for_actions
            .iter()
            .map(|k| k.as_str())
            .collect::<Vec<_>>(),
        ["change.comment", "change.approve", RESOLVE]
    );
    assert_eq!(
        exists.params,
        Some(json!({
            "type": "object",
            "required": ["change", "exists"],
            "properties": {
                "change": {
                    "type": "string",
                    "description": "GitLab MR ref"
                },
                "exists": {
                    "type": "boolean",
                    "description": "Whether the merge request must exist"
                }
            }
        }))
    );
    assert_eq!(exists.about, "The merge request still exists");
    assert!(exists.default);

    let head = hello
        .preconditions
        .iter()
        .find(|p| p.name.as_str() == "gitlab.head_sha")
        .unwrap();
    assert_eq!(
        head.for_actions
            .iter()
            .map(|k| k.as_str())
            .collect::<Vec<_>>(),
        ["change.comment", "change.approve", RESOLVE]
    );
    assert_eq!(
        head.params,
        Some(json!({
            "type": "object",
            "required": ["change", "sha"],
            "properties": {
                "change": {
                    "type": "string",
                    "description": "GitLab MR ref"
                },
                "sha": {
                    "type": "string",
                    "description": "Expected 40-char commit SHA"
                }
            }
        }))
    );
    assert_eq!(head.about, "The MR head is still this commit");
    assert!(head.default);
}

#[tokio::test]
async fn post_check_evaluates_gitlab_preconditions_without_writing() {
    let started = start().await;
    let mr_ref = "gitlab:mr:pay/api!118";

    // Empty preconditions -> ok.
    let (status, _, body) = post_check(&started.base, &json!({"preconditions": {}})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_value::<CheckResponse>(body).unwrap(),
        CheckResponse::Ok
    );

    // Both gitlab.exists and gitlab.head_sha hold -> ok, with a single MR fetch.
    let calls_before = started.world.lock().unwrap().calls.len();
    let (status, _, body) = post_check(
        &started.base,
        &json!({
            "preconditions": {
                "gitlab.exists": {"change": mr_ref, "exists": true},
                "gitlab.head_sha": {"change": mr_ref, "sha": HEAD_118},
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_value::<CheckResponse>(body).unwrap(),
        CheckResponse::Ok
    );
    let calls_after = started.world.lock().unwrap().calls.len();
    assert_eq!(calls_after - calls_before, 1);

    // Stale head_sha -> failed with actual SHA in `found`.
    let (status, _, body) = post_check(
        &started.base,
        &json!({
            "preconditions": {
                "gitlab.head_sha": {"change": mr_ref, "sha": HEAD_120},
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        matches!(
            serde_json::from_value::<CheckResponse>(body.clone()).unwrap(),
            CheckResponse::Failed { precondition, found, message: Some(_) }
                if precondition.as_str() == "gitlab.head_sha" && found == HEAD_118
        ),
        "{body}"
    );

    // Missing MR with exists: true -> failed with `found == "absent"`.
    let (status, _, body) = post_check(
        &started.base,
        &json!({
            "preconditions": {
                "gitlab.exists": {"change": "gitlab:mr:pay/api!999", "exists": true},
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        matches!(
            serde_json::from_value::<CheckResponse>(body.clone()).unwrap(),
            CheckResponse::Failed { precondition, found, message: Some(_) }
                if precondition.as_str() == "gitlab.exists" && found == "absent"
        ),
        "{body}"
    );

    // Existing MR with exists: false -> failed with `found == "true"`.
    let (status, _, body) = post_check(
        &started.base,
        &json!({
            "preconditions": {
                "gitlab.exists": {"change": mr_ref, "exists": false},
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        matches!(
            serde_json::from_value::<CheckResponse>(body.clone()).unwrap(),
            CheckResponse::Failed { precondition, found, message: Some(_) }
                if precondition.as_str() == "gitlab.exists" && found == "true"
        ),
        "{body}"
    );

    // Unknown precondition -> unsupported.
    let (status, _, body) = post_check(
        &started.base,
        &json!({
            "preconditions": {
                "other.unknown": true,
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        matches!(
            serde_json::from_value::<CheckResponse>(body.clone()).unwrap(),
            CheckResponse::Unsupported { precondition, .. }
                if precondition.as_str() == "other.unknown"
        ),
        "{body}"
    );

    // Read-only guarantee: zero write calls to the fake GitLab server.
    let world = started.world.lock().unwrap();
    assert!(
        world.posts.is_empty(),
        "unexpected writes: {:?}",
        world.posts
    );
    assert!(
        world.calls.iter().all(|c| c.starts_with("GET ")),
        "non-GET call observed: {:?}",
        world.calls
    );
}

#[tokio::test]
async fn post_check_handles_unconfigured_and_upstream_errors() {
    // Unconfigured bridge: empty -> ok, unknown -> unsupported, gitlab.* -> 503 unavailable.
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = Sdk::new(GitLabBridge::new(), testing::env(&daemon.url, dir.path()))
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

    let (status, _, body) = post_check(&base, &json!({"preconditions": {}})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_value::<CheckResponse>(body).unwrap(),
        CheckResponse::Ok
    );

    let (status, _, body) =
        post_check(&base, &json!({"preconditions": {"unknown.check": true}})).await;
    assert_eq!(status, 200, "{body}");
    assert!(matches!(
        serde_json::from_value::<CheckResponse>(body).unwrap(),
        CheckResponse::Unsupported { precondition, .. }
            if precondition.as_str() == "unknown.check"
    ));

    let (status, _, body) = post_check(
        &base,
        &json!({
            "preconditions": {
                "gitlab.exists": {"change": "gitlab:mr:pay/api!118", "exists": true},
            }
        }),
    )
    .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");

    // Configured bridge: upstream 429 propagates Retry-After and 502 returns upstream_error.
    let started = start().await;
    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/merge_requests/118", 429));
        world.retry_after = Some(90);
    }
    let (status, retry_after, body) = post_check(
        &started.base,
        &json!({
            "preconditions": {
                "gitlab.exists": {"change": "gitlab:mr:pay/api!118", "exists": true},
            }
        }),
    )
    .await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited");
    assert_eq!(retry_after.as_deref(), Some("90"));

    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/merge_requests/118", 502));
        world.retry_after = None;
    }
    let (status, _, body) = post_check(
        &started.base,
        &json!({
            "preconditions": {
                "gitlab.head_sha": {"change": "gitlab:mr:pay/api!118", "sha": HEAD_118},
            }
        }),
    )
    .await;
    assert_eq!(status, 502, "{body}");
    assert_eq!(body["error"]["code"], "upstream_error");

    assert!(started.world.lock().unwrap().posts.is_empty());
}
