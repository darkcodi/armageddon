//! A whole daemon, started by `Daemon::start`, over temporary folders: its data, its socket in a
//! folder of its own, a HOME and a PATH of its own for command bridges' programs, port 0 and
//! secrets in memory (never the person's keyring). And a client of its local API.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::git::coder::push::Transport;
use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::secrets::{BridgeSecrets, MemorySecrets, Secrets};
use armageddon_core::token::Token;
use armageddond::daemon::{Config, Daemon, Running, StartError, Tuning};
use armageddond::links::LinksConfig;
use armageddond::registry::Lookup;
use armageddond::supervisor::Timing;
use armageddond::timer::{SystemTimer, Timer};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

pub const SECOND: Duration = Duration::from_secs(1);

/// How a test's daemon is set up.
pub struct Options {
    /// The app that may decide. `None`: this test binary, so the test is the app.
    pub app: Option<PathBuf>,
    pub timer: Arc<dyn Timer>,
    /// The keyring. `None`: the harness's memory secrets.
    pub secrets: Option<Arc<dyn Secrets>>,
    pub interactive_timeout: Duration,
    pub call_grace: Duration,
    pub topic_capacity: usize,
    pub links: LinksConfig,
    /// `--dev`: `dev.propose` is served.
    pub dev: bool,
    /// Holds the topics task.
    pub topics_hold: Option<armageddond::api::topics::Hold>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            app: None,
            timer: Arc::new(SystemTimer),
            secrets: None,
            interactive_timeout: 10 * SECOND,
            call_grace: 5 * SECOND,
            topic_capacity: armageddond::api::topics::TOPIC_CAPACITY,
            links: LinksConfig {
                health_every: Duration::from_millis(200),
                ..LinksConfig::default()
            },
            dev: false,
            topics_hold: None,
        }
    }
}

pub struct Harness {
    pub root: tempfile::TempDir,
    pub data: PathBuf,
    pub socket: PathBuf,
    /// HOME for `~/` programs and folders.
    pub home: PathBuf,
    /// A folder on the bridges' lookup PATH.
    pub bin: PathBuf,
    pub secrets: Arc<MemorySecrets>,
    pub running: Option<Running>,
    pub http: reqwest::Client,
    pub base: String,
    options: Options,
}

impl Harness {
    pub async fn start(options: Options) -> Self {
        let mut h = Self::prepare(options);
        h.running = Some(h.boot().await.unwrap());
        h.base = format!("http://{}", h.daemon().local_addr());
        h
    }

    /// The folders, with no daemon started.
    pub fn prepare(options: Options) -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let run = root.path().join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        let home = root.path().join("home");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        Self {
            socket: run.join("api.sock"),
            data,
            home,
            bin,
            root,
            secrets: Arc::new(MemorySecrets::new()),
            running: None,
            http: reqwest::Client::new(),
            base: String::new(),
            options,
        }
    }

    /// The config for this harness's folders.
    pub fn config(&self) -> Config {
        let o = &self.options;
        Config {
            data_dir: self.data.clone(),
            socket: self.socket.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
            secrets: o
                .secrets
                .clone()
                .unwrap_or_else(|| self.secrets.clone() as Arc<dyn Secrets>),
            timer: o.timer.clone(),
            app_path: Some(
                o.app
                    .clone()
                    .unwrap_or_else(|| std::env::current_exe().unwrap()),
            ),
            tuning: Tuning {
                timing: Timing {
                    grace: Duration::from_millis(500),
                    backoff: Backoff::new(
                        Duration::from_millis(200),
                        Duration::from_millis(400),
                        Duration::from_millis(500),
                    ),
                },
                links: o.links.clone(),
                keyring_timeout: SECOND,
                interactive_timeout: o.interactive_timeout,
                keyring_retry: SECOND,
                call_grace: o.call_grace,
                limits: armageddond::api::Limits {
                    topic_capacity: o.topic_capacity,
                    ..armageddond::api::Limits::default()
                },
                lookup: Lookup {
                    home: Some(self.home.clone().into()),
                    path: Some(format!("{}:/usr/bin:/bin", self.bin.display()).into()),
                    ..Lookup::default()
                },
                inherited_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                dev: o.dev,
                topics_hold: o.topics_hold.clone(),
                // Never the person's git setup: this harness's HOME, with no config in it.
                git: Transport::new(
                    "/usr/bin/git".into(),
                    [
                        ("PATH".into(), "/usr/bin:/bin".into()),
                        ("HOME".into(), self.home.clone().into_os_string()),
                    ],
                    Duration::from_secs(120),
                ),
                ..Tuning::default()
            },
        }
    }

    async fn boot(&self) -> Result<Running, StartError> {
        Daemon::start(self.config()).await
    }

    /// The keyring the next start uses.
    pub fn set_secrets(&mut self, secrets: Arc<dyn Secrets>) {
        self.options.secrets = Some(secrets);
    }

    /// The app the next start lets decide: `None`, this test binary.
    pub fn set_app(&mut self, app: Option<PathBuf>) {
        self.options.app = app;
    }

    pub fn daemon(&self) -> &Running {
        self.running.as_ref().unwrap()
    }

    pub async fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.stop().await;
        }
    }

    /// Stops it, for a test's end.
    pub async fn stop_now(mut self) {
        self.stop().await;
    }

    /// Stops and starts again on the same folders and secrets.
    pub async fn restart(&mut self) {
        self.stop().await;
        self.running = Some(self.boot().await.unwrap());
        self.base = format!("http://{}", self.daemon().local_addr());
    }

    /// A client that has said hello as `client`.
    pub async fn client(&self, client: &str) -> Client {
        let mut c = Client::connect(&self.socket).await;
        let hello = c.hello(client).await;
        assert!(hello.get("result").is_some(), "{hello}");
        c
    }

    /// The app's client: `decide` granted.
    pub async fn app(&self) -> Client {
        self.client("app").await
    }

    /// An executable shell script on the lookup PATH (or at `~/…` when `name` starts so).
    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = match name.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => self.bin.join(name),
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    pub fn keyring_user(&self, bridge: &str) -> String {
        let db = rusqlite::Connection::open_with_flags(
            self.data.join("armageddon.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        armageddon_core::store::keyring_user(&db, &super::id(bridge))
            .unwrap()
            .unwrap()
    }

    /// A bridge's token, from its keyring item.
    pub fn token(&self, bridge: &str) -> Token {
        let json = self
            .secrets
            .get(&self.keyring_user(bridge))
            .unwrap()
            .unwrap();
        BridgeSecrets::from_json(&json).unwrap().token
    }

    /// POSTs `body` to ingest as `bridge`; returns the status and the body.
    pub async fn push(&self, bridge: &str, path: &str, body: &Value) -> (u16, Value) {
        self.push_raw(bridge, path, serde_json::to_vec(body).unwrap())
            .await
    }

    /// POSTs `bytes`, JSON or not, to ingest as `bridge`; returns the status and the body.
    pub async fn push_raw(&self, bridge: &str, path: &str, bytes: Vec<u8>) -> (u16, Value) {
        let response = self
            .http
            .post(format!("{}{path}", self.base))
            .header(
                "authorization",
                format!("Bearer {}", self.token(bridge).expose()),
            )
            .header("content-type", "application/json")
            .body(bytes)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.bytes().await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }
}

/// A client of the local API, as the app or armctl would be.
pub struct Client {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
    next: u64,
    pushes: VecDeque<Value>,
}

impl Client {
    pub async fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (read, write) = stream.into_split();
        Self {
            read: BufReader::new(read),
            write,
            next: 1,
            pushes: VecDeque::new(),
        }
    }

    pub async fn hello(&mut self, client: &str) -> Value {
        self.call(
            "hello",
            json!({"client": client, "client_version": "test", "api_version": 1}),
        )
        .await
    }

    /// Select one live subject exactly as a client of the local Refs picker does.
    pub async fn select_link(
        &mut self,
        text: &str,
    ) -> armageddon_proto::local_api::workstreams::WorkstreamLink {
        let hits: armageddon_proto::local_api::search::SearchHits = serde_json::from_value(
            self.ok("search.query", json!({"text":text,"section":"refs"}))
                .await,
        )
        .unwrap();
        let [hit] = hits.refs.as_slice() else {
            panic!("expected one local subject: {hits:?}")
        };
        hit.workstream_link().expect("selectable live subject")
    }

    /// Review the current revision and make one change. Tests of stale or
    /// refused choices supply their own snapshot and call the method directly.
    pub async fn apply_autonomy(&mut self, change: Value) -> Value {
        let seen = self.ok("autonomy.get", json!({})).await;
        self.ok(
            "autonomy.apply",
            json!({"revision":seen["revision"],"change":change}),
        )
        .await
    }

    /// Writes raw bytes.
    pub async fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.write.write_all(bytes).await
    }

    /// No more requests. The client can still receive outstanding answers.
    pub async fn half_close(&mut self) {
        self.write.shutdown().await.unwrap();
    }

    /// Sends a request; returns its id.
    pub async fn send(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        let mut line =
            serde_json::to_vec(&json!({"id": id, "method": method, "params": params})).unwrap();
        line.push(b'\n');
        self.write(&line).await.unwrap();
        id
    }

    /// The next line, within 20 s; `None` once the daemon has closed the connection.
    pub async fn line(&mut self) -> Option<Value> {
        let mut line = String::new();
        let n = tokio::time::timeout(20 * SECOND, self.read.read_line(&mut line))
            .await
            .expect("a line within 20 s")
            .ok()?;
        if n == 0 {
            return None;
        }
        Some(serde_json::from_str(&line).unwrap())
    }

    /// The answer to request `id`; pushes read meanwhile are kept for [`Client::push`].
    pub async fn reply(&mut self, id: u64) -> Value {
        loop {
            let line = self
                .line()
                .await
                .expect("an answer before the connection closed");
            if line.get("id").and_then(Value::as_u64) == Some(id) {
                return line;
            }
            assert!(
                line.get("topic").is_some(),
                "an answer to another call: {line}"
            );
            self.pushes.push_back(line);
        }
    }

    /// A call's whole answer line.
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;
        self.reply(id).await
    }

    /// A call's result; panics on an error.
    pub async fn ok(&mut self, method: &str, params: Value) -> Value {
        let answer = self.call(method, params).await;
        match answer.get("result") {
            Some(result) => result.clone(),
            None => panic!("{method}: {answer}"),
        }
    }

    /// A call's error; panics on a result.
    pub async fn err(&mut self, method: &str, params: Value) -> Value {
        let answer = self.call(method, params).await;
        match answer.get("error") {
            Some(error) => error.clone(),
            None => panic!("{method} answered: {answer}"),
        }
    }

    /// The next push, or `lagged` line.
    pub async fn push(&mut self) -> Value {
        if let Some(push) = self.pushes.pop_front() {
            return push;
        }
        let line = self
            .line()
            .await
            .expect("a push before the connection closed");
        assert!(line.get("topic").is_some(), "not a push: {line}");
        line
    }

    /// Pushes until one matches, within 20 s.
    pub async fn push_where(&mut self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + 20 * SECOND;
        loop {
            let push = tokio::time::timeout_at(deadline, self.push())
                .await
                .unwrap_or_else(|_| panic!("no push for {what} in 20 s"));
            if f(&push) {
                return push;
            }
        }
    }
}

/// A command bridge's register params.
pub fn command(id: &str, name: &str, program: &str, args: &[&str], env: Value) -> Value {
    json!({
        "id": id,
        "name": name,
        "mode": {"mode": "command", "program": program, "args": args, "env": env},
    })
}

/// A URL bridge's register params.
pub fn url(id: &str, name: &str, base_url: &str) -> Value {
    json!({"id": id, "name": name, "mode": {"mode": "url", "base_url": base_url}})
}

/// Waits until `f` holds, within 20 s.
pub async fn until(what: &str, mut f: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + 20 * SECOND;
    while !f().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Everything every daemon of this test binary logs, at trace, from the first call on.
pub fn log() -> String {
    static LOG: std::sync::OnceLock<Arc<std::sync::Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    let log = LOG.get_or_init(|| {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = log.clone();
        armageddond::log::init(tracing::Level::TRACE, move || Sink(sink.clone())).unwrap();
        log
    });
    String::from_utf8_lossy(&log.lock().unwrap()).into_owned()
}

struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Every file under `dir`, with its bytes.
pub fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                todo.push(entry.path());
            } else if kind.is_file() {
                out.push((
                    entry.path(),
                    std::fs::read(entry.path()).unwrap_or_default(),
                ));
            }
        }
    }
    out
}

/// A keyring whose writes (and optionally reads) wait at a gate until it opens.
pub struct Gated {
    pub inner: Arc<MemorySecrets>,
    pub gate_reads: bool,
    pub written: std::sync::Mutex<Option<BridgeSecrets>>,
    open: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
    pub waiting: std::sync::atomic::AtomicUsize,
    pub deletes: std::sync::atomic::AtomicUsize,
    /// Deletes are refused, as a dismissed dialog does.
    pub refuse_deletes: std::sync::atomic::AtomicBool,
    pub hold_delete: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl Gated {
    pub fn new(inner: Arc<MemorySecrets>) -> Self {
        Self {
            inner,
            gate_reads: false,
            written: Default::default(),
            open: std::sync::Mutex::new(false),
            opened: std::sync::Condvar::new(),
            waiting: std::sync::atomic::AtomicUsize::new(0),
            deletes: std::sync::atomic::AtomicUsize::new(0),
            refuse_deletes: std::sync::atomic::AtomicBool::new(false),
            hold_delete: Default::default(),
        }
    }

    pub fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }

    pub fn waiting(&self) -> usize {
        self.waiting.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn wait(&self) {
        self.waiting
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
    }
}

impl Secrets for Gated {
    fn get(&self, user: &str) -> Result<Option<String>, armageddon_core::secrets::SecretsError> {
        if self.gate_reads {
            self.wait();
        }
        self.inner.get(user)
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), armageddon_core::secrets::SecretsError> {
        self.wait();
        self.inner.set(user, secret)?;
        *self.written.lock().unwrap() = Some(BridgeSecrets::from_json(secret).unwrap());
        Ok(())
    }
    fn delete(&self, user: &str) -> Result<(), armageddon_core::secrets::SecretsError> {
        self.deletes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let hold = self.hold_delete.lock().unwrap().take();
        if let Some(wait) = hold {
            wait.recv_timeout(15 * SECOND).unwrap();
        }
        if self
            .refuse_deletes
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(armageddon_core::secrets::SecretsError::NoAccess(
                "dismissed".into(),
            ));
        }
        self.inner.delete(user)
    }
}
