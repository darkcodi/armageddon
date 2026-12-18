//! A daemon SIGKILLed right after it acknowledged a push has kept what it acknowledged (SPEC
//! §17.2): the daemon here is this test binary run again as a process of its own
//! ([`daemon_process`]), with its secrets in a file, so the kill takes nothing in-process with
//! it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use armageddon_core::secrets::{Secrets, SecretsError};
use armageddond::daemon::{Config, Daemon, Tuning};
use armageddond::timer::SystemTimer;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use crate::harness::{Api, DEADLINE, Played, Proc, free_port, push_to, register_played, signal};

/// The test's folder, for [`daemon_process`].
const ROOT: &str = "ARMAGEDDON_E2E_ROOT";
/// The port it listens on.
const PORT: &str = "ARMAGEDDON_E2E_PORT";
/// What it prints once it serves.
const READY: &str = "e2e daemon ready";
/// Set to `production` only by [`Process::start_with`]: the child runs agents exactly as
/// production does, discovering `claude` on its own PATH.
const AGENTS: &str = "ARMAGEDDON_E2E_AGENTS";

/// Secrets in a JSON file, 0600: what a daemon in another process keeps across a kill.
pub struct FileSecrets {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileSecrets {
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn read(&self) -> Result<BTreeMap<String, String>, SecretsError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| SecretsError::Failed(e.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(SecretsError::Failed(e.to_string())),
        }
    }

    fn write(&self, items: &BTreeMap<String, String>) -> Result<(), SecretsError> {
        let failed = |e: std::io::Error| SecretsError::Failed(e.to_string());
        let next = self.path.with_extension("next");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&next)
            .map_err(failed)?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec(items).unwrap_or_default())
            .map_err(failed)?;
        file.sync_all().map_err(failed)?;
        std::fs::rename(&next, &self.path).map_err(failed)
    }
}

impl Secrets for FileSecrets {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(self.read()?.remove(user))
    }

    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut items = self.read()?;
        items.insert(user.to_owned(), secret.to_owned());
        self.write(&items)
    }

    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut items = self.read()?;
        items.remove(user);
        self.write(&items)
    }
}

/// The daemon, when this binary is run as one: with `ARMAGEDDON_E2E_ROOT` and
/// `ARMAGEDDON_E2E_PORT` set, it serves that folder on that port until it is killed, or until
/// SIGTERM stops it as the daemon's own binary stops: `Running::stop`, then exit 0. Without
/// them, as in any test run, it returns at once.
#[test]
#[ignore = "the daemon a test runs as a process of its own"]
pub(crate) fn daemon_process() {
    let (Some(root), Some(port)) = (std::env::var_os(ROOT), std::env::var_os(PORT)) else {
        return;
    };
    let root = PathBuf::from(root);
    let port: u16 = port.to_str().unwrap().parse().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let config = Config {
            data_dir: root.join("data"),
            socket: root.join("run/api.sock"),
            listen: std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            secrets: Arc::new(FileSecrets {
                path: root.join("secrets.json"),
                lock: Mutex::new(()),
            }),
            timer: Arc::new(SystemTimer),
            app_path: Some(std::env::current_exe().unwrap()),
            tuning: Tuning {
                agents: (std::env::var_os(AGENTS).as_deref() == Some("production".as_ref()))
                    .then_some(armageddond::agents::Config::Production),
                ..Tuning::default()
            },
        };
        use tokio::signal::unix::{SignalKind, signal as listen};
        let mut term = listen(SignalKind::terminate()).unwrap();
        let running = Daemon::start(config).await.unwrap();
        println!("{READY}");
        term.recv().await;
        running.stop().await;
    });
}

/// This binary run as the daemon on `root`, once it serves.
pub(crate) struct Process {
    pub(crate) proc: Proc,
    pub(crate) base: String,
}

impl Process {
    pub(crate) fn start(root: &Path) -> Self {
        let path = std::env::var_os("PATH").unwrap_or_default();
        Self::spawn(root, &[("PATH".into(), path)])
    }

    /// The daemon with agents on as in production, in `env` alone: its own PATH (where it
    /// finds `claude`), HOME, TMPDIR and XDG_RUNTIME_DIR, never the test's or the person's.
    pub(crate) fn start_with(root: &Path, env: &[(OsString, OsString)]) -> Self {
        let mut env = env.to_vec();
        env.push((AGENTS.into(), "production".into()));
        Self::spawn(root, &env)
    }

    fn spawn(root: &Path, env: &[(OsString, OsString)]) -> Self {
        let port = free_port();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "killed::daemon_process",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .env(ROOT, root)
            .env(PORT, port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let proc = Proc(child);
        // Its word that it serves, with the deadline: a reader thread, as a pipe has no timeout.
        let (ready, said) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if line == READY {
                    let _ = ready.send(());
                }
            }
        });
        said.recv_timeout(DEADLINE)
            .expect("the daemon process serves within the deadline");
        Self {
            proc,
            base: format!("http://127.0.0.1:{port}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_killed_right_after_it_acknowledged_a_push_has_it() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::set_permissions(&run, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let socket = run.join("api.sock");

    let mut first = Process::start(root.path());
    let mut api = Api::connect(&socket).await;
    let played = Played::start();
    let token = register_played(&first.base, &mut api, "played", &played).await;
    let to = Timestamp::now();
    let from = to - SignedDuration::from_mins(5);
    let events: Vec<Value> = (1..=3)
        .map(|n| {
            json!({"id": format!("slack:msg:D1:{n}.0"), "kind": "message.dm",
                   "occurred_at": (from + SignedDuration::from_mins(n)).to_string(),
                   "scope": "dms", "subject": format!("slack:msg:D1:{n}.0"),
                   "text": format!("message {n}"), "scan_id": "s-1"})
        })
        .collect();
    let (status, body) = push_to(
        &first.base,
        &token,
        "/v1/events",
        &json!({"events": events}),
    )
    .await;
    assert_eq!((status, &body["accepted"]), (200, &json!(3)), "{body}");
    let report = json!({"scan_id": "s-1", "scope": "dms",
                        "window": {"from": from.to_string(), "to": to.to_string()},
                        "status": "complete", "events": 3,
                        "started_at": to.to_string(), "finished_at": to.to_string()});
    let (status, body) = push_to(
        &first.base,
        &token,
        "/v1/scans",
        &json!({"scans": [report]}),
    )
    .await;
    assert_eq!((status, &body["accepted"]), (200, &json!(1)), "{body}");
    // Acknowledged: kill it at once.
    signal(first.proc.pid(), "KILL");
    let ended = first.proc.0.wait().unwrap();
    assert_eq!(ended.signal(), Some(9), "{ended:?}");
    drop(api);

    let second = Process::start(root.path());
    let mut api = Api::connect(&socket).await;
    let found = api
        .ok("events.search", json!({"text": "", "bridge": "played"}))
        .await;
    let mut ids: Vec<&str> = found["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event"]["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        ["slack:msg:D1:1.0", "slack:msg:D1:2.0", "slack:msg:D1:3.0"]
    );
    let coverage = api.ok("coverage", json!({"bridge": "played"})).await;
    let dms = coverage["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scope"] == "dms")
        .cloned()
        .unwrap();
    assert_eq!(
        crate::harness::time(&dms["complete_until"]),
        Some(to),
        "{coverage}"
    );
    // Its token, and its hello, are still the daemon's.
    let (status, body) = push_to(
        &second.base,
        &token,
        "/v1/status",
        &json!({"state": "ok", "message": null}),
    )
    .await;
    assert_eq!(status, 204, "{body}");
    let bridge = api.ok("bridges.get", json!({"id": "played"})).await;
    assert_eq!(bridge["status"]["state"], "ok", "{bridge}");
}
