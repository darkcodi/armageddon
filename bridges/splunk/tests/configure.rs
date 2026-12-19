//! Configure, against a fake Splunk and the SDK's fake daemon.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{BridgeState, Hello};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::routing::get;
use serde_json::{Value, json};
use splunk_bridge::SplunkBridge;

const SPLUNK_TOKEN: &str = "test-splunk-token";
const WAIT: Duration = Duration::from_secs(10);

/// A Splunk that knows one user and one token. It answers 503 to the first `fail_first` calls.
async fn fake_splunk(fail_first: usize) -> (String, Arc<AtomicUsize>) {
    async fn current_context(
        State((fail_first, calls)): State<(usize, Arc<AtomicUsize>)>,
        headers: HeaderMap,
        uri: Uri,
    ) -> (StatusCode, String) {
        if calls.fetch_add(1, Ordering::SeqCst) < fail_first {
            return (StatusCode::SERVICE_UNAVAILABLE, "{}".to_owned());
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        if auth != Some(&format!("Bearer {SPLUNK_TOKEN}")) {
            let body = json!({"messages": [
                {"type": "WARN", "text": "call not properly authenticated"}
            ]});
            return (StatusCode::UNAUTHORIZED, body.to_string());
        }
        // Without it, Splunk answers in XML.
        if uri.query() != Some("output_mode=json") {
            return (StatusCode::OK, "<feed/>".to_owned());
        }
        let body = json!({
            "entry": [{
                "name": "context",
                "content": {
                    "username": "svc-zzz",
                    "realname": "Zed Ward",
                    "roles": ["user"],
                    "email": "zed@example.com"
                }
            }],
            "paging": {"total": 1, "perPage": 30, "offset": 0},
            "messages": []
        });
        (StatusCode::OK, body.to_string())
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/services/authentication/current-context",
            get(current_context),
        )
        .with_state((fail_first, calls.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, calls)
}

async fn start(daemon: &FakeDaemon, dir: &std::path::Path, clock: FakeClock) -> Running {
    Sdk::new(SplunkBridge::new(), testing::env(&daemon.url, dir))
        .clock(clock)
        .log(Lines::default().log())
        .start()
        .await
        .unwrap()
}

async fn call(method: reqwest::Method, url: String, body: Option<Value>) -> (u16, Value) {
    let mut request = reqwest::Client::new()
        .request(method, url)
        .bearer_auth(TOKEN);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.bytes().await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Puts `values` and `secrets` on top of the current revision.
async fn put_settings(running: &Running, values: Value, secrets: Value) -> (u16, Value) {
    let url = running.base_url().endpoint("/v1/settings");
    let (_, current) = call(reqwest::Method::GET, url.clone(), None).await;
    let body = json!({
        "base_revision": current["revision"],
        "values": values,
        "secrets": secrets,
    });
    call(reqwest::Method::PUT, url, Some(body)).await
}

fn hellos(daemon: &FakeDaemon) -> Vec<Hello> {
    daemon
        .of("/v1/hello")
        .into_iter()
        .map(|seen| serde_json::from_value(seen.body).unwrap())
        .collect()
}

async fn wait_for_hello(daemon: &FakeDaemon, done: impl Fn(&Hello) -> bool) -> Hello {
    daemon
        .wait_for(WAIT, |seen| {
            seen.iter()
                .filter(|s| s.path == "/v1/hello")
                .filter_map(|s| serde_json::from_value::<Hello>(s.body.clone()).ok())
                .any(|h| done(&h))
        })
        .await;
    hellos(daemon).into_iter().rfind(|h| done(h)).unwrap()
}

#[tokio::test]
async fn unconfigured_it_says_hello_and_asks_for_settings() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let _running = start(&daemon, dir.path(), FakeClock::default()).await;

    let hello = wait_for_hello(&daemon, |_| true).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert_eq!(
        hello.message.as_deref(),
        Some("Set the Splunk URL and a token")
    );
    assert!(hello.scopes.is_empty());
    assert!(hello.settings_schema.is_some());
}

#[tokio::test]
async fn with_a_good_token_it_announces_the_account_and_a_scope_per_query() {
    let (splunk, calls) = fake_splunk(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let queries = json!([
        {"name": "gw-errors", "query": "index=app level=ERROR"},
        {"name": "slow", "query": "index=app duration_ms>5000"}
    ]);
    let (status, reply) = put_settings(
        &running,
        json!({"base_url": splunk, "queries": queries}),
        json!({"token": SPLUNK_TOKEN}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");

    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    let account = hello.account.unwrap();
    assert_eq!(account.id.as_str(), "svc-zzz");
    assert_eq!(account.name.as_deref(), Some("svc-zzz"));
    assert_eq!(account.display_name.as_deref(), Some("Zed Ward"));
    let scopes: Vec<(&str, &str, &str, Option<u32>)> = hello
        .scopes
        .iter()
        .map(|s| {
            let (id, label) = (s.id.as_str(), s.label.as_str());
            (id, label, s.kind.as_str(), s.interval_seconds)
        })
        .collect();
    assert_eq!(
        scopes,
        [
            ("query:gw-errors", "gw-errors", "query", Some(120)),
            ("query:slow", "slow", "query", Some(120)),
        ]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn with_no_queries_it_is_ok_and_watches_nothing() {
    let (splunk, _) = fake_splunk(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": splunk}),
        json!({"token": SPLUNK_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);

    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    assert!(hello.scopes.is_empty());
}

#[tokio::test]
async fn a_refused_token_asks_for_a_new_one() {
    let (splunk, _) = fake_splunk(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": splunk}),
        json!({"token": "a-wrong-token"}),
    )
    .await;
    assert_eq!(status, 200);

    let hello = wait_for_hello(&daemon, |h| {
        h.message.as_deref() == Some("Splunk refused the token: set a new one")
    })
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert!(hello.scopes.is_empty());
}

#[tokio::test]
async fn a_url_with_no_splunk_api_asks_to_check_it() {
    let (splunk, _) = fake_splunk(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": format!("{splunk}/elsewhere")}),
        json!({"token": SPLUNK_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);

    let hello = wait_for_hello(&daemon, |h| {
        h.message
            .as_deref()
            .is_some_and(|m| m.starts_with("No Splunk REST API at this URL"))
    })
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert!(hello.scopes.is_empty());
}

#[tokio::test]
async fn invalid_settings_are_refused_at_their_path() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, reply) = put_settings(
        &running,
        json!({
            "base_url": "http://acme.splunkcloud.com:8089",
            "queries": [{"name": "Bad Name", "query": "index=app"}],
            "interval_minutes": 0
        }),
        json!({}),
    )
    .await;
    assert_eq!(status, 422, "{reply}");
    assert_eq!(reply["error"]["code"], "invalid_settings");
    let paths: Vec<&str> = reply["error"]["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["base_url", "queries[0].name", "interval_minutes"]);
}

#[tokio::test]
async fn an_outage_is_an_error_and_configure_tries_again_a_minute_later() {
    let (splunk, calls) = fake_splunk(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": splunk}),
        json!({"token": SPLUNK_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;
    let message = hello.message.unwrap();
    assert!(message.contains("HTTP 503"), "{message}");
    assert!(message.ends_with("Trying again in a minute"), "{message}");

    clock.advance(Duration::from_secs(60));
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(hello.account.unwrap().name.as_deref(), Some("svc-zzz"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_successful_reconfigure_cancels_the_pending_retry_timer() {
    let (splunk, calls) = fake_splunk(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": splunk}),
        json!({"token": SPLUNK_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;
    // Wait until the spawned retry task has started sleeping on the clock.
    let started = std::time::Instant::now();
    while !clock.sleeps().contains(&Duration::from_secs(60)) {
        assert!(started.elapsed() < WAIT, "retry timer never started");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    clock.advance(Duration::from_secs(5));
    let (status, _) = put_settings(
        &running,
        json!({"base_url": splunk}),
        json!({"token": SPLUNK_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    let hellos_after_ok = hellos(&daemon).len();
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Advance past the original 60s retry deadline and verify no stale reconfigure fires.
    clock.advance(Duration::from_secs(60));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(hellos(&daemon).len(), hellos_after_ok);
}
