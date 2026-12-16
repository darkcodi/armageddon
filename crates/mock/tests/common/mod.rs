//! What the mock's tests share: a mock started on the SDK's fakes at the story's now, the
//! goldens it must agree with, and the calls the daemon makes.

// Each test file uses part of this.
#![allow(dead_code)]

use std::path::Path;
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Running, Sdk};
use armageddon_bridge::testing::{FakeClock, FakeDaemon, Lines, Seen, TOKEN, env};
use armageddon_mock::{Mock, Scenario};
use armageddon_proto::Timestamp;
use serde_json::{Value, json};

pub const WITHIN: Duration = Duration::from_secs(30);
pub const NOW: &str = "2026-12-15T11:24:00Z";

pub fn now() -> Timestamp {
    Timestamp::parse(NOW).unwrap()
}

/// A mock running under `daemon`, on `clock`, with its log read back.
pub struct Played {
    pub running: Running,
    pub lines: Lines,
}

impl Played {
    pub fn url(&self, path: &str) -> String {
        self.running.base_url().endpoint(path)
    }
}

pub async fn play(mock: Mock, daemon: &FakeDaemon, dir: &Path, clock: &FakeClock) -> Played {
    let lines = Lines::default();
    let running = Sdk::new(mock, env(&daemon.url, dir))
        .clock(clock.clone())
        .log(lines.log())
        .start()
        .await
        .unwrap();
    Played { running, lines }
}

/// The built-in scenario `name`, played at the story's now on a manual clock.
pub async fn story(name: &str, daemon: &FakeDaemon, dir: &Path) -> (Played, FakeClock) {
    let clock = FakeClock::manual_at(now());
    let mock = Mock::new(Scenario::named(name).unwrap());
    (play(mock, daemon, dir, &clock).await, clock)
}

/// Waits, in real time, until `done` holds.
pub async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WITHIN, "waited for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Every report the daemon took, in order.
pub fn reports(daemon: &FakeDaemon) -> Vec<Value> {
    items(daemon, "/v1/scans", "scans")
}

/// Every event the daemon took, in order.
pub fn events(daemon: &FakeDaemon) -> Vec<Value> {
    items(daemon, "/v1/events", "events")
}

fn items(daemon: &FakeDaemon, path: &str, field: &str) -> Vec<Value> {
    daemon
        .of(path)
        .iter()
        .flat_map(|s| s.body[field].as_array().cloned().unwrap_or_default())
        .collect()
}

/// The hellos the daemon took, in order.
pub fn hellos(daemon: &FakeDaemon) -> Vec<Seen> {
    daemon.of("/v1/hello")
}

/// Reads a file of the goldens, `fixtures/local_api/<name>`.
pub fn golden(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/local_api")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Bridge `id` in `bridges.list`'s golden.
pub fn golden_bridge(id: &str) -> Value {
    golden("methods/bridges.list.json")["response"]["result"]["bridges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == id)
        .unwrap()
        .clone()
}

/// A hello the daemon took, as the local API shows it, at the golden's `at`.
pub fn facts(hello: &Seen, at: &Value) -> Value {
    let hello: armageddon_proto::hello::Hello = serde_json::from_value(hello.body.clone()).unwrap();
    let at = Timestamp::parse(at.as_str().unwrap()).unwrap();
    serde_json::to_value(armageddon_proto::local_api::HelloFacts::from_hello(
        &hello, at,
    ))
    .unwrap()
}

/// A client for calling the bridge, as the daemon's.
pub fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// The answer's status and its body as JSON.
pub async fn call(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request.bearer_auth(TOKEN).send().await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.bytes().await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub async fn put_settings(played: &Played, body: &Value) -> (u16, Value) {
    call(
        http()
            .put(played.url("/v1/settings"))
            .body(serde_json::to_vec(body).unwrap()),
    )
    .await
}

/// An action key, `n` of the test's.
pub fn key(n: u32) -> String {
    format!("act_01JFAX3K6Q0W8M9V2B7N4C{n:04}")
}

/// Sends action `kind` with `payload` and `preconditions`, as the daemon would.
pub async fn act(
    played: &Played,
    n: u32,
    kind: &str,
    payload: Value,
    preconditions: Value,
) -> (u16, Value) {
    let body = json!({
        "idempotency_key": key(n),
        "kind": kind,
        "payload": payload,
        "preconditions": preconditions,
        "deadline": "2099-01-01T00:00:00Z"
    });
    call(
        http()
            .post(played.url("/v1/actions"))
            .body(serde_json::to_vec(&body).unwrap()),
    )
    .await
}

/// The outcome of action `n`, once the daemon has it.
pub async fn outcome(daemon: &FakeDaemon, n: u32) -> Value {
    let key = key(n);
    let mut found = None;
    until("the outcome", || {
        found = daemon
            .outcomes()
            .into_iter()
            .find(|o| o["idempotency_key"] == key.as_str());
        found.is_some()
    })
    .await;
    found.unwrap()
}

/// `HH:MM..HH:MM` of a report's window, for reading.
pub fn window(report: &Value) -> String {
    let at = |field: &str| {
        report["window"][field]
            .as_str()
            .unwrap()
            .get(11..16)
            .unwrap()
            .to_owned()
    };
    format!("{}..{}", at("from"), at("to"))
}
