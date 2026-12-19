//! What the end-to-end tests share: a daemon in-process on a test's own folders, port and
//! secrets; a local-API client; waits on topics with a deadline; the mock as a command bridge
//! or as a URL bridge the test starts; and guards so every process a test starts ends with it.
//!
//! Nothing here has a default path: each test has a tempdir holding its data folder, its socket
//! (in a 0700 folder), the state folders of the bridges it starts and, for the SIGKILL case, its
//! secrets file. No keyring, no service manager, no port of the person's.
//!
//! A daemon run as a process of its own and SIGKILLed (crashed.rs) leaves its command bridges
//! as this process's grandchildren, which no guard here ends if the test then fails: a crash
//! test's bridges are URL mocks the test starts itself, held in a [`Proc`].

use std::collections::VecDeque;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use armageddon_core::secrets::{BridgeSecrets, MemorySecrets, Secrets};
use armageddond::daemon::{Config, Daemon, Running, Tuning};
use armageddond::timer::{SystemTimer, Timer};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// How long any one wait may take.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// The mock, as a command bridge runs it.
pub fn armctl() -> &'static str {
    env!("CARGO_BIN_EXE_armctl")
}

/// The daemon's log, all tests' lines: tokens are unique to a test, so a test looks for its own.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The daemon's log so far, installed once for the test binary.
pub fn log() -> String {
    static LOG: OnceLock<Log> = OnceLock::new();
    let log = LOG.get_or_init(|| {
        let log = Log::default();
        let sink = log.clone();
        let _ = armageddond::log::init(tracing::Level::DEBUG, move || sink.clone());
        log
    });
    let bytes = log.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A client of the local API, as the app: this test binary is the app (`app_path`).
pub struct Api {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
    next: u64,
    pushes: VecDeque<Value>,
}

impl Api {
    pub async fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (read, write) = stream.into_split();
        let mut api = Self {
            read: BufReader::new(read),
            write,
            next: 1,
            pushes: VecDeque::new(),
        };
        api.ok(
            "hello",
            json!({"client": "app", "client_version": "e2e", "api_version": 1}),
        )
        .await;
        api
    }

    /// The next line, or `None` if none comes within `wait` or the daemon closed.
    async fn line(&mut self, wait: Duration) -> Option<Value> {
        let mut line = String::new();
        match tokio::time::timeout(wait, self.read.read_line(&mut line)).await {
            Ok(Ok(n)) if n > 0 => Some(serde_json::from_str(&line).unwrap()),
            _ => None,
        }
    }

    /// Sends a call without waiting for its answer; returns its id.
    pub async fn send(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        let mut line =
            serde_json::to_vec(&json!({"id": id, "method": method, "params": params})).unwrap();
        line.push(b'\n');
        self.write.write_all(&line).await.unwrap();
        id
    }

    /// A call's whole answer line; pushes read meanwhile are kept.
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;
        loop {
            let line = self
                .line(DEADLINE)
                .await
                .unwrap_or_else(|| panic!("{method}: no answer within {DEADLINE:?}"));
            if line.get("id").and_then(Value::as_u64) == Some(id) {
                return line;
            }
            self.pushes.push_back(line);
        }
    }

    /// A call's result; panics on an error.
    pub async fn ok(&mut self, method: &str, params: Value) -> Value {
        let answer = self.call(method, params).await;
        match answer.get("result") {
            Some(result) => result.clone(),
            None => panic!("{method}: {answer}"),
        }
    }

    /// The next push, waiting at most `wait`.
    pub async fn push(&mut self, wait: Duration) -> Option<Value> {
        if let Some(push) = self.pushes.pop_front() {
            return Some(push);
        }
        self.line(wait).await
    }
}

/// A process a test started: SIGKILLed by its PID and reaped when dropped.
pub struct Proc(pub Child);

impl Proc {
    pub fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Sends `signal` to `pid`, one of this test's own processes.
pub fn signal(pid: u32, signal: &str) {
    let sent = Command::new("kill")
        .args([format!("-{signal}"), pid.to_string()])
        .status()
        .unwrap();
    assert!(sent.success(), "kill -{signal} {pid}");
}

/// Whether `pid` is a live process (not gone, not a zombie).
pub fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            let (_, after) = stat.rsplit_once(") ")?;
            after.chars().next()
        })
        .is_some_and(|state| state != 'Z' && state != 'X')
}

/// Every child of this process whose `ARMAGEDDON_STATE_DIR` is under `root`: what a test's
/// daemon or the test itself started, and nobody else's. Linux reads them in /proc; elsewhere
/// it's none.
pub fn children_under(root: &Path) -> Vec<u32> {
    let me = std::process::id().to_string();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let wanted = format!("ARMAGEDDON_STATE_DIR={}", root.display());
    entries
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let ppid = stat
                .rsplit_once(") ")
                .and_then(|(_, after)| after.split(' ').nth(1));
            ppid == Some(me.as_str()) && alive(*pid)
        })
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|env| {
                env.split(|b| *b == 0)
                    .any(|var| String::from_utf8_lossy(var).starts_with(&wanted))
            })
        })
        .collect()
}

/// One test's daemon, on its own folders. Dropped, it stops the daemon (which ends its command
/// bridges), kills the processes the test started, then any child of this process still
/// running from this test's folders.
pub struct E2e {
    pub root: tempfile::TempDir,
    pub secrets: Arc<dyn Secrets>,
    pub timer: Arc<dyn Timer>,
    running: Option<Running>,
    pub procs: Vec<Proc>,
    /// `--dev`: `dev.propose` is served.
    pub dev: bool,
}

impl E2e {
    /// A daemon on the real clock.
    pub async fn start() -> Self {
        Self::start_on(Arc::new(SystemTimer)).await
    }

    /// A daemon on `timer`.
    pub async fn start_on(timer: Arc<dyn Timer>) -> Self {
        let mut e2e = Self::prepare(timer);
        e2e.boot().await;
        e2e
    }

    /// A daemon on `timer` with `--dev`.
    pub async fn start_dev(timer: Arc<dyn Timer>) -> Self {
        let mut e2e = Self::prepare(timer);
        e2e.dev = true;
        e2e.boot().await;
        e2e
    }

    /// The folders and secrets, no daemon yet.
    pub fn prepare(timer: Arc<dyn Timer>) -> Self {
        log();
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            root,
            secrets: Arc::new(MemorySecrets::new()),
            timer,
            running: None,
            procs: Vec::new(),
            dev: false,
        }
    }

    pub fn path(&self, rest: &str) -> PathBuf {
        self.root.path().join(rest)
    }

    pub fn data(&self) -> PathBuf {
        self.path("data")
    }

    pub fn socket(&self) -> PathBuf {
        self.path("run/api.sock")
    }

    pub fn config(&self) -> Config {
        Config {
            data_dir: self.data(),
            socket: self.socket(),
            listen: "127.0.0.1:0".parse().unwrap(),
            secrets: self.secrets.clone(),
            timer: self.timer.clone(),
            app_path: Some(std::env::current_exe().unwrap()),
            tuning: Tuning {
                dev: self.dev,
                ..Tuning::default()
            },
        }
    }

    /// Starts the daemon on this test's folders.
    pub async fn boot(&mut self) {
        assert!(self.running.is_none());
        self.running = Some(Daemon::start(self.config()).await.unwrap());
    }

    /// Opt into the agent host with all paths supplied by the test.
    pub async fn boot_with_agents(&mut self, agents: armageddond::agents::Config) {
        self.boot_with(|config| config.tuning.agents = Some(agents))
            .await;
    }

    /// Start the daemon on this test's folders, with `tune` applied to its config last:
    /// the agent host, and the git the Coder pushes with.
    pub async fn boot_with(&mut self, tune: impl FnOnce(&mut Config)) {
        assert!(self.running.is_none());
        let mut config = self.config();
        tune(&mut config);
        self.running = Some(Daemon::start(config).await.unwrap());
    }

    pub fn running(&self) -> &Running {
        self.running.as_ref().expect("the daemon runs")
    }

    /// Where bridges push.
    pub fn base(&self) -> String {
        format!("http://{}", self.running().local_addr())
    }

    pub async fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.stop().await;
        }
    }

    /// Stop, then start on the same folders and secrets.
    pub async fn restart(&mut self) {
        self.stop().await;
        self.boot().await;
    }

    pub async fn api(&self) -> Api {
        Api::connect(&self.socket()).await
    }

    /// The mock playing `scenario`, registered as command bridge `id`.
    pub async fn command_mock(&self, api: &mut Api, id: &str, scenario: &str) -> Value {
        api.ok(
            "bridges.register",
            json!({"id": id, "name": title(id), "mode": {"mode": "command",
                   "program": armctl(), "args": ["bridge", "mock", "--scenario", scenario]}}),
        )
        .await
    }

    /// Registers URL bridge `id` on a free port, then starts the mock playing `scenario` there
    /// as a process of the test's, with the token the daemon gave and a state folder of its own.
    pub async fn url_mock(&mut self, api: &mut Api, id: &str, scenario: &str) -> UrlMock {
        let (port, token) = register_url(api, id).await;
        let state = self.path(&format!("url-bridges/{id}"));
        std::fs::create_dir_all(&state).unwrap();
        let mock = UrlMock {
            id: id.to_owned(),
            scenario: scenario.to_owned(),
            port,
            token,
            state,
        };
        let proc = mock.spawn(&self.base());
        self.procs.push(proc);
        mock
    }
}

/// Registers URL bridge `id` on a free port; the port and its token.
pub async fn register_url(api: &mut Api, id: &str) -> (u16, String) {
    let port = free_port();
    (port, register_url_at(api, id, port).await)
}

/// Registers URL bridge `id` at `127.0.0.1:port`; its token.
pub async fn register_url_at(api: &mut Api, id: &str, port: u16) -> String {
    api.ok(
        "bridges.register",
        json!({"id": id, "name": title(id), "mode": {"mode": "url",
               "base_url": format!("http://127.0.0.1:{port}")}}),
    )
    .await;
    api.ok("bridges.token", json!({"id": id})).await["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

impl E2e {
    /// The token the daemon keeps for `id` in this test's secrets.
    pub fn token(&self, id: &str) -> String {
        let db = rusqlite::Connection::open_with_flags(
            self.data().join("armageddon.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let user = armageddon_core::store::keyring_user(
            &db,
            &armageddon_proto::BridgeId::try_from(id).unwrap(),
        )
        .unwrap()
        .unwrap();
        let item = self
            .secrets
            .get(&user)
            .unwrap()
            .expect("the bridge has its secrets");
        BridgeSecrets::from_json(&item)
            .unwrap()
            .token
            .expose()
            .to_owned()
    }

    /// Waits until `check` gives something, asking again after each push on `topic`; panics
    /// with `what` after [`DEADLINE`].
    pub async fn until<T>(
        &self,
        topic: &str,
        what: &str,
        mut check: impl AsyncFnMut(&mut Api) -> Option<T>,
    ) -> T {
        let mut watch = self.api().await;
        watch.ok("subscribe", json!({"topic": topic})).await;
        let mut api = self.api().await;
        let start = tokio::time::Instant::now();
        loop {
            if let Some(found) = check(&mut api).await {
                return found;
            }
            let left = DEADLINE.saturating_sub(start.elapsed());
            assert!(!left.is_zero(), "{what}: not within {DEADLINE:?}");
            // A push, or a lull of a second: what changes without a push (a stored state, a
            // bridge's process) is asked again then.
            let _ = watch.push(left.min(Duration::from_secs(1))).await;
        }
    }
}

impl Drop for E2e {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    let _ = tokio::time::timeout(DEADLINE, running.stop()).await;
                });
            });
        }
        self.procs.clear();
        for pid in children_under(self.root.path()) {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Whether `id`'s first-start history is all stored. The mock queues its whole history before
/// any live scan, and the SDK's outbox delivers in order; a history ends a minute before the
/// mock's start, which is after the bridge was registered. So once a report for a window ending
/// after the registration is in, a live scan is, and everything queued before it.
pub async fn history_played(api: &mut Api, id: &str) -> bool {
    let bridge = api.ok("bridges.get", json!({"id": id})).await;
    let Some(registered) = time(&bridge["registered_at"]) else {
        return false;
    };
    let coverage = api.ok("coverage", json!({"bridge": id})).await;
    coverage["scopes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|scope| {
            scope["timeline"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|segment| time(&segment["to"]).is_some_and(|to| to >= registered))
        })
}

/// A JSON time.
pub fn time(value: &Value) -> Option<jiff::Timestamp> {
    value.as_str()?.parse().ok()
}

/// A URL-mode mock the test runs.
#[derive(Clone, Debug)]
pub struct UrlMock {
    pub id: String,
    pub scenario: String,
    pub port: u16,
    pub token: String,
    pub state: PathBuf,
}

impl UrlMock {
    /// `armctl bridge mock --scenario … --port …`, pushing to `daemon`.
    pub fn spawn(&self, daemon: &str) -> Proc {
        let log = std::fs::File::create(self.state.with_extension("log")).unwrap();
        Proc(
            Command::new(armctl())
                .env_clear()
                .env("HOME", &self.state)
                .env("ARMAGEDDON_URL", daemon)
                .env("ARMAGEDDON_BRIDGE_ID", &self.id)
                .env("ARMAGEDDON_TOKEN", &self.token)
                .env("ARMAGEDDON_PROTOCOL", "1")
                .env("ARMAGEDDON_STATE_DIR", &self.state)
                .args(["bridge", "mock", "--scenario", &self.scenario])
                .args(["--port", &self.port.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log)
                .spawn()
                .unwrap(),
        )
    }
}

pub use crate::port::free_port;

/// How often [`run_copy`] tries a copy that is still busy, 20 ms apart.
#[cfg(target_os = "linux")]
const BUSY_TRIES: u32 = 100;

/// Runs `command`, a copy of this test binary, to completion. A sibling test
/// that forks while the copy is being written holds its write descriptor until
/// that child execs, and Linux refuses to exec a file open for writing
/// (ETXTBSY). Renaming keeps the inode, so wait briefly for it to close.
#[cfg(target_os = "linux")]
pub async fn run_copy(command: &mut tokio::process::Command) -> std::process::Output {
    for _ in 0..BUSY_TRIES {
        match command.output().await {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            result => return result.unwrap(),
        }
    }
    panic!("the copied executable stayed busy for {BUSY_TRIES} tries")
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_copy_still_open_for_writing_runs_once_released() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("busy-copy");
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    // A writer the child of a concurrent fork would still hold.
    let writer = std::fs::OpenOptions::new().write(true).open(&copy).unwrap();
    let mut command = tokio::process::Command::new(&copy);
    command
        .args(["--exact", "no::such::test"])
        .env_clear()
        .kill_on_drop(true);
    assert_eq!(
        command.output().await.unwrap_err().kind(),
        std::io::ErrorKind::ExecutableFileBusy
    );
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(writer);
    });
    assert!(run_copy(&mut command).await.status.success());
    release.await.unwrap();
}

/// A bridge's name, as the person would give it.
fn title(id: &str) -> String {
    match id {
        "gitlab" => "GitLab".to_owned(),
        _ => {
            let mut chars = id.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// Every file under `dir` with its bytes.
pub fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(folder) = todo.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                todo.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.push((path, bytes));
            }
        }
    }
    out
}

/// Whether `needle` is anywhere in `hay`.
pub fn holds(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// A line of text with every RFC 3339 time in it replaced by `<t>`.
pub fn masked_line(line: &str) -> String {
    line.split(' ')
        .map(|word| {
            word.split('–')
                .map(|part| {
                    let bare = part.trim_end_matches(',');
                    if bare.parse::<jiff::Timestamp>().is_ok() {
                        part.replace(bare, "<t>")
                    } else {
                        part.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("–")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs armctl's `args` against this test's socket; its stdout.
pub fn armctl_out(socket: &Path, args: &[&str]) -> String {
    let output = Command::new(armctl())
        .arg("--socket")
        .arg(socket)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "armctl {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut out = std::io::stdout();
    let _ = out.flush();
    String::from_utf8(output.stdout).unwrap()
}

/// A bridge the test plays: its §9 server answers health `ok`, settings with revision `r1`, and
/// `202` to every other call, and never pushes anything on its own. The test pushes as it.
pub struct Played {
    pub url: String,
    /// Each call it was given: `METHOD path`.
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl Played {
    pub fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let seen = seen.clone();
                std::thread::spawn(move || played_answer(stream, &seen));
            }
        });
        Self { url, calls }
    }

    /// A hello for it: scopes `dms` and `mentions` every 300 s, events `message.dm` and
    /// `message.mention`, and `thread` requests.
    pub fn hello(&self) -> Value {
        json!({"protocol": "1.0", "bridge": {"name": "played", "version": "0.1.0"},
               "base_url": self.url, "system": "slack", "state": "ok",
               "scopes": [{"id": "dms", "label": "Direct messages", "kind": "dms",
                           "interval_seconds": 300},
                          {"id": "mentions", "label": "Mentions", "kind": "search",
                           "interval_seconds": 300}],
               "event_kinds": ["message.dm", "message.mention"],
               "action_kinds": [{"kind": "test.echo", "label": "Echo", "preconditions": []}],
               "request_kinds": [{"kind": "thread", "label": "Read a thread"},
                                 {"kind": "test.ping"}]})
    }
}

fn played_answer(mut stream: std::net::TcpStream, calls: &Mutex<Vec<String>>) {
    use std::io::{BufRead as _, Read as _};
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut request = String::new();
        if reader.read_line(&mut request).unwrap_or(0) == 0 {
            return;
        }
        let mut length = 0;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            if header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let mut words = request.split(' ');
        let call = format!(
            "{} {}",
            words.next().unwrap_or_default(),
            words.next().unwrap_or_default()
        );
        calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call.clone());
        let (status, body) = if call.starts_with("GET /v1/health") {
            (
                "200 OK",
                r#"{"state":"ok","message":null,"version":"0.1.0"}"#,
            )
        } else {
            ("202 Accepted", r#"{"status":"accepted"}"#)
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        if stream.write_all(reply.as_bytes()).is_err() {
            return;
        }
    }
}

impl E2e {
    /// Registers URL bridge `id` at the played bridge, and pushes its hello; its token.
    pub async fn played(&self, api: &mut Api, id: &str, played: &Played) -> String {
        register_played(&self.base(), api, id, played).await
    }

    /// POSTs `body` to the daemon's ingest as the bridge whose token this is.
    pub async fn push(&self, token: &str, path: &str, body: &Value) -> (u16, Value) {
        push_to(&self.base(), token, path, body).await
    }
}

/// Registers URL bridge `id` at the played bridge, and pushes its hello to the daemon at
/// `base`; its token.
pub async fn register_played(base: &str, api: &mut Api, id: &str, played: &Played) -> String {
    api.ok(
        "bridges.register",
        json!({"id": id, "name": title(id), "mode": {"mode": "url", "base_url": played.url}}),
    )
    .await;
    let token = api.ok("bridges.token", json!({"id": id})).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, body) = push_to(base, &token, "/v1/hello", &played.hello()).await;
    assert_eq!(status, 200, "{body}");
    token
}

/// POSTs `body` to the daemon's ingest at `base` as the bridge whose token this is.
pub async fn push_to(base: &str, token: &str, path: &str, body: &Value) -> (u16, Value) {
    let answer = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(body).unwrap())
        .send()
        .await
        .unwrap();
    let status = answer.status().as_u16();
    let body = serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap_or(Value::Null);
    (status, body)
}
