//! SPEC §21.5 without the agent: a `thread` request through the daemon's library (no local-API
//! method sends one before M6), answered from the mock's world; a ref the world doesn't hold;
//! and a request whose outcome never comes.
//!
//! Where the scenario differs from SPEC's words: slack's only thread holds 2 events (the 09:12
//! root and Dana's 09:21 reply), both stored already from the history, so the outcome is
//! `completed, events: 2`, every one a duplicate, not 23.

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::store::{RequestState, StoredRequest};
use armageddon_proto::{BridgeId, RequestId};
use armageddond::timer::ManualTimer;
use serde_json::{Value, json};

use crate::harness::{E2e, Played, history_played};

/// slack's thread: its root, the 09:12 message in #team-payments.
pub const THREAD: &str = "slack:msg:C0123:1734259000.000050";

/// Sends a `thread` request for `r#ref` to `bridge`, with a 10-minute deadline.
pub async fn thread(e2e: &E2e, bridge: &BridgeId, r#ref: &str) -> RequestId {
    let kind = serde_json::from_value(json!("thread")).unwrap();
    let params = json!({"ref": r#ref}).as_object().unwrap().clone();
    let deadline = e2e.timer.now() + jiff::SignedDuration::from_mins(10);
    e2e.running()
        .registry()
        .links()
        .request(bridge, kind, params, deadline)
        .await
        .unwrap()
}

/// The stored request.
pub async fn stored(e2e: &E2e, id: &RequestId) -> StoredRequest {
    let id = id.clone();
    e2e.running()
        .store()
        .call(move |s| s.request(&id))
        .await
        .unwrap()
        .expect("the request is stored")
}

/// The stored outcome's status, as on the wire.
pub fn status(request: &StoredRequest) -> Option<Value> {
    request
        .outcome
        .as_ref()
        .map(|o| serde_json::to_value(o.status).unwrap())
}

/// Waits for the request to end; it, as stored.
pub async fn finished(e2e: &E2e, id: &RequestId) -> StoredRequest {
    e2e.until("bridges", "the request ended", async |_| {
        let request = stored(e2e, id).await;
        matches!(
            request.state,
            RequestState::Completed | RequestState::Failed | RequestState::Expired
        )
        .then_some(request)
    })
    .await
}

/// slack as a command bridge, its history played.
async fn slack(e2e: &mut E2e) -> BridgeId {
    let mut api = e2e.api().await;
    e2e.command_mock(&mut api, "slack", "slack").await;
    e2e.until("coverage", "slack's history played", async |api| {
        history_played(api, "slack").await.then_some(())
    })
    .await;
    BridgeId::try_from("slack").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_request_brings_its_events_then_its_outcome() {
    let mut e2e = E2e::start().await;
    let bridge = slack(&mut e2e).await;
    let mut api = e2e.api().await;
    let events = |found: &Value| found["events"].as_array().unwrap().len();
    let before = events(
        &api.ok(
            "events.search",
            json!({"text": "", "bridge": "slack", "limit": 1000}),
        )
        .await,
    );

    let id = thread(&e2e, &bridge, THREAD).await;
    let request = finished(&e2e, &id).await;
    assert_eq!(request.state, RequestState::Completed, "{request:?}");
    let outcome = request.outcome.as_ref().expect("its outcome is stored");
    assert_eq!(status(&request), Some(json!("completed")), "{request:?}");
    assert_eq!(outcome.events, 2, "{request:?}");

    // The thread's events were stored already: each is there once, and now tagged.
    let found = api
        .ok(
            "events.search",
            json!({"text": "", "bridge": "slack", "limit": 1000}),
        )
        .await;
    assert_eq!(events(&found), before, "duplicates, not new events");
    let tagged: Vec<&Value> = found["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"]["request_id"] == json!(id.as_str()))
        .collect();
    let ids: Vec<&str> = tagged
        .iter()
        .map(|e| e["event"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids.len(),
        2,
        "the thread's events carry the request: {ids:?} in {found}"
    );
    assert!(ids.contains(&THREAD), "{ids:?}");
    assert!(
        ids.contains(&"slack:msg:C0123:1734259200.000100"),
        "{ids:?}"
    );
    e2e.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ref_the_world_doesn_t_hold_ends_not_found() {
    let mut e2e = E2e::start().await;
    let bridge = slack(&mut e2e).await;
    let id = thread(&e2e, &bridge, "slack:msg:C0123:1.000000").await;
    let request = finished(&e2e, &id).await;
    // SPEC §13: `not_found` is a failed outcome's error code.
    assert_eq!(request.state, RequestState::Failed, "{request:?}");
    assert_eq!(status(&request), Some(json!("failed")), "{request:?}");
    let error = request.error.as_ref().expect("its error is stored");
    assert_eq!(
        serde_json::to_value(&error.code).unwrap(),
        json!("not_found"),
        "{request:?}"
    );
    e2e.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_outcome_never_comes_times_out_at_its_deadline() {
    let start: jiff::Timestamp = "2026-12-15T10:00:00Z".parse().unwrap();
    let timer = Arc::new(ManualTimer::new(start));
    let e2e = E2e::start_on(timer.clone()).await;
    let mut api = e2e.api().await;
    let played = Played::start();
    e2e.played(&mut api, "quiet", &played).await;
    let bridge = BridgeId::try_from("quiet").unwrap();

    let id = thread(&e2e, &bridge, "slack:msg:C0123:1.000000").await;
    e2e.until("bridges", "the request was sent", async |_| {
        (stored(&e2e, &id).await.state == RequestState::Sent).then_some(())
    })
    .await;
    assert!(
        played
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "POST /v1/requests")
    );
    // A minute short of the deadline it's still waiting; at the deadline it's over.
    timer.advance(Duration::from_secs(9 * 60));
    let request = stored(&e2e, &id).await;
    assert_eq!(request.state, RequestState::Sent, "{request:?}");
    timer.advance(Duration::from_secs(60));
    let request = finished(&e2e, &id).await;
    assert_eq!(request.state, RequestState::Expired, "{request:?}");
    // Timed out: the store's `expired`, at the deadline to the nanosecond, with no outcome (the
    // bridge sent none). `bridges.recent`, which shows it to the app, is M4's.
    assert_eq!(request.finished_at, Some(request.deadline), "{request:?}");
    assert!(request.outcome.is_none(), "{request:?}");
    drop(e2e);
}
