//! A fake Sentry with a few issues and their activity, shared by the tests.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, Seen, TOKEN};
use armageddon_proto::{Event, Secret, Timestamp, Window};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use reqwest::Url;
use sentry_bridge::SentryBridge;
use sentry_bridge::bridge::Session;
use sentry_bridge::client::{Organization, Project, Sentry, User};
use sentry_bridge::settings::Config;
use serde_json::{Value, json};
use tempfile::TempDir;

pub const SENTRY_TOKEN: &str = "test-sentry-token";
pub const WITHIN: Duration = Duration::from_secs(10);
pub const LATER: &str = "2026-12-15T10:15:00Z";

#[derive(Default)]
pub struct World {
    /// Each call: its method, path and decoded query.
    pub calls: Vec<String>,
    /// Answers every call whose path holds the text with this status.
    pub fail: Option<(&'static str, u16)>,
    /// Optional `Retry-After` header returned alongside `fail`.
    pub retry_after: Option<&'static str>,
    /// More open issues are assigned to the person than one page holds.
    pub more_assigned: bool,
    /// Each write: its method, path and body.
    pub writes: Vec<(String, String, Value)>,
}

pub type Shared = Arc<Mutex<World>>;

pub fn user(id: &str, username: &str, name: &str) -> Value {
    json!({"id": id, "username": username, "name": name, "email": format!("{username}@example.com")})
}

pub fn zed() -> Value {
    json!({"id": "42", "username": "zward", "name": "Zed Ward", "email": "zed@example.com"})
}

pub fn dana() -> Value {
    user("19", "dana", "Dana Kim")
}

fn issue(id: &str, short_id: &str, title: &str, project: (&str, &str)) -> Value {
    json!({
        "id": id, "shortId": short_id, "title": title,
        "permalink": format!("https://acme.sentry.io/issues/{id}/"),
        "project": {"id": project.0, "slug": project.1, "name": project.1},
        "assignedTo": null, "metadata": {}, "isBookmarked": false
    })
}

/// New in the window.
pub fn issue_4001() -> Value {
    let mut issue = issue(
        "4001",
        "PAYMENTS-API-1A",
        "TimeoutError: read timed out",
        ("101", "payments-api"),
    );
    let more = json!({
        "culprit": "payments.client in send", "level": "error",
        "status": "unresolved", "substatus": "new", "priority": "high",
        "count": "12", "userCount": 3, "isUnhandled": true,
        "firstSeen": "2026-12-15T09:55:00.123456Z", "lastSeen": "2026-12-15T09:58:00Z"
    });
    merge(&mut issue, more);
    issue
}

/// Regressed in the window, assigned to the person.
pub fn issue_4002() -> Value {
    let mut issue = issue(
        "4002",
        "PAYMENTS-API-0F",
        "KeyError: 'amount'",
        ("101", "payments-api"),
    );
    let more = json!({
        "culprit": "payments.billing in charge", "level": "error",
        "status": "unresolved", "substatus": "regressed", "priority": "medium",
        "count": "340", "userCount": 41,
        "firstSeen": "2026-11-01T08:00:00Z", "lastSeen": "2026-12-15T09:57:00Z",
        "assignedTo": {"type": "user", "id": "42", "name": "Zed Ward", "email": "zed@example.com"}
    });
    merge(&mut issue, more);
    issue
}

/// Ongoing: events in the window, and nothing to say.
pub fn issue_4003() -> Value {
    let mut issue = issue(
        "4003",
        "PAYMENTS-API-0C",
        "ConnectionError",
        ("101", "payments-api"),
    );
    let more = json!({
        "level": "warning", "status": "unresolved", "substatus": "ongoing",
        "count": "9001", "userCount": 120,
        "firstSeen": "2026-10-01T08:00:00Z", "lastSeen": "2026-12-15T09:59:00Z"
    });
    merge(&mut issue, more);
    issue
}

/// Resolved in the window, assigned to the person's team, in a project the bridge doesn't watch.
pub fn issue_4004() -> Value {
    let mut issue = issue("4004", "WEB-7", "TypeError: x is undefined", ("102", "web"));
    let more = json!({
        "level": "fatal", "status": "resolved", "count": 5, "userCount": 2,
        "firstSeen": "2026-12-01T08:00:00Z", "lastSeen": "2026-12-14T08:00:00Z",
        "assignedTo": {"type": "team", "id": "7", "name": "payments"}
    });
    merge(&mut issue, more);
    issue
}

fn merge(into: &mut Value, more: Value) {
    if let (Some(into), Value::Object(more)) = (into.as_object_mut(), more) {
        into.extend(more);
    }
}

pub fn activity(id: &str, kind: &str, by: Value, at: &str, data: Value) -> Value {
    json!({"id": id, "type": kind, "user": by, "sentry_app": null, "data": data, "dateCreated": at})
}

/// Newest first, as Sentry gives it.
pub fn activities_4002() -> Value {
    json!({"activity": [
        activity("9005", "note", dana(), "2026-12-15T09:56:00Z",
            json!({"text": "@zward this is back after PAY-42"})),
        activity("9004", "set_regression", Value::Null, "2026-12-15T09:54:00Z",
            json!({"version": "api@1.4.2"})),
        activity("9003", "assigned", dana(), "2026-12-15T09:52:00Z",
            json!({"assignee": "42", "assigneeType": "user", "assigneeEmail": "zed@example.com"})),
        activity("9002", "set_resolved", zed(), "2026-11-20T10:00:00Z", json!({})),
        activity("9001", "note", dana(), "2026-11-02T10:00:00Z", json!({"text": "Seen once, watching"})),
        activity("9000", "first_seen", Value::Null, "2026-11-01T08:00:00Z", json!({})),
    ]})
}

pub fn activities_4004() -> Value {
    json!({"activity": [
        activity("9102", "set_resolved_in_release", zed(), "2026-12-15T09:58:00Z",
            json!({"version": "web@2.0.0"})),
        activity("9101", "set_priority", Value::Null, "2026-12-15T09:51:00Z",
            json!({"priority": "high"})),
    ]})
}

/// 4002 as one issue: the list's fields and its releases.
pub fn issue_4002_detail() -> Value {
    let mut issue = issue_4002();
    let more = json!({
        "firstRelease": {"version": "api@1.2.0", "dateCreated": "2026-11-01T07:00:00Z"},
        "lastRelease": {"version": "api@1.4.2", "dateCreated": "2026-12-15T09:30:00Z"},
        "activity": [], "participants": [], "seenBy": []
    });
    merge(&mut issue, more);
    issue
}

/// 4002's latest event: a chain of two exceptions, a request and a user that stay out.
pub fn latest_event_4002() -> Value {
    json!({
        "id": "e2c1", "eventID": "e2c1f0d4a9b84c4e8f0a1b2c3d4e5f60",
        "dateCreated": "2026-12-15T09:57:00Z", "title": "KeyError: 'amount'",
        "tags": [
            {"key": "environment", "value": "production"},
            {"key": "release", "value": "api@1.4.2"},
            {"key": "user", "value": "email:payer@example.com"}
        ],
        "entries": [
            {"type": "exception", "data": {"values": [
                {"type": "ValueError", "value": "bad payload"},
                {"type": "KeyError", "value": "'amount'", "stacktrace": {"frames": [
                    {"filename": "flask/app.py", "function": "dispatch", "lineNo": 880, "inApp": false},
                    {"filename": "payments/billing.py", "function": "charge", "lineNo": 42, "inApp": true,
                     "context": [[41, "def charge(payload):"], [42, "    amount = payload['amount']"]]}
                ]}}
            ]}},
            {"type": "request", "data": {"url": "https://api.example.com/charge",
             "data": {"card": "4242424242424242"}}}
        ]
    })
}

/// The decoded query of a call.
fn pairs(query: &str) -> Vec<(String, String)> {
    let url = Url::parse(&format!("http://fake/?{query}")).unwrap();
    url.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// What the fake Sentry answers for a `GET`, and the cursor of its next page.
pub fn answer(
    more_assigned: bool,
    path: &str,
    query: &[(String, String)],
) -> Option<(Value, Option<&'static str>)> {
    let get = |key: &str| {
        query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let body = match path {
        "/api/0/users/me/" => zed(),
        "/api/0/organizations/acme/" => json!({"id": "7", "slug": "acme", "name": "Acme"}),
        "/api/0/projects/acme/payments-api/" => {
            json!({"id": "101", "slug": "payments-api", "name": "Payments API"})
        }
        "/api/0/organizations/acme/issues/" => {
            match (get("project"), get("query"), get("cursor")) {
                (Some("-1"), Some("TimeoutError"), _) => json!([issue_4001()]),
                (None, Some("assigned:[me,my_teams] KeyError"), _) => json!([issue_4002()]),
                (Some("101"), _, None) => {
                    return Some((json!([issue_4001(), issue_4002()]), Some("0:2:0")));
                }
                (Some("101"), _, Some("0:2:0")) => json!([issue_4003()]),
                (None, Some("assigned:[me,my_teams] is:unresolved"), _) => {
                    let next = more_assigned.then_some("0:50:0");
                    return Some((json!([issue_4002()]), next));
                }
                (None, Some("assigned:[me,my_teams] is:resolved"), _) => {
                    json!([issue_4004()])
                }
                _ => return None,
            }
        }
        "/api/0/organizations/acme/issues/4001/" => issue_4001(),
        "/api/0/organizations/acme/issues/4002/" => issue_4002_detail(),
        "/api/0/organizations/acme/issues/4002/events/latest/" => latest_event_4002(),
        "/api/0/organizations/acme/issues/4002/activities/" => activities_4002(),
        "/api/0/organizations/acme/issues/4004/" => issue_4004(),
        "/api/0/organizations/acme/issues/4004/activities/" => activities_4004(),
        _ => return None,
    };
    Some((body, None))
}

/// What the fake Sentry answers for a write, given the writes before it.
fn answer_write(path: &str, body: &Value, before: &[(String, String, Value)]) -> (u16, Value) {
    let issue = path
        .strip_prefix("/api/0/organizations/acme/issues/")
        .and_then(|rest| rest.split_once('/'));
    match issue {
        Some(("4001" | "4002" | "4004", "comments/")) => {
            // Sentry refuses the same comment from the same user within an hour.
            if before.iter().any(|(_, p, b)| p == path && b == body) {
                let detail = "You have already posted that comment.";
                return (400, json!({ "detail": detail }));
            }
            let id = format!("95{:02}", before.len() + 1);
            let at = "2026-12-15T10:01:00Z";
            (201, activity(&id, "note", zed(), at, body.clone()))
        }
        Some(("4001" | "4002" | "4004", "")) => {
            if body["assignedTo"] == "user:99" {
                let refusal = json!({"assignedTo": ["Cannot assign to non-team member"]});
                return (400, refusal);
            }
            (200, body.clone())
        }
        _ => (
            404,
            json!({"detail": "The requested resource does not exist"}),
        ),
    }
}

pub async fn serve(
    State(world): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    let path = uri.path().to_owned();
    let query = pairs(uri.query().unwrap_or_default());
    let shown: Vec<String> = query.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let (fail, retry_after, more_assigned) = {
        let mut world = world.lock().unwrap();
        world
            .calls
            .push(format!("{method} {path}?{}", shown.join("&")));
        (world.fail, world.retry_after, world.more_assigned)
    };
    let mut out = HeaderMap::new();
    if let Some((part, status)) = fail
        && path.contains(part)
    {
        if let Some(retry_after) = retry_after {
            out.insert(header::RETRY_AFTER, HeaderValue::from_static(retry_after));
        }
        return (StatusCode::from_u16(status).unwrap(), out, "{}".into());
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if auth != Some(&format!("Bearer {SENTRY_TOKEN}")) {
        return (StatusCode::UNAUTHORIZED, out, "{}".into());
    }
    if method != Method::GET {
        let body: Value = serde_json::from_str(&body).unwrap();
        let mut world = world.lock().unwrap();
        let (status, answer) = answer_write(&path, &body, &world.writes);
        world.writes.push((method.to_string(), path, body));
        return (
            StatusCode::from_u16(status).unwrap(),
            out,
            answer.to_string(),
        );
    }
    match answer(more_assigned, &path, &query) {
        Some((body, next)) => {
            if let Some(cursor) = next {
                let link = format!(
                    "<http://fake{path}?cursor={cursor}>; rel=\"next\"; results=\"true\"; cursor=\"{cursor}\""
                );
                out.insert(header::LINK, HeaderValue::from_str(&link).unwrap());
            }
            (StatusCode::OK, out, body.to_string())
        }
        None => (StatusCode::NOT_FOUND, out, "{}".into()),
    }
}

pub async fn fake_sentry(world: Shared) -> String {
    let app = Router::new().fallback(serve).with_state(world);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

pub async fn session(world: &Shared) -> Session {
    let base_url = Url::parse(&fake_sentry(world.clone()).await).unwrap();
    let token = Secret::new(SENTRY_TOKEN);
    Session {
        sentry: Sentry::new(&base_url, token.clone(), 600).unwrap(),
        me: User {
            id: "42".into(),
            name: "Zed Ward".into(),
            username: "zward".into(),
        },
        organization: Organization {
            id: "7".into(),
            slug: "acme".into(),
            name: "Acme".into(),
        },
        projects: vec![Project {
            id: "101".into(),
            slug: "payments-api".into(),
            name: "Payments API".into(),
        }],
        config: Config {
            base_url,
            organization: "acme".into(),
            token,
            projects: vec!["payments-api".into()],
            environments: vec!["production".into()],
            interval_minutes: 5,
            budget_per_min: 600,
        },
    }
}

pub fn calls(world: &Shared) -> Vec<String> {
    world.lock().unwrap().calls.clone()
}

pub fn window() -> Window {
    let at = |s: &str| Timestamp::parse(s).unwrap();
    Window::new(at("2026-12-15T09:50:00Z"), at("2026-12-15T10:00:00Z")).unwrap()
}

pub fn complete(scanned: Scanned) -> Vec<Event> {
    match scanned {
        Scanned::Complete(events) => events,
        other => panic!("not complete: {other:?}"),
    }
}

pub fn ids(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .map(|e| (e.kind.as_str().to_owned(), e.id.as_str().to_owned()))
        .collect()
}

pub fn pairs_of(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(k, i)| ((*k).to_owned(), (*i).to_owned()))
        .collect()
}

pub fn json_of(event: &Event) -> Value {
    serde_json::to_value(event).unwrap()
}

pub fn find(events: &[Event], id: &str) -> Value {
    json_of(events.iter().find(|e| e.id.as_str() == id).unwrap())
}

pub async fn put_settings(base: &str, values: Value, secrets: Value) -> u16 {
    let http = reqwest::Client::new();
    let url = format!("{base}/v1/settings");
    let current = http.get(&url).bearer_auth(TOKEN).send().await.unwrap();
    let current: Value = serde_json::from_slice(&current.bytes().await.unwrap()).unwrap();
    let body = json!({"base_revision": current["revision"], "values": values, "secrets": secrets});
    let response = http
        .put(&url)
        .bearer_auth(TOKEN)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    response.status().as_u16()
}

pub fn reports(seen: &[Seen]) -> Vec<(usize, Value)> {
    seen.iter()
        .enumerate()
        .filter(|(_, s)| s.path == "/v1/scans")
        .flat_map(|(i, s)| {
            let scans = s.body["scans"].as_array().cloned().unwrap_or_default();
            scans.into_iter().map(move |r| (i, r))
        })
        .collect()
}

/// A configured bridge whose first scans are done.
pub struct Started {
    pub world: Shared,
    pub daemon: FakeDaemon,
    pub clock: FakeClock,
    pub base: String,
    _running: Running,
    _dir: TempDir,
}

pub async fn start() -> Started {
    let world = Shared::default();
    let sentry = fake_sentry(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(Timestamp::parse("2026-12-15T10:00:00Z").unwrap());
    let running = Sdk::new(SentryBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(clock.clone())
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running
        .base_url()
        .endpoint("")
        .trim_end_matches('/')
        .to_owned();
    let values = json!({
        "base_url": sentry, "organization": "acme", "projects": ["payments-api"],
        "request_budget_per_min": 600
    });
    let status = put_settings(&base, values, json!({"token": SENTRY_TOKEN})).await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 2)
        .await;
    Started {
        world,
        daemon,
        clock,
        base,
        _running: running,
        _dir: dir,
    }
}

impl Started {
    /// The outcome pushed for `key` (a request id or an action key), once it is.
    pub async fn outcome(&self, key: &str) -> Value {
        let find = |outcomes: Vec<Value>| {
            outcomes
                .into_iter()
                .find(|o| o["request_id"] == key || o["idempotency_key"] == key)
        };
        self.daemon
            .wait_for(WITHIN, |_| find(self.daemon.outcomes()).is_some())
            .await;
        find(self.daemon.outcomes()).unwrap()
    }

    /// `POST` to the bridge: the status and the body.
    pub async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}{path}", self.base))
            .bearer_auth(TOKEN)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = response.bytes().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }
}
