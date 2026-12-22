//! `POST /v1/check`, `Hello.preconditions`, and `request_kinds` descriptions against the fake
//! Splunk.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::Sdk;
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{CheckResponse, Hello};
use common::*;
use serde_json::{Value, json};
use splunk_bridge::SplunkBridge;

const MIDDLE: &str = "splunk:event:app~8~4E1F:8:31@1797328500123";
const GONE_LINE: &str = "splunk:event:app~8~4E1F:8:999@1797328500123";

async fn post_check_raw(base: &str, body: &Value) -> (u16, Option<String>, Value) {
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
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, retry_after, json)
}

async fn post_check(started: &Started, body: &Value) -> CheckResponse {
    let (status, _, reply) = post_check_raw(&started.base, body).await;
    assert_eq!(status, 200, "{reply}");
    serde_json::from_value(reply).unwrap()
}

#[tokio::test]
async fn hello_declares_preconditions_and_request_descriptions() {
    let started = start().await;
    let raw_hello = started.daemon.of("/v1/hello").last().unwrap().body.clone();
    let hello: Hello = serde_json::from_value(raw_hello).unwrap();
    assert!(hello.check().is_empty(), "{:?}", hello.check());

    // Preconditions: `splunk.exists` with empty `for`, `default: false`, about, and params schema.
    assert_eq!(hello.preconditions.len(), 1);
    let exists = &hello.preconditions[0];
    assert_eq!(exists.name.as_str(), "splunk.exists");
    assert!(exists.for_actions.is_empty());
    assert!(!exists.default);
    assert_eq!(exists.about, "The Splunk object still exists");
    let params = exists.params.as_ref().expect("params schema");
    assert_eq!(params["type"], "object");
    assert_eq!(params["required"], json!(["ref"]));
    assert_eq!(params["properties"]["ref"]["type"], "string");
    assert_eq!(params["properties"]["exists"]["type"], "boolean");

    // Request descriptions on `search`, `thread`, `object`, and table params schema on `x.splunk.query`.
    for kind in ["search", "thread", "object"] {
        let decl = hello
            .request_kinds
            .iter()
            .find(|r| r.kind.as_str() == kind)
            .unwrap_or_else(|| panic!("missing request kind {kind}"));
        assert!(
            decl.description
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty()),
            "{kind} missing description: {decl:?}"
        );
    }
    let search = hello
        .request_kinds
        .iter()
        .find(|r| r.kind.as_str() == "search")
        .unwrap();
    assert!(search.sensitive);

    let table = hello
        .request_kinds
        .iter()
        .find(|r| r.kind.as_str() == "x.splunk.query")
        .unwrap();
    assert!(table.label.is_some());
    assert!(
        table
            .params_schema
            .as_ref()
            .and_then(|s| s["description"].as_str())
            .is_some_and(|d| !d.trim().is_empty())
    );
    assert!(table.result_schema.is_some());
}

#[tokio::test]
async fn check_preconditions_evaluates_empty_exists_and_unsupported() {
    let started = start().await;

    // Empty preconditions -> ok.
    assert_eq!(
        post_check(&started, &json!({"preconditions": {}})).await,
        CheckResponse::Ok
    );

    // Watched query exists -> ok; absent -> failed.
    assert_eq!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {
                        "ref": "splunk:search:armageddon/gw-errors",
                        "exists": true
                    }
                }
            }),
        )
        .await,
        CheckResponse::Ok
    );
    assert!(matches!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {
                        "ref": "splunk:search:armageddon/nope",
                        "exists": true
                    }
                }
            }),
        )
        .await,
        CheckResponse::Failed { precondition, found, message }
            if precondition.as_str() == "splunk.exists"
                && found == "absent"
                && message.as_deref().is_some_and(|m| m.contains("does not exist"))
    ));
    assert_eq!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {
                        "ref": "splunk:search:armageddon/nope",
                        "exists": false
                    }
                }
            }),
        )
        .await,
        CheckResponse::Ok
    );
    assert!(matches!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {
                        "ref": "splunk:search:armageddon/gw-errors",
                        "exists": false
                    }
                }
            }),
        )
        .await,
        CheckResponse::Failed { precondition, found, .. }
            if precondition.as_str() == "splunk.exists" && found == "present"
    ));

    // Saved search exists via Splunk REST API -> ok; 404 -> failed.
    assert_eq!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {
                        "ref": "splunk:search:search/custody%20gw%20silence",
                        "exists": true
                    }
                }
            }),
        )
        .await,
        CheckResponse::Ok
    );
    assert!(
        calls(&started.world).iter().any(|c| c
            == "GET /servicesNS/-/search/saved/searches/custody%20gw%20silence?output_mode=json"),
        "{:?}",
        calls(&started.world)
    );
    assert!(matches!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {
                        "ref": "splunk:search:search/deleted-alert",
                        "exists": true
                    }
                }
            }),
        )
        .await,
        CheckResponse::Failed { precondition, found, .. }
            if precondition.as_str() == "splunk.exists" && found == "absent"
    ));

    // Log line exists via Splunk search -> ok; missing line -> failed.
    assert_eq!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {"ref": MIDDLE, "exists": true}
                }
            }),
        )
        .await,
        CheckResponse::Ok
    );
    assert!(matches!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.exists": {"ref": GONE_LINE, "exists": true}
                }
            }),
        )
        .await,
        CheckResponse::Failed { precondition, found, .. }
            if precondition.as_str() == "splunk.exists" && found == "absent"
    ));

    // Unknown precondition -> unsupported.
    assert!(matches!(
        post_check(
            &started,
            &json!({
                "preconditions": {
                    "splunk.unknown_check": true
                }
            }),
        )
        .await,
        CheckResponse::Unsupported { precondition, .. }
            if precondition.as_str() == "splunk.unknown_check"
    ));

    // Malformed params / non-Splunk ref -> 422 invalid_params.
    for bad in [
        json!({"preconditions": {"splunk.exists": {}}}),
        json!({"preconditions": {"splunk.exists": {"ref": "jira:issue:PAY-7"}}}),
        json!({"preconditions": {"splunk.exists": {"ref": "splunk:search:search/a", "exists": "yes"}}}),
    ] {
        let (status, _, body) = post_check_raw(&started.base, &bad).await;
        assert_eq!(status, 422, "{bad}: {body}");
        assert_eq!(body["error"]["code"], "invalid_params", "{body}");
    }
}

#[tokio::test]
async fn check_preconditions_maps_upstream_errors_and_unconfigured_state() {
    // Unconfigured bridge: empty -> ok, unknown -> unsupported, splunk.exists -> 503 unavailable.
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = Sdk::new(SplunkBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(FakeClock::manual_at(now()))
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running
        .base_url()
        .endpoint("")
        .trim_end_matches('/')
        .to_owned();
    daemon
        .wait_for(WITHIN, |seen| seen.iter().any(|s| s.path == "/v1/hello"))
        .await;

    let (status, _, body) = post_check_raw(&base, &json!({"preconditions": {}})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "ok");

    let (status, _, body) =
        post_check_raw(&base, &json!({"preconditions": {"other.unknown": true}})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "unsupported");

    let (status, _, body) = post_check_raw(
        &base,
        &json!({
            "preconditions": {
                "splunk.exists": {"ref": "splunk:search:search/custody-gw-errors"}
            }
        }),
    )
    .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");
    running.stop(WITHIN).await;

    // Configured bridge: upstream 429 forwards Retry-After; upstream 503 returns 502.
    let started = start().await;
    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/saved/searches/", 429));
        world.retry_after = Some("45");
    }
    let req = json!({
        "preconditions": {
            "splunk.exists": {"ref": "splunk:search:search/custody-gw-errors"}
        }
    });
    let (status, retry_after, body) = post_check_raw(&started.base, &req).await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited");
    assert_eq!(retry_after.as_deref(), Some("45"));

    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/saved/searches/", 503));
        world.retry_after = None;
    }
    let (status, _, body) = post_check_raw(&started.base, &req).await;
    assert_eq!(status, 502, "{body}");
    assert_eq!(body["error"]["code"], "upstream_error");
}
