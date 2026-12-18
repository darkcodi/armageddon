//! Regression and red-proof integration tests for `SEC-daemon-ipc-ingest`.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::bridge_run::log::LogLine;
use armageddon_core::clock::SystemClock;
use armageddon_core::token::Token;
use armageddon_proto::BridgeId;
use armageddon_proto::local_api::bridges::{DaemonEvent, Event as BridgeEvent, Exit, StopReason};
use armageddond::changes::Changes;
use armageddond::daemon::{Daemon, StartError};
use armageddond::registry::{NewBridge, NewMode};
use armageddond::supervisor::{
    BridgeCommand, Launch, RunState, Supervisor, SupervisorConfig, SupervisorError, Timing,
};
use common::api::{Client, Harness, Options};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};

const WITHIN: Duration = Duration::from_secs(10);

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test(flavor = "multi_thread")]
async fn command_bridge_hello_pointing_at_daemon_ingest_port_is_refused() {
    let mut h = Harness::start(Options::default()).await;
    let port = h.daemon().local_addr().port();

    // Create a minimal executable that writes its ARMAGEDDON_TOKEN to a file and stays alive.
    let tok_file = h.root.path().join("cmd1.tok");
    let prog = h.bin.join("sleep-bridge");
    std::fs::write(
        &prog,
        format!(
            "#!/bin/sh\nprintf '%s' \"$ARMAGEDDON_TOKEN\" > '{}'\nexec sleep 60\n",
            tok_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = h.app().await;
    app.ok(
        "bridges.register",
        json!({
            "id": "cmd1",
            "name": "Command One",
            "mode": {
                "mode": "command",
                "program": prog.to_str().unwrap(),
                "args": [],
                "env": []
            }
        }),
    )
    .await;
    drop(app);
    let token = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(t) = std::fs::read_to_string(&tok_file)
                && !t.is_empty()
            {
                break t;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("command bridge never wrote its token");

    let post_hello = |base_url: String| {
        let http = h.http.clone();
        let url = format!("{}/v1/hello", h.base);
        let token = token.clone();
        async move {
            let body = json!({
                "protocol": "1.0",
                "bridge": {"name": "Cmd", "version": "0.1.0"},
                "base_url": base_url,
                "system": "slack",
                "state": "ok",
                "scopes": [],
                "event_kinds": [],
                "action_kinds": [{"kind": "test.echo", "label": "Test"}],
                "request_kinds": [{"kind": "test.ping"}]
            });
            let resp = http
                .post(&url)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&body).unwrap())
                .send()
                .await
                .unwrap();
            let status = resp.status().as_u16();
            let bytes = resp.bytes().await.unwrap();
            let json: Value = serde_json::from_slice(&bytes).unwrap();
            (status, json)
        }
    };

    for self_url in [
        format!("http://127.0.0.1:{port}"),
        format!("http://[::1]:{port}"),
        format!("http://localhost:{port}/bridge"),
    ] {
        let (status, body) = post_hello(self_url.clone()).await;
        assert_eq!(status, 422, "{self_url}: {body}");
        assert_eq!(body["error"]["code"], "invalid_hello", "{self_url}: {body}");
        assert_eq!(
            body["error"]["problems"][0]["path"], "base_url",
            "{self_url}: {body}"
        );
    }

    // A different port is accepted.
    let other_port = if port == 65535 { port - 1 } else { port + 1 };
    let (status, body) = post_hello(format!("http://127.0.0.1:{other_port}")).await;
    assert_eq!(status, 200, "{body}");

    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unauthenticated_401_sends_connection_close_and_closes_tcp() {
    let mut h = Harness::start(Options::default()).await;
    let addr = h.daemon().local_addr();

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"GET /v1/coverage HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\nAuthorization: Bearer armb_invalidinvalidinvalidinvalidinvalidinvali\r\n\r\n",
        )
        .await
        .unwrap();

    // Server must close the connection after writing the 401 response, so read_to_end terminates.
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut raw))
        .await
        .expect("server kept TCP connection open after 401")
        .unwrap();
    let text = String::from_utf8_lossy(&raw);
    let head = text.split("\r\n\r\n").next().unwrap_or("");
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert!(
        head.to_ascii_lowercase().contains("connection: close"),
        "missing Connection: close header:\n{head}"
    );

    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn api_connection_limit_bounds_concurrent_clients() {
    let h = Harness::prepare(Options::default());
    let mut cfg = h.config();
    cfg.tuning.limits.max_connections = 2;
    let running = Daemon::start(cfg).await.unwrap();

    let mut c1 = Client::connect(&h.socket).await;
    c1.hello("armctl").await;
    let mut c2 = Client::connect(&h.socket).await;
    c2.hello("armctl").await;

    // Third connection waits for a slot and cannot get a hello reply while c1 & c2 stay open.
    let mut c3 = Client::connect(&h.socket).await;
    c3.write(
        b"{\"id\":1,\"method\":\"hello\",\"params\":{\"client\":\"armctl\",\"client_version\":\"t\",\"api_version\":1}}\n",
    )
    .await
    .unwrap();
    let blocked = tokio::time::timeout(Duration::from_millis(250), c3.line()).await;
    assert!(
        blocked.is_err(),
        "3rd connection was served while max_connections=2 were open"
    );

    // Dropping c1 frees a slot so the waiting c3 immediately gets accepted and answered.
    drop(c1);
    let reply = tokio::time::timeout(Duration::from_secs(3), c3.line())
        .await
        .expect("waiting connection should succeed once a permit is released")
        .expect("waiting connection closed unexpectedly");
    assert!(reply.get("result").is_some(), "{reply}");

    drop((c2, c3));
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn non_app_half_closed_connection_exits_after_drain_timeout() {
    let h = Harness::prepare(Options {
        // Ensure clients are non-app (`app.is_none()` on connection).
        app: Some("/nowhere/armageddon".into()),
        ..Options::default()
    });
    let mut cfg = h.config();
    cfg.tuning.limits.max_connections = 1;
    cfg.tuning.limits.drain_timeout = Duration::from_millis(200);
    let running = Daemon::start(cfg).await.unwrap();

    // Seed several ~60 KiB events via ingest so each `events.search` response is large enough
    // that 16 in-flight replies overflow the kernel Unix socket buffer and block `write_lines`
    // when the peer stops reading.
    let reg = running
        .registry()
        .register(NewBridge {
            id: Some("b1".into()),
            name: "B1".into(),
            enabled: true,
            mode: NewMode::Url {
                url: "http://127.0.0.1:1".into(),
            },
        })
        .await
        .unwrap();
    let token = running
        .registry()
        .token(&reg.registration.id)
        .await
        .unwrap();
    let hello_resp = h
        .http
        .post(format!("http://{}/v1/hello", running.local_addr()))
        .header("authorization", format!("Bearer {}", token.expose()))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&common::hello("http://127.0.0.1:1")).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(hello_resp.status().as_u16(), 200);
    let big_text = "x".repeat(60_000);
    let mut batch = Vec::new();
    for i in 0..8 {
        let mut ev = common::event(i);
        ev["text"] = json!(format!("findme {i} {big_text}"));
        batch.push(ev);
    }
    let ingest_resp = h
        .http
        .post(format!("http://{}/v1/events", running.local_addr()))
        .header("authorization", format!("Bearer {}", token.expose()))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({"events": batch})).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(ingest_resp.status().as_u16(), 200);

    // Open the sole connection slot as a non-app client, say hello, queue 16 large searches
    // without reading replies, and half-close the write side.
    let stream = UnixStream::connect(&h.socket).await.unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    write_half
        .write_all(
            b"{\"id\":1,\"method\":\"hello\",\"params\":{\"client\":\"armctl\",\"client_version\":\"t\",\"api_version\":1}}\n",
        )
        .await
        .unwrap();
    let mut hello_line = String::new();
    reader.read_line(&mut hello_line).await.unwrap();
    assert!(hello_line.contains("\"result\""), "{hello_line}");

    for id in 2..=17 {
        let req = format!(
            "{{\"id\":{id},\"method\":\"events.search\",\"params\":{{\"text\":\"findme\",\"limit\":8}}}}\n"
        );
        write_half.write_all(req.as_bytes()).await.unwrap();
    }
    write_half.shutdown().await.unwrap();

    // Hold `reader` alive without reading so the server's writer blocks on the full socket buffer.
    // After `drain_timeout` (200 ms), the daemon must close the stalled connection and release
    // the single permit so a second client succeeds promptly.
    let mut c2 = Client::connect(&h.socket).await;
    let reply = tokio::time::timeout(Duration::from_secs(3), c2.hello("armctl"))
        .await
        .expect("half-closed non-app connection held its slot past drain_timeout");
    assert!(reply.get("result").is_some(), "{reply}");

    drop((reader, write_half, c2));
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn credential_methods_scrub_serde_diagnostics_on_envelope_and_params_errors() {
    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let canary = "SUPER-SECRET-CANARY-98765";

    let methods = [
        "bridges.register",
        "bridges.update",
        "bridges.edit_connection",
        "bridges.settings_put",
        "agents.settings_put",
    ];

    // 1. Envelope parse failures (bad `id` carrying the canary string).
    for method in methods {
        let raw = format!("{{\"id\":\"{canary}\",\"method\":\"{method}\",\"params\":{{}}}}\n");
        app.write(raw.as_bytes()).await.unwrap();
        let reply = app.line().await.unwrap();
        let text = reply.to_string();
        assert_eq!(reply["error"]["code"], "invalid_params", "{method}: {text}");
        assert!(
            !text.contains(canary),
            "envelope error leaked canary for {method}: {text}"
        );
    }

    // 2. Params::parse deserialization failures carrying the canary string.
    let bad_params: [(&str, Value); 5] = [
        (
            "bridges.register",
            json!({"id": "b1", "name": "B1", "mode": {"mode": canary}}),
        ),
        (
            "bridges.update",
            json!({"id": "b1", "mode": {"mode": canary}}),
        ),
        (
            "bridges.edit_connection",
            json!({"id": "b1", "mode": {"mode": canary}}),
        ),
        (
            "bridges.settings_put",
            json!({"id": "b1", "values": canary}),
        ),
        ("agents.settings_put", json!({"settings": canary})),
    ];

    for (method, params) in bad_params {
        let reply = app.call(method, params).await;
        let text = reply.to_string();
        assert_eq!(reply["error"]["code"], "invalid_params", "{method}: {text}");
        assert!(
            !text.contains(canary),
            "params error leaked canary for {method}: {text}"
        );
    }

    drop(app);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn supervisor_holder_refuses_fifo_and_symlink_without_blocking() {
    let root = tempfile::tempdir().unwrap();
    let sup = Supervisor::new(SupervisorConfig {
        daemon_url: "http://127.0.0.1:1".into(),
        state_root: root.path().join("bridges"),
        records: root.path().join("run/groups"),
        inherited_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        timing: Timing {
            grace: Duration::from_millis(500),
            backoff: Backoff::new(
                Duration::from_secs(60),
                Duration::from_secs(60),
                Duration::from_secs(60),
            ),
        },
        clock: Arc::new(SystemClock),
        changes: Arc::new(Changes::new()),
    });

    let id: BridgeId = "slack".parse().unwrap();
    let folder = root.path().join("bridges/slack");
    std::fs::create_dir_all(&folder).unwrap();

    // Plant a FIFO (named pipe) at `<state_dir>/lock` with no writer.
    let lock = folder.join("lock");
    let status = std::process::Command::new("mkfifo")
        .arg(&lock)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo failed");

    let launch = || Launch {
        id: id.clone(),
        command: BridgeCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exit 75".into()],
            env: Vec::new(),
            cwd: None,
        },
        token: Token::generate().unwrap(),
        secrets: Vec::new(),
    };

    let daemon_events = |sup: &Supervisor| -> Vec<DaemonEvent> {
        sup.tail(&id, 50)
            .into_iter()
            .filter_map(|line| match line {
                LogLine::Daemon(d) => match d.event {
                    BridgeEvent::Known(e) => Some(e),
                    BridgeEvent::Other(_) => None,
                },
                _ => None,
            })
            .collect()
    };

    let mut rx = sup.start(launch()).unwrap();
    tokio::time::timeout(
        Duration::from_secs(3),
        rx.wait_for(|s| {
            matches!(
                s,
                RunState::Exited {
                    exit: Exit::Code { code: 75 },
                    ..
                }
            )
        }),
    )
    .await
    .expect("supervisor hung on bridge-planted FIFO lock")
    .unwrap();
    let events = daemon_events(&sup);
    assert!(
        events.contains(&DaemonEvent::StateDirHeld { holder: None }),
        "{events:?}"
    );
    sup.stop(&id, StopReason::Shutdown).await.unwrap();

    // Now replace lock with a symlink pointing at a real file containing "4242\n".
    std::fs::remove_file(&lock).unwrap();
    let target = root.path().join("real-pid");
    std::fs::write(&target, "4242\n").unwrap();
    symlink(&target, &lock).unwrap();

    let mut rx = sup.start(launch()).unwrap();
    tokio::time::timeout(
        Duration::from_secs(3),
        rx.wait_for(|s| {
            matches!(
                s,
                RunState::Exited {
                    exit: Exit::Code { code: 75 },
                    ..
                }
            )
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let events = daemon_events(&sup);
    assert!(
        !events.contains(&DaemonEvent::StateDirHeld { holder: Some(4242) }),
        "holder followed symlink: {events:?}"
    );
    sup.stop(&id, StopReason::Shutdown).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_and_supervisor_refuse_symlinks_without_modifying_targets() {
    // 1. Symlink at `data_dir` is refused by `Daemon::start` and target mode stays 0755.
    {
        let h = Harness::prepare(Options::default());
        let target = h.root.path().join("real-data");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&target, &h.data).unwrap();

        let err = tokio::time::timeout(WITHIN, Daemon::start(h.config()))
            .await
            .unwrap()
            .err()
            .expect("daemon started with symlinked data_dir");
        assert!(matches!(err, StartError::Config(_)), "{err:?}");
        assert_eq!(mode(&target), 0o755, "chmod followed data_dir symlink");
    }

    // 2. Symlink at `armageddon.db` is refused and target mode stays 0644.
    {
        let h = Harness::prepare(Options::default());
        std::fs::create_dir(&h.data).unwrap();
        std::fs::set_permissions(&h.data, std::fs::Permissions::from_mode(0o700)).unwrap();
        let target = h.root.path().join("real-db");
        std::fs::write(&target, b"").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, h.data.join("armageddon.db")).unwrap();

        let err = tokio::time::timeout(WITHIN, Daemon::start(h.config()))
            .await
            .unwrap()
            .err()
            .expect("daemon started with symlinked armageddon.db");
        assert!(
            matches!(err, StartError::Other(ref m) if m.contains("the database")),
            "{err:?}"
        );
        assert_eq!(mode(&target), 0o644, "chmod followed db symlink");
    }

    // 3. Symlink at `armageddon.db-wal` is refused and target mode stays 0644.
    {
        let h = Harness::prepare(Options::default());
        std::fs::create_dir(&h.data).unwrap();
        std::fs::set_permissions(&h.data, std::fs::Permissions::from_mode(0o700)).unwrap();
        let target = h.root.path().join("real-wal");
        std::fs::write(&target, b"").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, h.data.join("armageddon.db-wal")).unwrap();

        let err = tokio::time::timeout(WITHIN, Daemon::start(h.config()))
            .await
            .unwrap()
            .err()
            .expect("daemon started with symlinked armageddon.db-wal");
        assert!(
            matches!(err, StartError::Other(ref m) if m.contains("the database")),
            "{err:?}"
        );
        assert_eq!(mode(&target), 0o644, "chmod followed -wal symlink");
    }

    // 4. Symlink at supervisor `state_root` AND at `<state_root>/<bridge_id>` are both refused.
    {
        let root = tempfile::tempdir().unwrap();
        let target_root = root.path().join("real-state-root");
        std::fs::create_dir(&target_root).unwrap();
        std::fs::set_permissions(&target_root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state_root = root.path().join("bridges");
        symlink(&target_root, &state_root).unwrap();

        let sup = Supervisor::new(SupervisorConfig {
            daemon_url: "http://127.0.0.1:1".into(),
            state_root: state_root.clone(),
            records: root.path().join("run/groups"),
            inherited_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            timing: Timing::default(),
            clock: Arc::new(SystemClock),
            changes: Arc::new(Changes::new()),
        });
        let launch = || Launch {
            id: "slack".parse().unwrap(),
            command: BridgeCommand {
                program: "/bin/true".into(),
                args: Vec::new(),
                env: Vec::new(),
                cwd: None,
            },
            token: Token::generate().unwrap(),
            secrets: Vec::new(),
        };
        let err = sup.start(launch()).unwrap_err();
        assert!(matches!(err, SupervisorError::StateDir(_)), "{err:?}");
        assert_eq!(
            mode(&target_root),
            0o755,
            "chmod followed state_root symlink"
        );

        // Replace state_root with a real dir, symlink only the child `<state_root>/slack`.
        std::fs::remove_file(&state_root).unwrap();
        std::fs::create_dir(&state_root).unwrap();
        let target_child = root.path().join("real-child");
        std::fs::create_dir(&target_child).unwrap();
        std::fs::set_permissions(&target_child, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&target_child, state_root.join("slack")).unwrap();

        let err = sup.start(launch()).unwrap_err();
        assert!(matches!(err, SupervisorError::StateDir(_)), "{err:?}");
        assert_eq!(
            mode(&target_child),
            0o755,
            "chmod followed state_dir symlink"
        );
    }
}
