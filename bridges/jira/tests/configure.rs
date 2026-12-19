//! Configure, against a fake Jira and the SDK's fake daemon.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{BridgeState, Hello};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use jira_bridge::JiraBridge;
use reqwest::Url;
use serde_json::{Value, json};

const EMAIL: &str = "zed@example.com";
const CLASSIC_TOKEN: &str = "classic-test-token";
const SCOPED_TOKEN: &str = "scoped-test-token";
/// `Basic` and base64 of the email, a colon and each token.
const CLASSIC_AUTH: &str = "Basic emVkQGV4YW1wbGUuY29tOmNsYXNzaWMtdGVzdC10b2tlbg==";
const SCOPED_AUTH: &str = "Basic emVkQGV4YW1wbGUuY29tOnNjb3BlZC10ZXN0LXRva2Vu";
const CLOUD_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const WAIT: Duration = Duration::from_secs(10);

/// Each call the fake Jira got: its path, and whether it carried credentials.
type Calls = Arc<Mutex<Vec<(String, bool)>>>;

/// A Jira that is its own gateway. The site takes the classic token, the gateway the scoped
/// one. It answers 503 to the first `fail_first` calls.
async fn fake_jira(fail_first: usize) -> (String, Calls) {
    async fn answer(
        State((fail_first, calls)): State<(usize, Calls)>,
        uri: Uri,
        headers: HeaderMap,
    ) -> (StatusCode, String) {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let path = uri.path().to_owned();
        let n = {
            let mut calls = calls.lock().unwrap();
            calls.push((path.clone(), auth.is_some()));
            calls.len()
        };
        if n <= fail_first {
            return (StatusCode::SERVICE_UNAVAILABLE, "{}".to_owned());
        }
        let gateway_myself = format!("/ex/jira/{CLOUD_ID}/rest/api/3/myself");
        let wanted = match path.as_str() {
            "/_edge/tenant_info" => {
                return (StatusCode::OK, json!({"cloudId": CLOUD_ID}).to_string());
            }
            "/rest/api/3/myself" => CLASSIC_AUTH,
            p if p == gateway_myself => SCOPED_AUTH,
            _ => return (StatusCode::NOT_FOUND, "{}".to_owned()),
        };
        if auth != Some(wanted) {
            return (StatusCode::UNAUTHORIZED, "{}".to_owned());
        }
        let body = json!({
            "accountId": "557058:zed", "displayName": "Zed Ward",
            "accountType": "atlassian", "emailAddress": EMAIL, "active": true
        });
        (StatusCode::OK, body.to_string())
    }
    let calls = Calls::default();
    let app = Router::new()
        .fallback(answer)
        .with_state((fail_first, calls.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, calls)
}

/// The calls of configure, without the scans that start once it is done.
fn calls(calls: &Calls) -> Vec<(String, bool)> {
    let calls = calls.lock().unwrap();
    calls
        .iter()
        .filter(|(path, _)| !path.ends_with("/search/jql"))
        .cloned()
        .collect()
}

/// A bridge whose gateway is `gateway`, so no test reaches Atlassian.
async fn start(
    daemon: &FakeDaemon,
    dir: &std::path::Path,
    gateway: &str,
    clock: FakeClock,
) -> Running {
    let bridge = JiraBridge::with_gateway(Url::parse(gateway).unwrap());
    Sdk::new(bridge, testing::env(&daemon.url, dir))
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

fn site(jira: &str) -> Value {
    json!({"site": jira, "email": EMAIL, "projects": ["pay"]})
}

#[tokio::test]
async fn unconfigured_it_says_hello_and_asks_for_settings() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let _running = start(
        &daemon,
        dir.path(),
        "http://127.0.0.1:9",
        FakeClock::default(),
    )
    .await;

    let hello = wait_for_hello(&daemon, |_| true).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert_eq!(
        hello.message.as_deref(),
        Some("Set the Jira site, your email and an API token")
    );
    assert!(hello.scopes.is_empty());
    assert!(hello.settings_schema.is_some());
}

#[tokio::test]
async fn a_classic_token_works_at_the_site() {
    let (jira, seen) = fake_jira(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), &jira, FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let secrets = json!({"api_token": CLASSIC_TOKEN});
    let (status, reply) = put_settings(&running, site(&jira), secrets).await;
    assert_eq!(status, 200, "{reply}");

    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    let account = hello.account.unwrap();
    assert_eq!(account.id.as_str(), "557058:zed");
    assert_eq!(account.name.as_deref(), Some("Zed Ward"));
    let scopes: Vec<(&str, &str, Option<u32>)> = hello
        .scopes
        .iter()
        .map(|s| (s.id.as_str(), s.label.as_str(), s.interval_seconds))
        .collect();
    assert_eq!(
        scopes,
        [
            ("assigned", "Assigned to me", Some(300)),
            ("watching", "Issues I watch", Some(300)),
            ("project:PAY", "PAY", Some(300)),
        ]
    );
    assert_eq!(calls(&seen), [("/rest/api/3/myself".to_owned(), true)]);
}

#[tokio::test]
async fn a_token_with_scopes_goes_through_the_gateway() {
    let (jira, seen) = fake_jira(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), &jira, FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let secrets = json!({"api_token": SCOPED_TOKEN});
    let (status, reply) = put_settings(&running, site(&jira), secrets).await;
    assert_eq!(status, 200, "{reply}");

    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(hello.account.unwrap().id.as_str(), "557058:zed");
    // The cloud id is asked for without the token.
    assert_eq!(
        calls(&seen),
        [
            ("/rest/api/3/myself".to_owned(), true),
            ("/_edge/tenant_info".to_owned(), false),
            (format!("/ex/jira/{CLOUD_ID}/rest/api/3/myself"), true),
        ]
    );
}

#[tokio::test]
async fn a_refused_token_asks_for_a_new_one() {
    let (jira, seen) = fake_jira(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(&daemon, dir.path(), &jira, FakeClock::default()).await;
    wait_for_hello(&daemon, |_| true).await;

    let secrets = json!({"api_token": "a-wrong-token"});
    let (status, _) = put_settings(&running, site(&jira), secrets).await;
    assert_eq!(status, 200);

    let hello = wait_for_hello(&daemon, |h| {
        h.message.as_deref()
            == Some("Jira refused the email and token: check both, and the token's scopes")
    })
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert!(hello.scopes.is_empty());
    assert_eq!(calls(&seen).len(), 3);
}

#[tokio::test]
async fn invalid_settings_are_refused_at_their_path() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = start(
        &daemon,
        dir.path(),
        "http://127.0.0.1:9",
        FakeClock::default(),
    )
    .await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, reply) = put_settings(
        &running,
        json!({"site": "https://jira.example.com", "email": "zed", "interval_minutes": 0}),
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
    assert_eq!(paths, ["site", "email", "interval_minutes"]);
}

#[tokio::test]
async fn an_outage_is_an_error_and_configure_tries_again_a_minute_later() {
    let (jira, seen) = fake_jira(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), &jira, clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let secrets = json!({"api_token": CLASSIC_TOKEN});
    let (status, _) = put_settings(&running, site(&jira), secrets).await;
    assert_eq!(status, 200);
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;
    let message = hello.message.unwrap();
    assert!(message.contains("HTTP 503"), "{message}");
    assert!(message.ends_with("Trying again in a minute"), "{message}");

    clock.advance(Duration::from_secs(60));
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(hello.account.unwrap().name.as_deref(), Some("Zed Ward"));
    assert_eq!(calls(&seen).len(), 2);
}

#[tokio::test]
async fn a_successful_reconfigure_cancels_the_stale_retry_timer() {
    let (jira, seen) = fake_jira(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), &jira, clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let secrets = json!({"api_token": CLASSIC_TOKEN});
    let (status, _) = put_settings(&running, site(&jira), secrets.clone()).await;
    assert_eq!(status, 200);
    wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;
    assert_eq!(calls(&seen).len(), 1);

    clock.advance(Duration::from_secs(5));
    let updated = json!({"site": jira, "email": EMAIL, "projects": ["pay", "ops"]});
    let (status, _) = put_settings(&running, updated, secrets).await;
    assert_eq!(status, 200);
    wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(calls(&seen).len(), 2);
    let ok_hellos = hellos(&daemon).len();

    // Advancing past the original 60s retry window must not trigger a spurious reconfigure.
    clock.advance(Duration::from_secs(60));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(calls(&seen).len(), 2);
    assert_eq!(hellos(&daemon).len(), ok_hellos);
}
