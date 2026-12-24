//! What the SDK's tests share: the fakes of `armageddon_bridge::testing`, a small bridge, and
//! the calls the tests make.

// Each test file uses part of this.
#![allow(dead_code)]

use std::path::Path;
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{
    Bridge, Configured, CrashPoint, Ctx, Describe, Options, Running, Sdk, Settings,
};
pub use armageddon_bridge::testing::*;
use armageddon_proto::Event;
use armageddon_proto::error::Problem;
use armageddon_proto::hello::Scope;
use serde_json::{Value, json};

pub const SECRET: &str = "xoxp-the-secret-value-0451";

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

// Requests and scans.

pub const WITHIN: Duration = Duration::from_secs(30);
pub const LATER: &str = "2026-12-15T10:15:00Z";

pub fn id(n: u32) -> String {
    format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}")
}

pub fn call(n: u32, kind: &str, params: Value) -> Value {
    json!({"request_id": id(n), "kind": kind, "params": params, "deadline": LATER})
}

/// `POST /v1/requests`: the status, the body, and `Retry-After`.
pub async fn ask(started: &Started, body: &Value) -> (u16, Value, Option<String>) {
    let response = http()
        .post(started.url("/v1/requests"))
        .bearer_auth(TOKEN)
        .body(serde_json::to_vec(body).unwrap())
        .send()
        .await
        .unwrap();
    let after = response
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap().to_owned());
    let (status, body) = read(response).await;
    (status, body, after)
}

pub async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WITHIN, "waited for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The outcome pushed for request `n`, once it is.
pub async fn outcome(daemon: &FakeDaemon, n: u32) -> Value {
    let seen = daemon
        .wait_for(WITHIN, |_| {
            daemon
                .outcomes()
                .iter()
                .any(|o| o["request_id"] == id(n).as_str())
        })
        .await;
    drop(seen);
    daemon
        .outcomes()
        .into_iter()
        .find(|o| o["request_id"] == id(n).as_str())
        .unwrap()
}

/// Every report the daemon was sent, in order.
pub fn reports(daemon: &FakeDaemon) -> Vec<Value> {
    daemon
        .of("/v1/scans")
        .iter()
        .flat_map(|s| s.body["scans"].as_array().cloned().unwrap())
        .collect()
}

/// Which call to the daemon was the first of its kind.
pub fn index_of(daemon: &FakeDaemon, done: impl Fn(&Seen) -> bool) -> usize {
    daemon.seen().iter().position(done).unwrap()
}
