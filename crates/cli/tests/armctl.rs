//! armctl's commands against a daemon in-process: each one's `--json` is the method's result
//! as the daemon gives it, its plain form a line each, an API error exits 1 and no daemon 69.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use armageddon_core::secrets::{BridgeSecrets, MemorySecrets, Secrets};
use armageddond::daemon::{Config, Daemon, Running, Tuning};
use armageddond::timer::SystemTimer;
use serde_json::{Value, json};

/// A bridge's §9 server that accepts every request and says ok to health.
fn bridge_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            std::thread::spawn(move || answer(stream));
        }
    });
    url
}

fn answer(mut stream: std::net::TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut request = String::new();
        if reader.read_line(&mut request).unwrap_or(0) == 0 {
            return;
        }
        let mut length = 0;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let (status, body) = if request.starts_with("GET /v1/health") {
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

/// A plain client of the local API, as the app: this test binary is the app.
struct Api {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

impl Api {
    fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).unwrap();
        let mut api = Self {
            reader: BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
            next: 1,
        };
        api.call(
            "hello",
            json!({"client": "app", "client_version": "test", "api_version": 1}),
        );
        api
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let mut line =
            serde_json::to_vec(&json!({"id": id, "method": method, "params": params})).unwrap();
        line.push(b'\n');
        self.writer.write_all(&line).unwrap();
        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["id"] == id {
                return value
                    .get("result")
                    .cloned()
                    .unwrap_or_else(|| panic!("{method}: {value}"));
            }
        }
    }
}

struct Setup {
    _root: tempfile::TempDir,
    socket: PathBuf,
    runtime: tokio::runtime::Runtime,
    running: Option<Running>,
    api: Api,
}

impl Drop for Setup {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            self.runtime.block_on(running.stop());
        }
    }
}

fn now_minus(seconds: i64) -> String {
    (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds)).to_string()
}

/// A daemon with a URL bridge that said hello, pushed an event and a scan.
fn setup() -> Setup {
    let root = tempfile::tempdir().unwrap();
    let run = root.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = run.join("api.sock");
    let secrets = Arc::new(MemorySecrets::new());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let running = runtime
        .block_on(Daemon::start(Config {
            data_dir: root.path().join("data"),
            socket: socket.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
            secrets: secrets.clone(),
            timer: Arc::new(SystemTimer),
            app_path: Some(std::env::current_exe().unwrap()),
            tuning: Tuning::default(),
        }))
        .unwrap();
    let base = format!("http://{}", running.local_addr());
    let mut api = Api::connect(&socket);
    let url = bridge_server();
    api.call(
        "bridges.register",
        json!({"id": "splunk", "name": "Splunk", "mode": {"mode": "url", "base_url": url}}),
    );
    let db = rusqlite::Connection::open_with_flags(
        root.path().join("data").join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let user = armageddon_core::store::keyring_user(
        &db,
        &armageddon_proto::BridgeId::try_from("splunk").unwrap(),
    )
    .unwrap()
    .unwrap();
    let item = secrets.get(&user).unwrap().unwrap();
    let token = BridgeSecrets::from_json(&item).unwrap().token;
    let push = |path: &str, body: Value| {
        runtime.block_on(async {
            let r = reqwest::Client::new()
                .post(format!("{base}{path}"))
                .header("authorization", format!("Bearer {}", token.expose()))
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&body).unwrap())
                .send()
                .await
                .unwrap();
            let status = r.status();
            let text = r.text().await.unwrap_or_default();
            assert!(status.is_success(), "{path}: {status} {text}");
        });
    };
    push(
        "/v1/hello",
        json!({"protocol": "1.0", "bridge": {"name": "splunk-bridge", "version": "0.1.0"},
               "base_url": url, "system": "splunk", "state": "ok",
               "scopes": [{"id": "saved:p95", "label": "p95", "kind": "saved search",
                           "interval_seconds": 300}],
               "event_kinds": ["alert.fired"],
               "action_kinds": [{"kind": "test.echo", "label": "Echo", "payload_schema": null,
                                 "preconditions": []}],
               "request_kinds": [{"kind": "scan"}, {"kind": "test.ping"}]}),
    );
    push(
        "/v1/events",
        json!({"events": [{"id": "splunk:hit:1", "kind": "alert.fired",
                           "occurred_at": now_minus(120), "observed_at": now_minus(60),
                           "scope": "saved:p95", "subject": "splunk:alert:p95",
                           "subject_title": "checkout p95 over 2 s\nfor 5 minutes",
                           "text": "p95 2.3 s", "text_format": "plain",
                           "mentions_me": false, "refs": []}]}),
    );
    push(
        "/v1/scans",
        json!({"scans": [{"scan_id": "p95-1", "scope": "saved:p95",
                          "window": {"from": now_minus(3600), "to": now_minus(1800)},
                          "status": "complete", "events": 1,
                          "started_at": now_minus(30), "finished_at": now_minus(30)}]}),
    );
    Setup {
        _root: root,
        socket,
        runtime,
        running: Some(running),
        api,
    }
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

fn armctl(socket: &Path, args: &[&str]) -> Ran {
    let out = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(args)
        .arg("--socket")
        .arg(socket)
        .output()
        .unwrap();
    Ran {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

fn json_of(ran: &Ran) -> Value {
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    serde_json::from_str(&ran.stdout).unwrap_or_else(|e| panic!("{e}: {}", ran.stdout))
}

#[test]
fn each_command_s_json_is_the_method_s_result() {
    let mut s = setup();
    let (from, to) = (now_minus(86_400), now_minus(0));
    let cases: Vec<(Vec<&str>, &str, Value)> = vec![
        (vec!["status"], "status", json!({})),
        (vec!["bridges"], "bridges.list", json!({})),
        (
            vec![
                "events", "search", "p95", "--bridge", "splunk", "--limit", "5",
            ],
            "events.search",
            json!({"text": "p95", "bridge": "splunk", "limit": 5}),
        ),
        (
            vec!["events", "search"],
            "events.search",
            json!({"text": ""}),
        ),
        (
            vec![
                "coverage",
                "splunk",
                "saved:p95",
                "--from",
                &from,
                "--to",
                &to,
            ],
            "coverage",
            json!({"bridge": "splunk", "scope": "saved:p95", "from": from, "to": to}),
        ),
    ];
    for (args, method, params) in cases {
        let mut with_json = args.clone();
        with_json.push("--json");
        let printed = json_of(&armctl(&s.socket, &with_json));
        let called = s.api.call(method, params);
        assert_eq!(printed, called, "armctl {args:?}");
    }
    // A scan's id is new each time: the same keys, an id each.
    let printed = json_of(&armctl(
        &s.socket,
        &["scan", "splunk", "saved:p95", "--json"],
    ));
    let called = s.api.call(
        "bridges.scan_now",
        json!({"id": "splunk", "scopes": ["saved:p95"]}),
    );
    assert_eq!(
        printed.as_object().unwrap().keys().collect::<Vec<_>>(),
        called.as_object().unwrap().keys().collect::<Vec<_>>()
    );
    assert!(printed["request_id"].is_string());
}

#[test]
fn each_command_s_plain_form_is_a_line_each() {
    let s = setup();
    let ran = armctl(&s.socket, &["status"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.starts_with("armageddond "), "{}", ran.stdout);
    assert!(ran.stdout.contains("bridges  1: 1 ok"), "{}", ran.stdout);

    let ran = armctl(&s.socket, &["bridges"]);
    assert_eq!(ran.stdout.lines().count(), 1, "{}", ran.stdout);
    // Last: when it was last heard from, to the second.
    let (line, heard) = ran.stdout.trim_end().split_once("  last heard ").unwrap();
    assert!(heard.len() == 20 && heard.ends_with('Z'), "{heard}");
    let words: Vec<&str> = line.split_whitespace().collect();
    // Its one scope is fresh, though its last window ended 30 minutes ago: it has just been
    // added, and a scope is watched 3 intervals before it can be stale (SPEC §11.3). All fresh,
    // the line counts nothing.
    assert_eq!(words, ["splunk", "ok", "Splunk"]);

    let ran = armctl(&s.socket, &["events", "search", "p95"]);
    assert_eq!(ran.stdout.lines().count(), 1, "{}", ran.stdout);
    assert!(
        ran.stdout.contains("splunk") && ran.stdout.contains("alert.fired"),
        "{}",
        ran.stdout
    );
    // The title, on one line.
    assert!(
        ran.stdout.contains("checkout p95 over 2 s for 5 minutes"),
        "{}",
        ran.stdout
    );

    let ran = armctl(&s.socket, &["coverage", "splunk"]);
    assert_eq!(ran.stdout.lines().count(), 1, "{}", ran.stdout);
    assert!(ran.stdout.contains("saved:p95"), "{}", ran.stdout);
    assert!(ran.stdout.contains(" fresh "), "{}", ran.stdout);

    let ran = armctl(&s.socket, &["scan", "splunk"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.lines().count(), 1, "{}", ran.stdout);
}

/// armctl with `args`, its stdout `stdout`: its exit code and its stderr.
fn armctl_to(args: &[&str], stdout: impl Into<std::process::Stdio>) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(args)
        .stdout(stdout)
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

/// QA 13101f2's NOTE: `armctl events search | head -1` panicked, exit 101. A reader that stops
/// reading ends each command that prints quietly: exit 0, nothing on stderr.
#[test]
fn a_reader_that_stops_reading_ends_armctl_quietly() {
    let s = setup();
    let socket = s.socket.to_str().unwrap();
    let commands: [&[&str]; 7] = [
        &["status"],
        &["bridges"],
        &["bridges", "--json"],
        &["events", "search", "p95"],
        &["coverage", "splunk"],
        &["scan", "splunk"],
        &["doctor"],
    ];
    for args in commands {
        let mut args = args.to_vec();
        if args[0] != "doctor" {
            args.extend(["--socket", socket]);
        }
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let (code, stderr) = armctl_to(&args, writer);
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
        assert_eq!(stderr, "", "{args:?}");
    }
}

/// Another stdout error is named once, and armctl exits 74.
#[cfg(target_os = "linux")]
#[test]
fn a_stdout_that_fails_otherwise_is_named_once_exit_74() {
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let (code, stderr) = armctl_to(&["doctor"], full);
    assert_eq!(code, Some(74));
    assert_eq!(
        stderr,
        "armctl: stdout: No space left on device (os error 28)\n"
    );
}

#[test]
fn a_refusal_exits_1_with_its_code_and_no_daemon_exits_69() {
    let s = setup();
    let ran = armctl(&s.socket, &["scan", "nobody"]);
    assert_eq!(ran.code, 1);
    assert!(
        ran.stderr.starts_with("armctl: not_found: "),
        "{}",
        ran.stderr
    );
    let ran = armctl(&s.socket, &["scan", "Not An Id"]);
    assert_eq!(ran.code, 1);
    assert!(
        ran.stderr.starts_with("armctl: invalid_params: "),
        "{}",
        ran.stderr
    );

    let nowhere = s.socket.with_file_name("none.sock");
    for args in [
        &["status"][..],
        &["bridges", "--json"],
        &["events", "search", "x"],
    ] {
        let ran = armctl(&nowhere, args);
        assert_eq!(ran.code, 69, "{args:?}");
        assert!(
            ran.stderr.contains(nowhere.to_str().unwrap()),
            "{}",
            ran.stderr
        );
    }
}

#[test]
fn the_socket_and_json_may_come_before_the_command() {
    let mut s = setup();
    let out = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .arg("--socket")
        .arg(&s.socket)
        .args(["--json", "bridges"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed, s.api.call("bridges.list", json!({})));
    let out = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .arg("--socket")
        .arg(&s.socket)
        .args(["events", "search", "p95"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap().lines().count(), 1);
}

#[test]
fn doctor_probe_checks_git_floor_with_wrapper_script() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let fake_claude = script("claude-none", "exit 1");
    let old_git = script("git-old", "echo 'git version 2.30.2'");
    let ok_git = script("git-ok", "echo 'git version 2.39.5 (Apple Git-154)'");

    // Human output with an old git: FAIL git with exact version-floor words.
    let out = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args([
            "doctor",
            "--probe",
            "--only",
            "tools",
            "--data-dir",
            dir.path().to_str().unwrap(),
            "--claude",
            fake_claude.to_str().unwrap(),
            "--git",
            old_git.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains(
            "FAIL     git               Git 2.30.2 is too old for Armageddon's Coder (needs 2.32.0 or newer).\n"
        ),
        "{text}"
    );

    // JSON output with an old git and with an Apple Git that meets the floor.
    for (bin, ok, version) in [
        (&old_git, false, "2.30.2"),
        (&ok_git, true, "2.39.5 (Apple Git-154)"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_armctl"))
            .args([
                "doctor",
                "--probe",
                "--json",
                "--only",
                "tools",
                "--data-dir",
                dir.path().to_str().unwrap(),
                "--claude",
                fake_claude.to_str().unwrap(),
                "--git",
                bin.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "claude failed so overall exits 1");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["git"]["ok"], ok, "{report}");
        assert_eq!(report["git"]["version"], version, "{report}");
    }
}
