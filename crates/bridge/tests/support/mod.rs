//! What the SDK's tests share: a fake daemon serving SPEC §8 with scripted answers, a virtual
//! clock, a small bridge, and the SDK's log read back.

// Each test file uses part of this.
#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_bridge::Pacer;
use armageddon_bridge::sdk::{
    Bridge, Clock, Configured, CrashPoint, Ctx, Describe, Env, Level, Log, Options, Running, Sdk,
    Settings, Token,
};
use armageddon_proto::error::Problem;
use armageddon_proto::hello::Scope;
use armageddon_proto::{Event, Timestamp};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

pub const TOKEN: &str = "armb_test-token-q8Hk2vXyZ0123456789abcdefghijklmn";
pub const SECRET: &str = "xoxp-the-secret-value-0451";

/// One call the fake daemon received.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
    pub protocol: Option<String>,
    pub body: Value,
}

impl Seen {
    pub fn call(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    /// The ids of a `POST /v1/events` body.
    pub fn event_ids(&self) -> Vec<String> {
        self.body["events"]
            .as_array()
            .map(|events| {
                events
                    .iter()
                    .map(|e| e["id"].as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// How the fake daemon answers a call.
#[derive(Clone, Debug)]
pub enum Reply {
    /// SPEC's success for the endpoint.
    Default,
    Json(u16, Value),
    /// A status with a §16 error body, and `Retry-After` when given.
    Error(u16, &'static str, Option<u64>),
    /// A status and a body that isn't the daemon's.
    Raw(u16, &'static str),
    /// Never answers.
    Hang,
}

type Script = dyn FnMut(&Seen, usize) -> Reply + Send;

struct Daemon {
    seen: Mutex<Vec<Seen>>,
    counts: Mutex<HashMap<String, usize>>,
    script: Mutex<Box<Script>>,
}

/// A daemon on a port of its own, answering SPEC §8 as `script` says. `script` gets each call,
/// and how many calls to that endpoint came before it.
pub struct FakeDaemon {
    pub url: String,
    daemon: Arc<Daemon>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl FakeDaemon {
    pub async fn start(script: impl FnMut(&Seen, usize) -> Reply + Send + 'static) -> Self {
        let daemon = Arc::new(Daemon {
            seen: Mutex::new(Vec::new()),
            counts: Mutex::new(HashMap::new()),
            script: Mutex::new(Box::new(script)),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().fallback(answer).with_state(daemon.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            url,
            daemon,
            server,
        }
    }

    /// Answers SPEC's success to everything.
    pub async fn accepting() -> Self {
        Self::start(|_, _| Reply::Default).await
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.daemon.seen.lock().unwrap().clone()
    }

    pub fn calls(&self) -> Vec<String> {
        self.seen().iter().map(Seen::call).collect()
    }

    pub fn of(&self, path: &str) -> Vec<Seen> {
        self.seen().into_iter().filter(|s| s.path == path).collect()
    }

    /// Every outcome pushed, in order.
    pub fn outcomes(&self) -> Vec<Value> {
        self.of("/v1/outcomes")
            .iter()
            .flat_map(|s| s.body["outcomes"].as_array().cloned().unwrap_or_default())
            .collect()
    }

    /// The ids of every event pushed, in the order the pushes came.
    pub fn event_ids(&self) -> Vec<String> {
        self.of("/v1/events")
            .iter()
            .flat_map(Seen::event_ids)
            .collect()
    }

    /// Waits, in real time, until `done` holds of what was seen. Panics after `within`.
    pub async fn wait_for(&self, within: Duration, done: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        let start = Instant::now();
        loop {
            let seen = self.seen();
            if done(&seen) {
                return seen;
            }
            assert!(
                start.elapsed() < within,
                "waited {within:?}; the daemon saw {:?}",
                seen.iter().map(Seen::call).collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Replaces the script.
    pub fn script(&self, script: impl FnMut(&Seen, usize) -> Reply + Send + 'static) {
        *self.daemon.script.lock().unwrap() = Box::new(script);
    }
}

async fn answer(State(daemon): State<Arc<Daemon>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let bytes: Bytes = axum::body::to_bytes(body, 64 << 20)
        .await
        .unwrap_or_default();
    let header = |headers: &HeaderMap, name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let seen = Seen {
        method: parts.method.to_string(),
        path: parts.uri.path().to_owned(),
        authorization: header(&parts.headers, "authorization"),
        protocol: header(&parts.headers, "armageddon-protocol"),
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    };
    daemon.seen.lock().unwrap().push(seen.clone());
    if seen.authorization.as_deref() != Some(&format!("Bearer {TOKEN}")) {
        return error(401, "unauthorized", None);
    }
    let index = {
        let mut counts = daemon.counts.lock().unwrap();
        let count = counts.entry(seen.call()).or_default();
        *count += 1;
        *count - 1
    };
    let reply = (daemon.script.lock().unwrap())(&seen, index);
    match reply {
        Reply::Default => default_answer(&parts.method, &seen),
        Reply::Json(status, body) => json_response(status, &body),
        Reply::Error(status, code, retry_after) => error(status, code, retry_after),
        Reply::Raw(status, body) => (status_of(status), body).into_response(),
        Reply::Hang => {
            std::future::pending::<()>().await;
            StatusCode::OK.into_response()
        }
    }
}

fn status_of(status: u16) -> StatusCode {
    StatusCode::from_u16(status).unwrap()
}

fn error(status: u16, code: &str, retry_after: Option<u64>) -> Response {
    let body = json!({"error": {"code": code, "message": format!("{code} (fake)")}});
    let mut response = json_response(status, &body);
    if let Some(seconds) = retry_after {
        response
            .headers_mut()
            .insert("retry-after", seconds.to_string().parse().unwrap());
    }
    response
}

fn default_answer(method: &Method, seen: &Seen) -> Response {
    let count = |field: &str| seen.body[field].as_array().map_or(0, Vec::len);
    let body = match (method.as_str(), seen.path.as_str()) {
        ("POST", "/v1/hello") => json!({
            "protocol": "1.0", "daemon": {"version": "0.1.0"}, "bridge_id": "echo",
            "unknown_field": "ignored"
        }),
        ("POST", "/v1/events") => {
            json!({"accepted": count("events"), "duplicates": 0, "updated": 0, "rejected": []})
        }
        ("POST", "/v1/scans") => json!({"accepted": count("scans"), "rejected": []}),
        ("POST", "/v1/outcomes") => json!({"accepted": count("outcomes"), "rejected": []}),
        ("POST", "/v1/status") => return StatusCode::NO_CONTENT.into_response(),
        ("GET", "/v1/coverage") => json!({"scopes": []}),
        _ => return error(404, "not_found", None),
    };
    json_response(200, &body)
}

fn json_response(status: u16, body: &Value) -> Response {
    (
        status_of(status),
        [("content-type", "application/json")],
        serde_json::to_vec(body).unwrap(),
    )
        .into_response()
}

/// Virtual time: each wait is recorded and passes at once (after a real millisecond, so a
/// retry loop can't spin). A [`manual`](Self::manual) clock instead moves only when the test
/// [`advance`](Self::advance)s it, and a wait ends once it has moved far enough.
#[derive(Clone, Default)]
pub struct FakeClock {
    elapsed: Arc<Mutex<Duration>>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
    manual: bool,
}

impl FakeClock {
    pub fn manual() -> Self {
        Self {
            manual: true,
            ..Self::default()
        }
    }

    pub fn advance(&self, by: Duration) {
        *self.elapsed.lock().unwrap() += by;
    }

    pub fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl Pacer for FakeClock {
    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        self.sleeps.lock().unwrap().push(duration);
        let elapsed = self.elapsed.clone();
        let manual = self.manual;
        let until = {
            let mut now = elapsed.lock().unwrap();
            if !manual {
                *now += duration;
            }
            *now + if manual { duration } else { Duration::ZERO }
        };
        async move {
            tokio::time::sleep(Duration::from_millis(1)).await;
            while manual && *elapsed.lock().unwrap() < until {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        let start: jiff::Timestamp = "2026-12-15T10:00:00Z".parse().unwrap();
        let elapsed = jiff::SignedDuration::try_from(self.elapsed()).unwrap();
        Timestamp::from(start.checked_add(elapsed).unwrap())
    }
}

/// The SDK's log, read back.
#[derive(Clone, Default)]
pub struct Lines(Arc<Mutex<Vec<(Level, String)>>>);

impl Lines {
    pub fn log(&self) -> Log {
        let lines = self.0.clone();
        Log::to(move |level, text| lines.lock().unwrap().push((level, text.to_owned())))
    }

    pub fn all(&self) -> Vec<(Level, String)> {
        self.0.lock().unwrap().clone()
    }

    pub fn at(&self, level: Level) -> Vec<String> {
        self.all()
            .into_iter()
            .filter(|(l, _)| *l == level)
            .map(|(_, t)| t)
            .collect()
    }

    /// Every line, as stderr would show it.
    pub fn text(&self) -> String {
        self.all()
            .iter()
            .map(|(level, text)| format!("{level} {text}\n"))
            .collect()
    }
}

/// A small bridge: a room to watch, a token as a secret. Its scope is watched by events alone,
/// so it is never scanned on an interval.
#[derive(Clone, Default)]
pub struct Room {
    pub options: Option<Options>,
}

pub fn settings_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "api_token": {"type": "string", "format": "secret"},
            "room": {"type": "string"},
            "interval_minutes": {"type": "integer", "default": 5}
        }
    })
}

impl Bridge for Room {
    fn describe(&self) -> Describe {
        Describe::new("Room", "9.9.9", "echo")
            .settings_schema(settings_schema())
            .event_kinds(["message.channel"])
    }

    fn validate(&self, settings: &Settings) -> Vec<Problem> {
        match settings.value::<String>("room") {
            Some(room) if room.is_empty() => vec![Problem::new("room", "Set a room")],
            Some(room) if room == "panic" => panic!("validate fell over"),
            _ => Vec::new(),
        }
    }

    fn restart_required(&self, old: &Settings, new: &Settings) -> bool {
        assert_ne!(
            new.value::<u32>("interval_minutes"),
            Some(99),
            "restart_required fell over"
        );
        old.value::<u32>("interval_minutes") != new.value::<u32>("interval_minutes")
    }

    async fn configure(&self, settings: &Settings, _ctx: &Ctx) -> Configured {
        match settings.value::<String>("room") {
            Some(room) => Configured::ok().scope(Scope {
                id: format!("room:{room}").parse().unwrap(),
                label: format!("#{room}"),
                kind: "room".into(),
                interval_seconds: None,
            }),
            None => Configured::needs_settings("Set a room"),
        }
    }

    fn options(&self) -> Options {
        self.options.clone().unwrap_or_default()
    }
}

pub fn env(daemon: &str, dir: &Path) -> Env {
    Env {
        daemon: daemon.try_into().unwrap(),
        bridge_id: "echo".try_into().unwrap(),
        token: Token::new(TOKEN).unwrap(),
        state_dir: dir.to_owned(),
        port: 0,
    }
}

/// A started bridge under `daemon`, on virtual time, with its log read back.
pub struct Started {
    pub running: Running,
    pub clock: FakeClock,
    pub lines: Lines,
}

impl Started {
    pub fn ctx(&self) -> &Ctx {
        self.running.ctx()
    }

    pub fn url(&self, path: &str) -> String {
        self.running.base_url().endpoint(path)
    }
}

pub async fn start(bridge: impl Bridge, daemon: &FakeDaemon, dir: &Path) -> Started {
    start_with(bridge, daemon, dir, FakeClock::default(), |_| {}).await
}

/// [`start`] on `clock`, with `hook` run at each crash point.
pub async fn start_with(
    bridge: impl Bridge,
    daemon: &FakeDaemon,
    dir: &Path,
    clock: FakeClock,
    hook: impl Fn(CrashPoint) + Send + Sync + 'static,
) -> Started {
    let lines = Lines::default();
    let running = Sdk::new(bridge, env(&daemon.url, dir))
        .clock(clock.clone())
        .log(lines.log())
        .at_points(hook)
        .start()
        .await
        .unwrap();
    Started {
        running,
        clock,
        lines,
    }
}

/// The answer's status and its body as JSON (`null` when it isn't).
pub async fn read(response: reqwest::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let bytes = response.bytes().await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// `PUT /v1/settings` with `body`.
pub async fn put_settings(base: &str, body: &Value) -> (u16, Value) {
    read(
        http()
            .put(format!("{base}/v1/settings"))
            .bearer_auth(TOKEN)
            .body(serde_json::to_vec(body).unwrap())
            .send()
            .await
            .unwrap(),
    )
    .await
}

/// A client for calling the bridge: no proxy, as the daemon's.
pub fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// An event of the `room:ops` scope, `n` minutes into the morning.
pub fn event(n: u32) -> Event {
    serde_json::from_value(json!({
        "id": format!("echo:msg:ops:{n}"),
        "kind": "message.channel",
        "occurred_at": format!("2026-12-15T09:{:02}:00Z", n % 60),
        "scope": "room:ops",
        "subject": format!("echo:msg:ops:{n}"),
        "text": format!("hello {n}")
    }))
    .unwrap()
}

/// A complete report of the `room:ops` scope.
pub fn report(scan_id: &str, events: u32) -> armageddon_proto::ScanReport {
    serde_json::from_value(json!({
        "scan_id": scan_id,
        "scope": "room:ops",
        "window": {"from": "2026-12-15T09:00:00Z", "to": "2026-12-15T10:00:00Z"},
        "status": "complete",
        "events": events,
        "started_at": "2026-12-15T10:00:01Z",
        "finished_at": "2026-12-15T10:00:02Z"
    }))
    .unwrap()
}
