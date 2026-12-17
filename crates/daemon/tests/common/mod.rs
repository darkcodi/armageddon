//! The daemon's parts over a temporary data folder, with the ingest server on 127.0.0.1:0 and
//! secrets in memory (never the person's keyring), and a client to push with.

// Each test file uses its own part of this.
#![allow(dead_code)]

pub mod api;
pub mod fake;
pub mod golden;
pub mod shapes;
pub mod topics;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::clock::SystemClock;
use armageddon_core::secrets::{BridgeSecrets, MemorySecrets, Secrets};
use armageddon_core::store::Store;
use armageddon_core::token::Token;
use armageddon_proto::{BridgeId, ErrorBody};
use armageddond::executor::{Executor, ExecutorConfig};
use armageddond::ingest::{IngestConfig, IngestServer, StatusBoard};
use armageddond::links::{Links, LinksConfig};
use armageddond::registry::{Lookup, NewBridge, NewMode, Paths, Registry, RegistryConfig};
use armageddond::store::{StoreHandle, StoreThread};
use armageddond::supervisor::{Supervisor, SupervisorConfig, Timing};
use armageddond::timer::{SystemTimer, Timer};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};

pub const SECOND: Duration = Duration::from_secs(1);

pub fn id(s: &str) -> BridgeId {
    BridgeId::try_from(s).unwrap()
}

/// The daemon's defaults, on a free port.
pub fn config() -> IngestConfig {
    IngestConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        ..IngestConfig::default()
    }
}

pub struct Daemon {
    pub registry: Arc<Registry>,
    pub links: Arc<Links>,
    pub executor: Arc<Executor>,
    pub executor_changes: Arc<armageddond::changes::Changes>,
    pub sup: Arc<Supervisor>,
    pub store: StoreHandle,
    thread: StoreThread,
    pub server: IngestServer,
    pub status: Arc<StatusBoard>,
    pub secrets: Arc<MemorySecrets>,
    /// `http://127.0.0.1:<port>`.
    pub base: String,
    client: reqwest::Client,
}

/// What the daemon answered.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    pub bytes: Vec<u8>,
    pub json: Value,
}

impl Answer {
    /// The body as SPEC §16.1's: fails the test if it isn't one.
    pub fn error(&self) -> ErrorBody {
        assert_eq!(
            self.headers
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/json"),
            "{self:?}"
        );
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|e| panic!("not SPEC §16.1's body ({e}): {self:?}"))
    }

    /// The error's code, after checking the body is SPEC's.
    pub fn code(&self) -> String {
        self.error().error.code.as_str().to_owned()
    }
}

pub async fn start(data: &Path, secrets: Arc<MemorySecrets>, config: IngestConfig) -> Daemon {
    start_with(
        data,
        secrets,
        config,
        Arc::new(SystemTimer),
        LinksConfig::default(),
    )
    .await
}

/// The daemon with its calls to bridges on `timer`.
pub async fn start_with(
    data: &Path,
    secrets: Arc<MemorySecrets>,
    config: IngestConfig,
    timer: Arc<dyn Timer>,
    links: LinksConfig,
) -> Daemon {
    let executor_timer = timer.clone();
    start_executing(
        data,
        secrets,
        config,
        timer,
        links,
        ExecutorConfig::default(),
        executor_timer,
    )
    .await
}

/// As [`start_with`], with the executor's limits and a timer of its own, so that a test can
/// count the executor's waits alone.
pub async fn start_executing(
    data: &Path,
    secrets: Arc<MemorySecrets>,
    config: IngestConfig,
    timer: Arc<dyn Timer>,
    links: LinksConfig,
    executing: ExecutorConfig,
    executor_timer: Arc<dyn Timer>,
) -> Daemon {
    let paths = Paths {
        data_dir: data.to_owned(),
        daemon_url: "http://127.0.0.1:47998".into(),
    };
    let store = Store::open(&paths.database()).unwrap();
    let (thread, handle) = StoreThread::spawn(store, 64).unwrap();
    let sup = Arc::new(Supervisor::new(SupervisorConfig {
        daemon_url: paths.daemon_url.clone(),
        state_root: paths.state_root(),
        records: paths.data_dir.join("run/groups"),
        inherited_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        timing: Timing {
            grace: Duration::from_millis(300),
            backoff: Backoff::new(
                Duration::from_millis(20),
                Duration::from_millis(160),
                Duration::from_millis(500),
            ),
        },
        clock: Arc::new(SystemClock),
        changes: Arc::new(armageddond::changes::Changes::new()),
    }));
    let status = Arc::new(StatusBoard::new());
    let links = Links::new(
        links,
        timer.clone(),
        handle.clone(),
        status.clone(),
        sup.clone(),
    );
    let carrier = Arc::new(armageddond::executor::Carrier::default());
    let registry = Registry::load(
        RegistryConfig {
            paths,
            keyring_timeout: SECOND,
            interactive_timeout: SECOND,
            keyring_retry: SECOND,
            clock: Arc::new(SystemClock),
            lookup: Lookup::from_env(),
            carrier: carrier.clone(),
        },
        handle.clone(),
        secrets.clone(),
        sup.clone(),
        links.clone(),
    )
    .await
    .unwrap();
    let executor_changes = Arc::new(armageddond::changes::Changes::new());
    let executor = Executor::start(
        handle.clone(),
        links.clone(),
        sup.clone(),
        executor_timer,
        executor_changes.clone(),
        executing,
    );
    let carry: Arc<dyn armageddond::executor::Carry> = executor.clone();
    carrier.set(&carry);
    executor.resume().await.unwrap();
    let server = IngestServer::bind(
        config,
        registry.clone(),
        handle.clone(),
        status.clone(),
        Arc::new(SystemClock),
        executor.clone(),
    )
    .await
    .unwrap();
    let base = format!("http://{}", server.local_addr());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    Daemon {
        registry,
        links,
        executor,
        executor_changes,
        sup,
        store: handle,
        thread,
        server,
        status,
        secrets,
        base,
        client,
    }
}

impl Daemon {
    /// A URL-mode bridge registered at `url`, and its token.
    pub async fn register_url(&self, bridge: &str, url: &str) -> Token {
        self.registry
            .register(NewBridge {
                id: Some(bridge.into()),
                enabled: true,
                name: bridge.into(),
                mode: NewMode::Url { url: url.into() },
            })
            .await
            .unwrap();
        self.registry.token(&id(bridge)).await.unwrap()
    }

    /// A command-mode bridge that only sleeps, and its token, read from the keyring item.
    pub async fn register_command(&self, bridge: &str) -> Token {
        self.registry
            .register(NewBridge {
                id: Some(bridge.into()),
                enabled: true,
                name: bridge.into(),
                mode: NewMode::Command {
                    program: "sh".into(),
                    args: vec!["-c".into(), "exec sleep 60".into()],
                    cwd: None,
                    env: vec![],
                },
            })
            .await
            .unwrap();
        self.command_token(bridge).await
    }

    pub async fn command_token(&self, bridge: &str) -> Token {
        let id = id(bridge);
        let user = self
            .store
            .call(move |s| Ok(s.keyring_basis(&id)?.user()))
            .await
            .unwrap()
            .unwrap();
        let json = self.secrets.get(&user).unwrap().unwrap();
        BridgeSecrets::from_json(&json).unwrap().token
    }

    /// Sends a request; `token` goes as `Authorization: Bearer`.
    pub async fn send(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Vec<u8>>,
        headers: &[(&str, &str)],
    ) -> Answer {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut request = self.client.request(method, format!("{}{path}", self.base));
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response.bytes().await.unwrap().to_vec();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Answer {
            status,
            headers,
            bytes,
            json,
        }
    }

    /// POSTs `body` as JSON.
    pub async fn post(&self, path: &str, token: &Token, body: &Value) -> Answer {
        self.send(
            "POST",
            path,
            Some(token.expose()),
            Some(serde_json::to_vec(body).unwrap()),
            &[("content-type", "application/json")],
        )
        .await
    }

    pub async fn get(&self, path: &str, token: &Token) -> Answer {
        self.send("GET", path, Some(token.expose()), None, &[])
            .await
    }

    /// Sends a valid hello announcing `base_url`, and checks it was accepted.
    pub async fn hello(&self, token: &Token, base_url: &str) -> Answer {
        let answer = self.post("/v1/hello", token, &hello(base_url)).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        answer
    }

    /// Stops the server and every bridge, and closes the store.
    pub async fn close(self) {
        self.server.shutdown().await;
        self.executor.shutdown().await;
        drop(self.executor);
        self.sup.shutdown().await;
        self.links.shutdown().await;
        drop(self.registry);
        drop(self.links);
        drop(self.store);
        let thread = self.thread;
        tokio::task::spawn_blocking(move || thread.join())
            .await
            .unwrap();
    }
}

/// Block one writer job while a later operation loses its caller.
pub async fn hold_writer(
    store: StoreHandle,
) -> (std::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
    let (entered, held) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let gate = tokio::spawn(async move {
        store
            .call(move |_| {
                entered.send(()).unwrap();
                assert_ne!(
                    wait.recv_timeout(Duration::from_secs(10)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                );
                Ok(())
            })
            .await
            .unwrap();
    });
    held.await.unwrap();
    (release, gate)
}

/// A valid hello with two scopes.
pub fn hello(base_url: &str) -> Value {
    json!({
        "protocol": "1.0",
        "bridge": {"name": "Test", "version": "0.1.0"},
        "base_url": base_url,
        "system": "slack",
        "state": "ok",
        "scopes": [
            {"id": "dms", "label": "DMs", "kind": "search", "interval_seconds": 300},
            {"id": "mentions", "label": "Mentions", "kind": "search", "interval_seconds": 300}
        ],
        "event_kinds": ["message.dm"],
        "action_kinds": [{"kind": "test.echo", "label": "Test", "payload_schema": null, "preconditions": []}],
        "request_kinds": [{"kind": "test.ping"}]
    })
}

/// A valid event, number `n`, in scope `dms`.
pub fn event(n: u32) -> Value {
    json!({
        "id": format!("slack:msg:D1:{n}.0"),
        "kind": "message.dm",
        "occurred_at": "2026-12-15T10:00:00Z",
        "scope": "dms",
        "subject": format!("slack:msg:D1:{n}.0"),
        "text": format!("message {n}")
    })
}

/// One distinct internal suggestion per assigned ticket.
pub fn assigned(n: u32) -> Value {
    let mut ticket = event(n);
    ticket["kind"] = json!("ticket.assigned");
    ticket["subject"] = json!(format!("jira:ticket:PAY-{n}"));
    ticket["subject_title"] = json!(format!("Refunds {n}"));
    ticket
}

pub fn events(range: std::ops::Range<u32>) -> Value {
    json!({ "events": range.map(event).collect::<Vec<_>>() })
}

const SPEC: &str = include_str!("../../../../protocol/v1/SPEC.md");

/// The ```json blocks of SPEC.md's section `number` (`8.1`, `10.1`), in order.
pub fn spec_json(number: &str) -> Vec<Value> {
    let mut section = String::new();
    let mut blocks = Vec::new();
    let mut block: Option<String> = None;
    for line in SPEC.lines() {
        if let Some(text) = &mut block {
            if line.trim_start().starts_with("```") {
                if section == number {
                    blocks.push(serde_json::from_str(text).unwrap());
                }
                block = None;
            } else {
                text.push_str(line);
                text.push('\n');
            }
            continue;
        }
        if line.trim_start().starts_with("```json") {
            block = Some(String::new());
        } else if let Some(rest) = line
            .strip_prefix("### ")
            .or_else(|| line.strip_prefix("## "))
        {
            section = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches('.')
                .to_owned();
        }
    }
    blocks
}

/// The JSON SPEC.md shows inline after `label` in section `number`: `Request: `{ … }``.
pub fn spec_inline(number: &str, label: &str) -> Value {
    let start = SPEC
        .find(&format!("### {number} "))
        .unwrap_or_else(|| panic!("no section {number}"));
    let text = SPEC.get(start..).unwrap();
    let at = text.find(&format!("{label}: `")).unwrap() + label.len() + 3;
    let rest = text.get(at..).unwrap();
    serde_json::from_str(rest.get(..rest.find('`').unwrap()).unwrap()).unwrap()
}

/// What an event of `bridge` looks like in the store, if it is there.
pub async fn stored(d: &Daemon, bridge: &str, event: &str) -> Option<Value> {
    let bridge = id(bridge);
    let event = armageddon_proto::EventId::try_from(event).unwrap();
    d.store
        .call(move |s| s.event(&bridge, &event))
        .await
        .unwrap()
        .map(|e| serde_json::to_value(&e.event).unwrap())
}

/// A gzip member of `data`.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}
