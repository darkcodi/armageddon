//! `POST /v1/check` on the mock bridge: open `mock.*` preconditions, `ignore_receipts`,
//! and `unsupported` for unknown preconditions.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::testing::{FakeClock, FakeDaemon};
use armageddon_mock::{Mock, Scenario};
use armageddon_proto::{CheckRequest, CheckResponse, Preconditions};
use serde_json::{Map, Value, json};

use common::*;

const MOCK_SCENARIO: &str = r##"
now = "2026-12-15T11:24:00Z"
history = "2h"

[bridge]
name = "mock-bridge"
version = "0.1.0"
system = "mock"
account = { id = "U0ME", name = "me" }
event_kinds = ["message.channel", "message.thread_reply"]

[settings]
schema = { type = "object", properties = {} }

[[scope]]
id = "channel:C1"
label = "#general"
kind = "channel"
every = "5m"
history = [{ until = "11:24" }]

[[event]]
id = "mock:msg:C1:1"
kind = "message.channel"
in = ["channel:C1"]
at = "11:14"
subject = "mock:msg:C1:1"
text = "Initial question"

[[event]]
id = "mock:msg:C1:2"
kind = "message.thread_reply"
in = ["channel:C1"]
at = "11:22"
subject = "mock:msg:C1:1"
text = "Armageddon posted reply"
"##;

async fn post_check(played: &Played, req: &CheckRequest) -> CheckResponse {
    let (status, body) = call(
        http()
            .post(played.url("/v1/check"))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(req).unwrap()),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}

#[tokio::test]
async fn mock_declares_preconditions_and_evaluates_check_with_ignore_receipts() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let scenario = Scenario::parse(MOCK_SCENARIO).unwrap();
    let mock = Mock::new(scenario);
    let played = play(mock, &daemon, dir.path(), &clock).await;

    let seen = daemon
        .wait_for(WITHIN, |s| s.iter().any(|r| r.path == "/v1/hello"))
        .await;
    let hello = seen.iter().find(|r| r.path == "/v1/hello").unwrap();
    let decls = hello.body["preconditions"].as_array().unwrap();
    let names: Vec<&str> = decls.iter().filter_map(|d| d["name"].as_str()).collect();
    assert!(names.contains(&"mock.exists"), "{names:?}");
    assert!(names.contains(&"mock.thread_quiet_since"), "{names:?}");

    // Empty preconditions -> ok.
    assert_eq!(
        post_check(&played, &CheckRequest::default()).await,
        CheckResponse::Ok
    );

    // Existing item -> ok; missing item -> failed.
    let mut exists_ok = Map::new();
    exists_ok.insert("mock.exists".into(), json!({"ref": "mock:msg:C1:1"}));
    assert_eq!(
        post_check(
            &played,
            &CheckRequest {
                preconditions: Preconditions::try_from(exists_ok).unwrap(),
                ignore_receipts: Vec::new(),
            },
        )
        .await,
        CheckResponse::Ok
    );

    let mut exists_missing = Map::new();
    exists_missing.insert("mock.exists".into(), json!({"ref": "mock:msg:C1:999"}));
    assert!(matches!(
        post_check(
            &played,
            &CheckRequest {
                preconditions: Preconditions::try_from(exists_missing).unwrap(),
                ignore_receipts: Vec::new(),
            },
        )
        .await,
        CheckResponse::Failed { precondition, found, .. }
            if precondition.as_str() == "mock.exists" && found == "absent"
    ));

    // Thread quiet check fails because mock:msg:C1:2 arrived at 11:22 (after 11:19),
    // and succeeds once mock:msg:C1:2 is passed in ignore_receipts!
    let mut quiet = Map::new();
    quiet.insert(
        "mock.thread_quiet_since".into(),
        json!({
            "thread": "mock:msg:C1:1",
            "since": "2026-12-15T11:19:00Z"
        }),
    );
    let quiet_preconditions = Preconditions::try_from(quiet).unwrap();
    assert!(matches!(
        post_check(
            &played,
            &CheckRequest {
                preconditions: quiet_preconditions.clone(),
                ignore_receipts: Vec::new(),
            },
        )
        .await,
        CheckResponse::Failed { precondition, .. }
            if precondition.as_str() == "mock.thread_quiet_since"
    ));
    assert_eq!(
        post_check(
            &played,
            &CheckRequest {
                preconditions: quiet_preconditions,
                ignore_receipts: vec!["mock:msg:C1:2".parse().unwrap()],
            },
        )
        .await,
        CheckResponse::Ok
    );

    // Unknown precondition -> unsupported.
    let mut unknown = Map::new();
    unknown.insert("other.unknown".into(), Value::Bool(true));
    assert!(matches!(
        post_check(
            &played,
            &CheckRequest {
                preconditions: Preconditions::try_from(unknown).unwrap(),
                ignore_receipts: Vec::new(),
            },
        )
        .await,
        CheckResponse::Unsupported { precondition, .. }
            if precondition.as_str() == "other.unknown"
    ));

    played.running.stop(WITHIN).await;
}
