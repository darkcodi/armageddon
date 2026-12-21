//! `armctl mcp`, the real binary, between a client on its stdio and a real endpoint serving a
//! fake host (M6-mcp). This test process plays claude: it is the relay's parent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::fake::FakeHost;
use armageddon_agents::mcp::endpoint::{End, Endpoint, SECRET_ENV};
use armageddon_agents::mcp::{Bounds, RunRef, Server};
use armageddon_agents::model::{AgentKind, McpTool, SubagentCapability};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const WAIT: Duration = Duration::from_secs(10);

fn dir() -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("mcp").tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

struct Relay {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

fn relay(socket: &Path, secret: Option<&str>) -> Relay {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_armctl"));
    cmd.args(["mcp", "--socket"])
        .arg(socket)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(s) = secret {
        cmd.env(SECRET_ENV, s);
    }
    let mut child = cmd.spawn().unwrap();
    let stdin = child.stdin.take();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    Relay {
        child,
        stdin,
        stdout,
    }
}

impl Relay {
    async fn send(&mut self, v: &Value) {
        self.raw(v.to_string().as_bytes()).await;
    }

    async fn raw(&mut self, b: &[u8]) {
        let i = self.stdin.as_mut().unwrap();
        i.write_all(b).await.unwrap();
        i.write_all(b"\n").await.unwrap();
        i.flush().await.unwrap();
    }

    async fn recv(&mut self) -> Option<Value> {
        let mut line = String::new();
        let n = tokio::time::timeout(WAIT, self.stdout.read_line(&mut line))
            .await
            .expect("no line in time")
            .unwrap();
        (n > 0).then(|| serde_json::from_str(&line).unwrap())
    }

    async fn ask(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        let v = self.recv().await.unwrap();
        assert_eq!(v["id"], id, "{v}");
        v
    }

    /// Its exit code and stderr, once it has exited.
    async fn exit(mut self) -> (i32, String) {
        drop(self.stdin.take());
        let out = tokio::time::timeout(WAIT, self.child.wait_with_output())
            .await
            .expect("it didn't exit in time")
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

fn endpoint(d: &Path) -> Endpoint {
    let e = Endpoint::bind(d).unwrap();
    e.parent().set(std::process::id());
    e
}

#[tokio::test(flavor = "multi_thread")]
async fn it_relays_a_whole_session_and_exits_when_claude_closes() {
    let d = dir();
    let e = endpoint(d.path());
    let (socket, secret) = (e.path().to_owned(), e.secret().to_owned());
    let host = FakeHost::new(AgentKind::Lead, SubagentCapability::ReadOnly);
    let server = Server::new(
        Arc::new(host.clone()),
        RunRef("r".into()),
        Bounds::default(),
    );
    let served = tokio::spawn(e.serve(server));
    let mut r = relay(&socket, Some(&secret));
    let v = r
        .ask(0, "initialize", json!({"protocolVersion": "2025-11-25"}))
        .await;
    assert_eq!(v["result"]["serverInfo"]["name"], "armageddon");
    r.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
    let v = r.ask(1, "tools/list", json!({})).await;
    let tools = v["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 16);
    assert!(tools.iter().any(|t| t["name"] == "withdraw_proposal"));
    assert!(tools.iter().any(|t| t["name"] == "spawn_subagent"));
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "propose_archive_workstream")
    );
    assert!(tools.iter().any(|t| t["name"] == "propose_unlink_events"));
    assert!(tools.iter().any(|t| t["name"] == "pin_set"));
    assert!(tools.iter().all(|t| t["name"] != "bridge_request"));
    let v = r
        .ask(
            2,
            "tools/call",
            json!({"name": "events_search", "arguments": {"query": "deploy"}}),
        )
        .await;
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("<<<DATA "), "{text}");
    assert_eq!(host.calls()[0].0, McpTool::EventsSearch);
    assert!(!socket.exists(), "the socket goes once the relay is in");
    let (code, stderr) = r.exit().await;
    assert_eq!((code, stderr.as_str()), (0, ""));
    let end = tokio::time::timeout(WAIT, served).await.unwrap().unwrap();
    assert_eq!(end, End::Closed);
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_left_when_the_daemon_goes_are_answered_and_it_exits() {
    let d = dir();
    let e = endpoint(d.path());
    let (socket, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    let mut r = relay(&socket, Some(&secret));
    let stream = tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut daemon = BufReader::new(stream);
    r.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {}}))
        .await;
    r.send(&json!({"jsonrpc": "2.0", "id": "two", "method": "tools/call", "params": {}}))
        .await;
    r.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {}}))
        .await;
    r.send(
        &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3}}),
    )
    .await;
    r.send(&json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}))
        .await;
    // The daemon reads all five, answers the ping, then goes.
    for _ in 0..5 {
        let mut line = String::new();
        tokio::time::timeout(WAIT, daemon.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
    }
    let mut stream = daemon.into_inner();
    stream
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{}}\n")
        .await
        .unwrap();
    assert_eq!(r.recv().await.unwrap()["id"], 4);
    drop(stream);
    let mut gone = Vec::new();
    while let Some(v) = r.recv().await {
        assert_eq!(v["error"]["code"], -32000, "{v}");
        assert_eq!(
            v["error"]["message"],
            "Armageddon's daemon closed the connection; the call didn't finish"
        );
        gone.push(v["id"].clone());
    }
    let gone: std::collections::BTreeSet<String> = gone.iter().map(Value::to_string).collect();
    assert_eq!(gone, ["1".to_owned(), "\"two\"".to_owned()].into());
    let (code, _) = r.exit().await;
    assert_eq!(code, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_over_the_bound_is_answered_by_the_relay_and_it_goes_on() {
    let d = dir();
    let e = endpoint(d.path());
    let (socket, secret) = (e.path().to_owned(), e.secret().to_owned());
    let host = FakeHost::new(AgentKind::Subagent, SubagentCapability::ReadOnly);
    let server = Server::new(Arc::new(host), RunRef("r".into()), Bounds::default());
    let served = tokio::spawn(e.serve(server));
    let mut r = relay(&socket, Some(&secret));
    let long = vec![b'a'; 1024 * 1024 + 1];
    r.raw(&long).await;
    let v = r.recv().await.unwrap();
    assert_eq!(
        (v["error"]["code"].as_i64(), &v["id"]),
        (Some(-32600), &Value::Null)
    );
    assert_eq!(r.ask(1, "ping", json!({})).await["result"], json!({}));
    assert_eq!(r.exit().await.0, 0);
    tokio::time::timeout(WAIT, served).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_its_secret_or_its_socket_it_exits_with_a_line() {
    let d = dir();
    let e = endpoint(d.path());
    let socket = e.path().to_owned();
    let (code, stderr) = relay(&socket, None).exit().await;
    assert_eq!(code, 1);
    assert!(stderr.contains(SECRET_ENV), "{stderr}");
    // An empty secret is no secret.
    let (code, stderr) = relay(&socket, Some("")).exit().await;
    assert_eq!(code, 1);
    assert_eq!(
        stderr.trim_end(),
        format!("armctl mcp: no {SECRET_ENV} in the environment")
    );
    // The line names the socket it couldn't reach.
    let missing = d.path().join("missing.sock");
    let (code, stderr) = relay(&missing, Some("x")).exit().await;
    assert_eq!(code, 1);
    let want = format!(
        "armctl mcp: couldn't reach the run's endpoint at {}: ",
        missing.display()
    );
    assert!(stderr.starts_with(&want), "{stderr}");
    drop(e);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_secret_is_closed_and_the_relay_exits() {
    let d = dir();
    let e = endpoint(d.path());
    let socket = e.path().to_owned();
    let accepted = tokio::spawn(
        e.with_bounds(Duration::from_secs(2), Duration::from_secs(1))
            .accept(),
    );
    let mut r = relay(&socket, Some("0000"));
    // claude's stdin stays open: the endpoint's close alone ends the relay.
    let status = tokio::time::timeout(WAIT, r.child.wait())
        .await
        .expect("it didn't exit in time")
        .unwrap();
    assert_eq!(status.code(), Some(0));
    assert!(r.stdin.is_some());
    let end = tokio::time::timeout(WAIT, accepted).await.unwrap().unwrap();
    assert_eq!(end.err(), Some(End::NeverConnected));
}
