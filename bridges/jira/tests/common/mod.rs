//! A fake Jira with a few issues, edits and comments, shared by the tests.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, Seen, TOKEN};
use armageddon_proto::{Event, Secret, Timestamp, Window};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use jira_bridge::JiraBridge;
use jira_bridge::bridge::Session;
use jira_bridge::client::Jira;
use jira_bridge::settings::Config;
use reqwest::Url;
use serde_json::{Value, json};
use tempfile::TempDir;

pub const EMAIL: &str = "zed@example.com";
pub const API_TOKEN: &str = "classic-test-token";
/// `Basic` and base64 of the email, a colon and the token.
pub const AUTH: &str = "Basic emVkQGV4YW1wbGUuY29tOmNsYXNzaWMtdGVzdC10b2tlbg==";
pub const SITE: &str = "https://example.atlassian.net/";
pub const ZED: &str = "557058:zed";
pub const DANA: &str = "557058:dana";
pub const PRIYA: &str = "557058:priya";
pub const WITHIN: Duration = Duration::from_secs(10);
/// A request deadline after the fake clock's time.
pub const LATER: &str = "2026-12-15T10:15:00Z";

#[derive(Default)]
pub struct World {
    pub calls: Vec<String>,
    /// Each write: its method, its path and its body.
    pub writes: Vec<(String, String, Value)>,
    /// Answers every call whose path holds the text with this status.
    pub fail: Option<(&'static str, u16)>,
    /// Optional `Retry-After` header sent alongside a `fail` answer.
    pub retry_after: Option<String>,
}

pub type Shared = Arc<Mutex<World>>;

pub fn user(id: &str, name: &str) -> Value {
    json!({"accountId": id, "displayName": name, "accountType": "atlassian", "active": true})
}

pub fn zed() -> Value {
    user(ZED, "Zed Ward")
}

pub fn dana() -> Value {
    user(DANA, "Dana Kim")
}

pub fn sam() -> Value {
    user("557058:sam", "Sam Patel")
}

pub fn priya() -> Value {
    user(PRIYA, "Priya Nair")
}

pub fn bot() -> Value {
    json!({"accountId": "557058:auto", "displayName": "Automation for Jira", "accountType": "app"})
}

pub fn text(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

pub fn mention(id: &str, name: &str) -> Value {
    json!({"type": "mention", "attrs": {"id": id, "text": format!("@{name}")}})
}

pub fn doc(paragraphs: Vec<Value>) -> Value {
    let content: Vec<Value> = paragraphs
        .into_iter()
        .map(|p| json!({"type": "paragraph", "content": p}))
        .collect();
    json!({"type": "doc", "version": 1, "content": content})
}

pub fn pay_42() -> Value {
    json!({
        "id": "10042", "key": "PAY-42",
        "fields": {
            "summary": "Refund rounding",
            "status": {"name": "In Progress"},
            "priority": {"name": "High"},
            "issuetype": {"name": "Task"},
            "assignee": zed(), "reporter": dana(), "creator": dana(),
            "project": {"key": "PAY", "name": "Payments"},
            "labels": ["refunds"],
            "duedate": "2026-12-20",
            "created": "2026-12-10T08:00:00.000+0000",
            "updated": "2026-12-15T09:57:00.000+0000",
            "description": doc(vec![json!([text("Partial refunds round half up.")])])
        }
    })
}

pub fn pay_57() -> Value {
    json!({
        "id": "10057", "key": "PAY-57",
        "fields": {
            "summary": "Refund webhook retries",
            "status": {"name": "To Do"},
            "priority": {"name": "Medium"},
            "issuetype": {"name": "Sub-task"},
            "assignee": zed(), "reporter": dana(), "creator": dana(),
            "project": {"key": "PAY"},
            "parent": {"key": "PAY-42"},
            "labels": [],
            "created": "2026-12-15T09:56:00.000+0000",
            "updated": "2026-12-15T09:59:00.000+0000",
            "description": doc(vec![json!([text("Retry with backoff, as CHK-311 did.")])])
        }
    })
}

pub fn chk_311() -> Value {
    json!({
        "id": "20311", "key": "CHK-311",
        "fields": {
            "summary": "3DS challenge times out under load",
            "status": {"name": "In Review"},
            "issuetype": {"name": "Bug"},
            "assignee": priya(), "reporter": priya(),
            "project": {"key": "CHK"},
            "labels": [],
            "created": "2026-12-12T08:00:00.000+0000",
            "updated": "2026-12-15T09:58:00.000+0000"
        }
    })
}

fn history(id: &str, by: Value, at: &str, items: Value) -> Value {
    json!({"id": id, "author": by, "created": at, "items": items})
}

fn item(
    field: &str,
    from: Option<&str>,
    from_string: &str,
    to: Option<&str>,
    to_string: &str,
) -> Value {
    json!({
        "field": field, "fieldtype": "jira", "fieldId": field,
        "from": from, "fromString": from_string, "to": to, "toString": to_string
    })
}

/// PAY-42 has 152 edits: 150 old ones, then two in the window.
fn pay_42_history(i: u64) -> Value {
    match i {
        150 => history(
            "40230",
            zed(),
            "2026-12-15T09:52:00.000+0000",
            json!([
                item("status", Some("10000"), "To Do", Some("3"), "In Progress"),
                {"field": "Rank", "fieldtype": "custom", "fieldId": "customfield_10019",
                 "fromString": "", "toString": "Ranked higher"}
            ]),
        ),
        151 => history(
            "40240",
            dana(),
            "2026-12-15T09:55:00.000+0000",
            json!([
                item("priority", Some("3"), "Medium", Some("2"), "High"),
                item("labels", None, "", None, "refunds"),
                item(
                    "description",
                    None,
                    "Round half up.",
                    None,
                    "Partial refunds round half up."
                ),
            ]),
        ),
        old => history(
            &(30_000 + old).to_string(),
            dana(),
            "2026-12-01T10:00:00.000+0000",
            json!([item("labels", None, "", None, "x")]),
        ),
    }
}

fn chk_311_histories() -> Vec<Value> {
    vec![
        history(
            "40280",
            priya(),
            // 09:53 UTC, in Jira's form for another time zone.
            "2026-12-15T11:53:00.000+0200",
            json!([
                item("status", Some("3"), "In Progress", Some("4"), "In Review"),
                item("assignee", Some(ZED), "Zed Ward", Some(PRIYA), "Priya Nair"),
            ]),
        ),
        history(
            "40281",
            dana(),
            "2026-12-15T09:58:00.000+0000",
            json!([item(
                "description",
                None,
                "Timeouts at peak.",
                None,
                "Timeouts at peak. [~accountid:557058:zed] is it the pool change?"
            )]),
        ),
    ]
}

fn comment(id: &str, by: Value, at: &str, body: Value) -> Value {
    json!({"id": id, "author": by, "created": at, "updated": at, "body": body})
}

/// Each issue's comments, newest first.
fn comments(key: &str) -> Vec<Value> {
    match key {
        "PAY-42" => {
            let link = json!({"type": "text", "text": "the MR", "marks": [{"type": "link",
                "attrs": {"href": "https://gitlab.example.com/pay/api/-/merge_requests/123"}}]});
            vec![
                comment(
                    "10288",
                    sam(),
                    "2026-12-15T09:57:00.000+0000",
                    doc(vec![json!([text(
                        "pay/api!123 looks right to me, one nit on the test names."
                    )])]),
                ),
                comment(
                    "10260",
                    dana(),
                    "2026-12-15T09:54:00.000+0000",
                    doc(vec![json!([
                        mention(ZED, "Zed Ward"),
                        text(" can you check the rounding in "),
                        link,
                        text("?")
                    ])]),
                ),
                comment(
                    "10231",
                    dana(),
                    "2026-12-15T09:30:00.000+0000",
                    doc(vec![json!([text("Finance confirmed half to even.")])]),
                ),
            ]
        }
        "PAY-57" => vec![comment(
            "10301",
            bot(),
            "2026-12-15T09:59:00.000+0000",
            doc(vec![json!([text("Added to sprint 12.")])]),
        )],
        _ => Vec::new(),
    }
}

/// One query parameter, decoded.
pub fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| decode(value))
    })
}

fn decode(text: &str) -> String {
    let bytes = text.replace('+', " ").into_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(std::str::from_utf8(hex).unwrap(), 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn number(query: &str, name: &str) -> u64 {
    param(query, name).unwrap().parse().unwrap()
}

/// What the fake Jira answers for `path?query`.
pub fn answer(path: &str, query: &str) -> Option<Value> {
    let api = path.strip_prefix("/rest/api/3/")?;
    let body = match api {
        "myself" => zed(),
        "search/jql" => {
            let jql = param(query, "jql")?;
            let next = param(query, "nextPageToken");
            if jql.contains("text ~ \"refund") {
                json!({"issues": [pay_57(), pay_42()], "isLast": true})
            } else if jql.starts_with("assignee = currentUser()")
                || jql.starts_with("project = \"PAY\"")
            {
                match next.as_deref() {
                    None => {
                        json!({"issues": [pay_42()], "nextPageToken": "page-2", "isLast": false})
                    }
                    Some("page-2") => json!({"issues": [pay_57()], "isLast": true}),
                    Some(_) => return None,
                }
            } else if jql.starts_with("watcher = currentUser()") {
                json!({"issues": [pay_42(), chk_311()], "isLast": true})
            } else {
                json!({"issues": [], "isLast": true})
            }
        }
        _ => {
            let rest = api.strip_prefix("issue/")?;
            let Some((key, what)) = rest.split_once('/') else {
                return match rest {
                    "PAY-42" => Some(pay_42()),
                    "PAY-57" => Some(pay_57()),
                    "CHK-311" => Some(chk_311()),
                    _ => None,
                };
            };
            if what == "transitions" {
                assert_eq!(
                    param(query, "expand").as_deref(),
                    Some("transitions.fields")
                );
                return Some(json!({"transitions": transitions(key)?}));
            }
            let (start, count) = (number(query, "startAt"), number(query, "maxResults"));
            match what {
                "changelog" => {
                    let all: Vec<Value> = match key {
                        "PAY-42" => (0..152).map(pay_42_history).collect(),
                        "CHK-311" => chk_311_histories(),
                        "PAY-57" => Vec::new(),
                        _ => return None,
                    };
                    page(&all, start, count, "values")
                }
                "comment" if param(query, "orderBy").as_deref() == Some("-created") => {
                    page(&comments(key), start, count, "comments")
                }
                _ => return None,
            }
        }
    };
    Some(body)
}

fn transition(id: &str, name: &str, to: &str, screen: bool) -> Value {
    let fields = if screen {
        json!({"comment": {"required": false, "name": "Comment"}})
    } else {
        json!({})
    };
    json!({"id": id, "name": name, "to": {"id": "1", "name": to}, "hasScreen": screen, "fields": fields})
}

/// The moves each issue offers now.
fn transitions(key: &str) -> Option<Vec<Value>> {
    Some(match key {
        "PAY-42" => vec![
            transition("21", "Send to review", "In Review", false),
            transition("31", "Done (2)", "Done", true),
            transition("11", "Back to To Do", "To Do", false),
        ],
        "PAY-57" => vec![
            transition("51", "Start", "In Progress", false),
            transition("41", "Won't do", "Done", false),
            transition("42", "Finish", "Done", false),
        ],
        "CHK-311" => Vec::new(),
        _ => return None,
    })
}

/// What the fake Jira answers to the `n`th write.
pub fn answer_write(path: &str, body: &Value, n: usize) -> Option<(u16, Value)> {
    let rest = path.strip_prefix("/rest/api/3/issue/")?;
    let (key, what) = rest.split_once('/')?;
    transitions(key)?;
    match what {
        "comment" => Some((
            201,
            json!({
                "id": (10_399 + n).to_string(), "author": zed(),
                "created": "2026-12-15T10:00:01.000+0000", "body": body["body"]
            }),
        )),
        "transitions" => Some((204, Value::Null)),
        "assignee" if body["accountId"] == "557058:nobody" => Some((
            400,
            json!({"errorMessages": [], "errors": {
                "assignee": "User '557058:nobody' cannot be assigned issues."
            }}),
        )),
        "assignee" => Some((204, Value::Null)),
        _ => None,
    }
}

fn page(all: &[Value], start: u64, count: u64, name: &str) -> Value {
    let items: Vec<Value> = all
        .iter()
        .skip(start as usize)
        .take(count as usize)
        .cloned()
        .collect();
    let last = start + items.len() as u64 >= all.len() as u64;
    json!({"startAt": start, "maxResults": count, "total": all.len(), "isLast": last, name: items})
}

pub async fn serve(
    State(world): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let (fail, retry_after) = {
        let mut world = world.lock().unwrap();
        world.calls.push(format!("{method} {path}?{query}"));
        (world.fail, world.retry_after.clone())
    };
    if let Some((part, status)) = fail
        && path.contains(part)
    {
        let mut reply_headers = HeaderMap::new();
        if let Some(value) = retry_after {
            reply_headers.insert(header::RETRY_AFTER, value.parse().unwrap());
        }
        return (
            StatusCode::from_u16(status).unwrap(),
            reply_headers,
            "{}".into(),
        );
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if auth != Some(AUTH) {
        return (StatusCode::UNAUTHORIZED, HeaderMap::new(), "{}".into());
    }
    if method != Method::GET {
        let body: Value = serde_json::from_str(&body).unwrap();
        let mut world = world.lock().unwrap();
        world
            .writes
            .push((method.to_string(), path.clone(), body.clone()));
        let n = world.writes.len();
        return match answer_write(&path, &body, n) {
            Some((status, answer)) => (
                StatusCode::from_u16(status).unwrap(),
                HeaderMap::new(),
                answer.to_string(),
            ),
            None => (StatusCode::NOT_FOUND, HeaderMap::new(), "{}".into()),
        };
    }
    match answer(&path, &query) {
        Some(body) => (StatusCode::OK, HeaderMap::new(), body.to_string()),
        None => (StatusCode::NOT_FOUND, HeaderMap::new(), "{}".into()),
    }
}

pub async fn fake_jira(world: Shared) -> String {
    let app = Router::new().fallback(serve).with_state(world);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// A session on the fake Jira, whose links name the site `SITE`.
pub async fn session(world: &Shared) -> Arc<Session> {
    let fake = Url::parse(&fake_jira(world.clone()).await).unwrap();
    let token = Secret::new(API_TOKEN);
    let (jira, me) = Jira::connect(&fake, &fake, EMAIL, token.clone(), 600)
        .await
        .unwrap();
    world.lock().unwrap().calls.clear();
    Arc::new(Session::new(
        jira,
        me,
        Config {
            site: Url::parse(SITE).unwrap(),
            email: EMAIL.into(),
            token,
            projects: vec!["PAY".into()],
            interval_minutes: 5,
            budget_per_min: 600,
        },
    ))
}

pub fn at(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

pub fn window() -> Window {
    Window::new(at("2026-12-15T09:50:00Z"), at("2026-12-15T10:00:00Z")).unwrap()
}

pub fn now() -> Timestamp {
    at("2026-12-15T10:00:00Z")
}

pub fn calls(world: &Shared) -> Vec<String> {
    world.lock().unwrap().calls.clone()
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

pub fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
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

/// The bridge, run by the SDK against the fake Jira, after its first scans.
pub struct Started {
    pub world: Shared,
    pub daemon: FakeDaemon,
    pub base: String,
    /// The fake Jira's URL, which is the bridge's site.
    pub jira: String,
    _running: Running,
    _dir: TempDir,
}

pub async fn start() -> Started {
    let world = Shared::default();
    let jira = fake_jira(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let bridge = JiraBridge::with_gateway(Url::parse(&jira).unwrap());
    let running = Sdk::new(bridge, testing::env(&daemon.url, dir.path()))
        .clock(clock)
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running
        .base_url()
        .endpoint("")
        .trim_end_matches('/')
        .to_owned();
    let values = json!({"site": jira, "email": EMAIL, "projects": ["PAY"]});
    let status = put_settings(&base, values, json!({"api_token": API_TOKEN})).await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 3)
        .await;
    Started {
        world,
        daemon,
        base,
        jira,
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
