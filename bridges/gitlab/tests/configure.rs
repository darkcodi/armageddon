//! Configure, against a fake GitLab and the SDK's fake daemon.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{BridgeState, Hello};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::get;
use gitlab_bridge::GitLabBridge;
use serde_json::{Value, json};

const GITLAB_TOKEN: &str = "test-gitlab-token";
const WAIT: Duration = Duration::from_secs(10);

/// A GitLab that knows one user and one token. It answers 503 to the first `fail_first` calls.
async fn fake_gitlab(fail_first: usize) -> (String, Arc<AtomicUsize>) {
    async fn user(
        State((fail_first, calls)): State<(usize, Arc<AtomicUsize>)>,
        headers: HeaderMap,
    ) -> (StatusCode, String) {
        if calls.fetch_add(1, Ordering::SeqCst) < fail_first {
            return (StatusCode::SERVICE_UNAVAILABLE, "{}".to_owned());
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        if auth != Some(&format!("Bearer {GITLAB_TOKEN}")) {
            let body = json!({"message": "401 Unauthorized"});
            return (StatusCode::UNAUTHORIZED, body.to_string());
        }
        let body = json!({"id": 42, "username": "zzz", "name": "Zed Ward", "state": "active"});
        (StatusCode::OK, body.to_string())
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/api/v4/user", get(user))
        .with_state((fail_first, calls.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, calls)
}

async fn start(daemon: &FakeDaemon, dir: &std::path::Path, clock: FakeClock) -> Running {
    Sdk::new(GitLabBridge::new(), testing::env(&daemon.url, dir))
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
        Some("Set the GitLab URL and a token")
    );
    assert!(hello.scopes.is_empty());
    assert!(hello.settings_schema.is_some());
}

#[tokio::test]
async fn with_a_good_token_it_announces_the_account_and_scopes() {
    let (gitlab, calls) = fake_gitlab(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, reply) = put_settings(
        &running,
        json!({"base_url": gitlab, "projects": ["pay/api"]}),
        json!({"token": GITLAB_TOKEN}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");

    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    let account = hello.account.unwrap();
    assert_eq!(account.id.as_str(), "42");
    assert_eq!(account.name.as_deref(), Some("zzz"));
    assert_eq!(account.display_name.as_deref(), Some("Zed Ward"));
    let scopes: Vec<(&str, &str, Option<u32>)> = hello
        .scopes
        .iter()
        .map(|s| (s.id.as_str(), s.label.as_str(), s.interval_seconds))
        .collect();
    assert_eq!(
        scopes,
        [
            ("mine", "My merge requests", Some(120)),
            ("reviews", "Reviews for @zzz", Some(120)),
            ("project:pay/api", "pay/api", Some(120)),
        ]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_refused_token_asks_for_a_new_one() {
    let (gitlab, _) = fake_gitlab(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": gitlab}),
        json!({"token": "a-wrong-token"}),
    )
    .await;
    assert_eq!(status, 200);

    let hello = wait_for_hello(&daemon, |h| {
        h.message.as_deref() == Some("GitLab refused the token: set a new one")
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
        json!({"base_url": "http://gitlab.example.com", "interval_minutes": 0}),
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
    assert_eq!(paths, ["base_url", "interval_minutes"]);
}

#[tokio::test]
async fn an_outage_is_an_error_and_configure_tries_again_a_minute_later() {
    let (gitlab, calls) = fake_gitlab(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": gitlab}),
        json!({"token": GITLAB_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;
    let message = hello.message.unwrap();
    assert!(message.contains("HTTP 503"), "{message}");
    assert!(message.ends_with("Trying again in a minute"), "{message}");

    clock.advance(Duration::from_secs(60));
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(hello.account.unwrap().name.as_deref(), Some("zzz"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn updating_settings_cancels_pending_configure_retry() {
    let (gitlab, calls) = fake_gitlab(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        json!({"base_url": gitlab}),
        json!({"token": GITLAB_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Wait until the spawned retry timer has registered its 60s sleep on the fake clock.
    let start_wait = std::time::Instant::now();
    while !clock.sleeps().contains(&Duration::from_secs(60)) {
        assert!(
            start_wait.elapsed() < WAIT,
            "retry timer did not sleep for 60s: {:?}",
            clock.sleeps()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    clock.advance(Duration::from_secs(5));
    let (status, reply) = put_settings(
        &running,
        json!({"base_url": gitlab, "projects": ["pay/api"]}),
        json!({"token": GITLAB_TOKEN}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let hellos_after_ok = hellos(&daemon).len();

    // Advance past the original 60s timer: no spurious reconfigure or hello should fire.
    clock.advance(Duration::from_secs(60));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(hellos(&daemon).len(), hellos_after_ok);

    let (health_status, health) = call(
        reqwest::Method::GET,
        running.base_url().endpoint("/v1/health"),
        None,
    )
    .await;
    assert_eq!(health_status, 200, "{health}");
    assert_eq!(health["state"], "ok", "{health}");
}
