//! Configure, against a fake Sentry and the SDK's fake daemon.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{BridgeState, Hello};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use sentry_bridge::SentryBridge;
use serde_json::{Value, json};

const SENTRY_TOKEN: &str = "test-sentry-token";
/// An organization token: Sentry takes it, but it has no user.
const ORG_TOKEN: &str = "test-org-token";
const WAIT: Duration = Duration::from_secs(10);

/// The path of each call the fake Sentry got.
type Calls = Arc<Mutex<Vec<String>>>;

/// A Sentry with one user, the organization `acme` and its project `payments-api`. It answers
/// 503 to the first `fail_first` calls.
async fn fake_sentry(fail_first: usize) -> (String, Calls) {
    async fn answer(
        State((fail_first, calls)): State<(usize, Calls)>,
        uri: Uri,
        headers: HeaderMap,
    ) -> Response {
        let path = uri.path().to_owned();
        let n = {
            let mut calls = calls.lock().unwrap();
            calls.push(path.clone());
            calls.len()
        };
        if n <= fail_first {
            return (StatusCode::SERVICE_UNAVAILABLE, "{}").into_response();
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let org_token = auth == Some(&format!("Bearer {ORG_TOKEN}"));
        if auth != Some(&format!("Bearer {SENTRY_TOKEN}")) && !org_token {
            let body = json!({"detail": "Invalid token"});
            return (StatusCode::UNAUTHORIZED, body.to_string()).into_response();
        }
        let body = match path.as_str() {
            "/api/0/users/me/" if !org_token => json!({
                "id": "42", "name": "Zed Ward",
                "username": "zed@example.com", "email": "zed@example.com"
            }),
            "/api/0/organizations/acme/" => json!({"id": "7", "slug": "acme", "name": "Acme"}),
            "/api/0/projects/acme/payments-api/" => {
                json!({"id": "101", "slug": "payments-api", "name": "Payments API"})
            }
            "/api/0/projects/acme/old-name/" => {
                let to = [(header::LOCATION, "/api/0/projects/acme/new-name/")];
                return (StatusCode::FOUND, to, "").into_response();
            }
            _ => {
                let body = json!({"detail": "The requested resource does not exist"});
                return (StatusCode::NOT_FOUND, body.to_string()).into_response();
            }
        };
        (StatusCode::OK, body.to_string()).into_response()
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

/// The calls configure made. Scans start once it is done, and list issues.
fn calls(calls: &Calls) -> Vec<String> {
    let calls = calls.lock().unwrap();
    calls
        .iter()
        .filter(|path| !path.contains("/issues/"))
        .cloned()
        .collect()
}

async fn start(daemon: &FakeDaemon, dir: &std::path::Path, clock: FakeClock) -> Running {
    Sdk::new(SentryBridge::new(), testing::env(&daemon.url, dir))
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

async fn wait_for_message(daemon: &FakeDaemon, message: &str) -> Hello {
    wait_for_hello(daemon, |h| h.message.as_deref() == Some(message)).await
}

/// A running bridge that said its first hello.
async fn started(daemon: &FakeDaemon, dir: &std::path::Path) -> Running {
    let running = start(daemon, dir, FakeClock::default()).await;
    wait_for_hello(daemon, |_| true).await;
    running
}

fn settings(sentry: &str, org: &str, projects: &[&str]) -> Value {
    json!({"base_url": sentry, "organization": org, "projects": projects})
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
        Some("Set the organization and a token")
    );
    assert!(hello.scopes.is_empty());
    assert!(hello.settings_schema.is_some());
}

#[tokio::test]
async fn with_a_good_token_it_announces_the_account_and_scopes() {
    let (sentry, seen) = fake_sentry(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = started(&daemon, dir.path()).await;

    let (status, reply) = put_settings(
        &running,
        settings(&sentry, "acme", &["payments-api"]),
        json!({"token": SENTRY_TOKEN}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");

    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    let account = hello.account.clone().unwrap();
    assert_eq!(account.id.as_str(), "42");
    assert_eq!(account.name.as_deref(), Some("Zed Ward"));
    assert_eq!(account.display_name.as_deref(), Some("Zed Ward"));
    let scopes: Vec<(&str, &str, &str, Option<u32>)> = hello
        .scopes
        .iter()
        .map(|s| {
            (
                s.id.as_str(),
                s.label.as_str(),
                s.kind.as_str(),
                s.interval_seconds,
            )
        })
        .collect();
    assert_eq!(
        scopes,
        [
            ("assigned", "Assigned to me", "assignee", Some(300)),
            ("project:payments-api", "payments-api", "project", Some(300)),
        ]
    );
    assert_eq!(
        calls(&seen),
        [
            "/api/0/users/me/",
            "/api/0/organizations/acme/",
            "/api/0/projects/acme/payments-api/"
        ]
    );
    let hello = serde_json::to_string(&hello).unwrap();
    assert!(!hello.contains("zed@example.com"), "{hello}");
}

#[tokio::test]
async fn a_refused_token_asks_for_a_new_one() {
    let (sentry, _) = fake_sentry(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = started(&daemon, dir.path()).await;

    let (status, _) = put_settings(
        &running,
        settings(&sentry, "acme", &[]),
        json!({"token": "a-wrong-token"}),
    )
    .await;
    assert_eq!(status, 200);

    let hello = wait_for_message(&daemon, "Sentry refused the token: set a new one").await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert!(hello.scopes.is_empty());
}

#[tokio::test]
async fn an_organization_token_is_refused_for_having_no_user() {
    let (sentry, _) = fake_sentry(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = started(&daemon, dir.path()).await;

    put_settings(
        &running,
        settings(&sentry, "acme", &[]),
        json!({"token": ORG_TOKEN}),
    )
    .await;

    let hello = wait_for_message(
        &daemon,
        "No Sentry user for this token here: check the Sentry URL, \
         and use a personal token, not an organization token",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
}

#[tokio::test]
async fn an_unknown_organization_or_project_asks_to_fix_it() {
    let (sentry, _) = fake_sentry(0).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = started(&daemon, dir.path()).await;
    let token = json!({"token": SENTRY_TOKEN});

    put_settings(&running, settings(&sentry, "nope", &[]), token.clone()).await;
    let hello = wait_for_message(
        &daemon,
        "Sentry has no organization nope, or you are not in it",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);

    put_settings(&running, settings(&sentry, "acme", &["web"]), token.clone()).await;
    let hello = wait_for_message(
        &daemon,
        "Sentry has no project web in acme: check the projects",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);

    put_settings(&running, settings(&sentry, "acme", &["old-name"]), token).await;
    let hello = wait_for_message(
        &daemon,
        "Sentry moved the project old-name: set its new slug",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
}

#[tokio::test]
async fn invalid_settings_are_refused_at_their_path() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = started(&daemon, dir.path()).await;

    let (status, reply) = put_settings(
        &running,
        json!({
            "base_url": "http://sentry.example.com",
            "organization": "Acme Corp",
            "environments": ["prod eu"],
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
    assert_eq!(
        paths,
        [
            "base_url",
            "organization",
            "environments[0]",
            "interval_minutes"
        ]
    );
}

#[tokio::test]
async fn an_outage_is_an_error_and_configure_tries_again_a_minute_later() {
    let (sentry, seen) = fake_sentry(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        settings(&sentry, "acme", &[]),
        json!({"token": SENTRY_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;
    let message = hello.message.unwrap();
    assert!(message.contains("HTTP 503"), "{message}");
    assert!(message.ends_with("Trying again in a minute"), "{message}");

    clock.advance(Duration::from_secs(60));
    let hello = wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(hello.account.unwrap().name.as_deref(), Some("Zed Ward"));
    assert_eq!(
        calls(&seen),
        [
            "/api/0/users/me/",
            "/api/0/users/me/",
            "/api/0/organizations/acme/"
        ]
    );
}

#[tokio::test]
async fn a_successful_reconfigure_cancels_any_pending_retry_timer() {
    let (sentry, seen) = fake_sentry(1).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual();
    let running = start(&daemon, dir.path(), clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;

    let (status, _) = put_settings(
        &running,
        settings(&sentry, "acme", &[]),
        json!({"token": SENTRY_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    wait_for_hello(&daemon, |h| h.state == BridgeState::Error).await;

    // 5s later, update settings so configure succeeds before the 60s retry timer fires.
    clock.advance(Duration::from_secs(5));
    let (status, _) = put_settings(
        &running,
        settings(&sentry, "acme", &["payments-api"]),
        json!({"token": SENTRY_TOKEN}),
    )
    .await;
    assert_eq!(status, 200);
    wait_for_hello(&daemon, |h| h.state == BridgeState::Ok).await;

    let expected_calls = vec![
        "/api/0/users/me/".to_owned(),
        "/api/0/users/me/".to_owned(),
        "/api/0/organizations/acme/".to_owned(),
        "/api/0/projects/acme/payments-api/".to_owned(),
    ];
    assert_eq!(calls(&seen), expected_calls);
    let hellos_before = hellos(&daemon).len();

    // Advance past the original 60s retry window; the cancelled timer must not fire.
    clock.advance(Duration::from_secs(60));
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(calls(&seen), expected_calls);
    assert_eq!(hellos(&daemon).len(), hellos_before);
}

#[tokio::test]
async fn hello_declares_descriptions_open_preconditions_and_unconfigured_check() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let running = started(&daemon, dir.path()).await;

    let hello = wait_for_hello(&daemon, |_| true).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());

    let expected_preconditions = [
        "exists",
        "ticket_status",
        "sentry.exists",
        "sentry.ticket_status",
    ];
    for kind in ["ticket.comment", "ticket.transition", "ticket.assign"] {
        let decl = hello
            .action_kinds
            .iter()
            .find(|a| a.kind.as_str() == kind)
            .unwrap();
        assert!(
            decl.description
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty()),
            "{kind} missing description"
        );
        let names: Vec<&str> = decl.preconditions.iter().map(|p| p.as_str()).collect();
        assert_eq!(names, expected_preconditions, "{kind}");
    }

    for kind in ["object", "thread", "search"] {
        let decl = hello
            .request_kinds
            .iter()
            .find(|r| r.kind.as_str() == kind)
            .unwrap();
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
        .find(|p| p.name.as_str() == "sentry.exists")
        .unwrap();
    assert_eq!(
        exists
            .for_actions
            .iter()
            .map(|k| k.as_str())
            .collect::<Vec<_>>(),
        ["ticket.comment", "ticket.transition", "ticket.assign"]
    );
    assert_eq!(exists.about, "The Sentry issue still exists");
    assert!(exists.default);
    let exists_params = exists.params.as_ref().unwrap();
    assert!(exists_params["properties"]["ticket"].is_object());
    assert!(exists_params["properties"]["exists"].is_object());

    let status = hello
        .preconditions
        .iter()
        .find(|p| p.name.as_str() == "sentry.ticket_status")
        .unwrap();
    assert_eq!(
        status
            .for_actions
            .iter()
            .map(|k| k.as_str())
            .collect::<Vec<_>>(),
        ["ticket.comment", "ticket.transition", "ticket.assign"]
    );
    assert_eq!(status.about, "The Sentry issue is still in this status");
    assert!(status.default);
    let status_params = status.params.as_ref().unwrap();
    assert!(status_params["properties"]["ticket"].is_object());
    assert!(status_params["properties"]["status"].is_object());

    // POST /v1/check works when unconfigured for empty and unknown preconditions.
    let url = running.base_url().endpoint("/v1/check");
    let (code, body) = call(
        reqwest::Method::POST,
        url.clone(),
        Some(json!({"preconditions": {}})),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["status"], "ok");

    let (code, body) = call(
        reqwest::Method::POST,
        url.clone(),
        Some(json!({"preconditions": {"unknown.check": true}})),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["status"], "unsupported");
    assert_eq!(body["precondition"], "unknown.check");

    let (code, body) = call(
        reqwest::Method::POST,
        url,
        Some(json!({"preconditions": {"sentry.exists": {"ticket": "sentry:issue:4002"}}})),
    )
    .await;
    assert_eq!(code, 503, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");
}
