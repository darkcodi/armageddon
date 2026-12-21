//! The local API's connection rules (plan §3.3): hello first, the line limit, the capabilities
//! the peer check grants, and the socket: its modes, one daemon at a time, a stale file
//! replaced.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use armageddon_proto::local_api::{MAX_LINE, Method};
use armageddond::daemon::{Daemon, StartError};
use common::api::{Client, Harness, Options, SECOND};
use serde_json::{Value, json};

fn mode(path: &std::path::Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test(flavor = "multi_thread")]
async fn hello_comes_first_and_only_in_this_version() {
    let h = Harness::start(Options::default()).await;
    let mut c = Client::connect(&h.socket).await;
    let early = c.err("status", json!({})).await;
    assert_eq!(early["code"], "hello_required");
    let other = c
        .call(
            "hello",
            json!({"client": "armctl", "client_version": "9", "api_version": 2}),
        )
        .await;
    assert_eq!(other["error"]["code"], "unsupported_version", "{other}");
    assert_eq!(other["error"]["api_version"], 1);
    assert_eq!(c.err("status", json!({})).await["code"], "hello_required");

    let first = c.hello("armctl").await;
    let second = c.hello("armctl").await;
    assert_eq!(first["result"], second["result"]);
    c.ok("status", json!({})).await;
    assert_eq!(c.err("no.such", json!({})).await["code"], "unknown_method");
    let bad = c.err("bridges.get", json!({"id": "Not An Id"})).await;
    assert_eq!(
        (bad["code"].as_str(), bad["path"].as_str()),
        (Some("invalid_params"), Some("id"))
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_of_16_mib_is_read_and_one_byte_more_closes_the_connection() {
    let h = Harness::start(Options::default()).await;
    // Exactly MAX_LINE bytes, then its newline: answered.
    let mut c = h.client("armctl").await;
    let head = br#"{"id":7,"method":"status","params":{},"pad":""#;
    let tail = br#""}"#;
    let mut line = head.to_vec();
    line.resize(MAX_LINE - tail.len(), b'x');
    line.extend_from_slice(tail);
    assert_eq!(line.len(), MAX_LINE);
    line.push(b'\n');
    c.write(&line).await.unwrap();
    let answer = c.reply(7).await;
    assert!(answer.get("result").is_some(), "{answer}");

    // One byte more, with no newline yet: the connection closes.
    let mut c = h.client("armctl").await;
    let over = vec![b' '; MAX_LINE + 1];
    // The daemon may close before it has read it all.
    let _ = c.write(&over).await;
    assert_eq!(c.line().await, None);
    // Others are untouched.
    h.client("armctl").await.ok("status", json!({})).await;
    h.stop_now().await;
}

/// A method of each capability, and params it accepts.

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_client_reads_and_operates_and_each_decide_method_is_forbidden() {
    // Every decide method this daemon serves, M4's too, with its golden's params. One not
    // served is `unknown_method` for anyone (api_order.rs).
    let decide: Vec<(&str, Value)> = Method::ALL
        .iter()
        .filter(|m| {
            m.capability() == armageddon_proto::local_api::Capability::Decide
                && armageddond::api::methods::serves(**m, false)
        })
        .map(|m| {
            let golden = common::golden::load(&format!("methods/{}.json", m.as_str()));
            (m.as_str(), golden["request"]["params"].clone())
        })
        .collect();
    assert!(decide.len() >= 13, "{decide:?}");

    let h = Harness::start(Options {
        app: Some("/nowhere/armageddon".into()),
        ..Options::default()
    })
    .await;
    for client in ["armctl", "app"] {
        let mut c = Client::connect(&h.socket).await;
        let hello = c.hello(client).await["result"].clone();
        assert_eq!(hello["capabilities"], json!(["read", "operate"]));
        // Only a client that says it is the app is told why.
        let refused = (client == "app").then_some("not_the_app");
        assert_eq!(hello["decide_refused"].as_str(), refused, "{hello}");
        for (method, params) in &decide {
            let e = c.err(method, params.clone()).await;
            assert_eq!(e["code"], "forbidden", "{method}: {e}");
            assert_eq!(e["capability"], "decide", "{method}: {e}");
        }
        // Operate is granted: an unknown bridge is not_found, not forbidden.
        assert_eq!(
            c.err("bridges.restart", json!({"id": "x"})).await["code"],
            "not_found"
        );
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_beside_the_daemon_decides() {
    // The app path is this test binary: the test is the app.
    let h = Harness::start(Options::default()).await;
    let mut c = Client::connect(&h.socket).await;
    let hello = c.hello("app").await["result"].clone();
    assert_eq!(hello["capabilities"], json!(["read", "operate", "decide"]));
    assert!(hello.get("decide_refused").is_none(), "{hello}");
    let e = c.err("bridges.remove", json!({"id": "x"})).await;
    assert_eq!(e["code"], "not_found");
    h.stop_now().await;
}

/// Where the child client of the binary-changed test is told the socket, and its go file.
const CHILD_SOCKET: &str = "ARMAGEDDON_TEST_CHILD_SOCKET";
const CHILD_GO: &str = "ARMAGEDDON_TEST_CHILD_GO";

/// Not a test of its own: the client the binary-changed test runs as a copy of this binary. It
/// says hello as the app, waits for the go file, and says hello again on a new connection.
#[test]
fn child_client_says_hello_twice() {
    use std::io::{BufRead, BufReader, Write};
    let (Some(socket), Some(go)) = (std::env::var_os(CHILD_SOCKET), std::env::var_os(CHILD_GO))
    else {
        return;
    };
    let hello = || {
        let mut s = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        s.write_all(
            b"{\"id\":1,\"method\":\"hello\",\"params\":{\"client\":\"app\",\"client_version\":\"t\",\"api_version\":1}}\n",
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        line
    };
    println!("first: {}", hello().trim());
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !std::path::Path::new(&go).exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("second: {}", hello().trim());
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn an_app_whose_binary_was_replaced_is_told_binary_changed() {
    let bin = tempfile::tempdir().unwrap();
    let app = bin.path().join("armageddon");
    std::fs::copy(std::env::current_exe().unwrap(), &app).unwrap();
    let h = Harness::start(Options {
        app: Some(app.clone()),
        ..Options::default()
    })
    .await;
    let go = bin.path().join("go");
    let child = tokio::process::Command::new(&app)
        .args([
            "--exact",
            "child_client_says_hello_twice",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_SOCKET, &h.socket)
        .env(CHILD_GO, &go)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = tokio::io::BufReader::new(child.stdout.unwrap());
    let mut first = String::new();
    loop {
        first.clear();
        use tokio::io::AsyncBufReadExt;
        assert!(
            out.read_line(&mut first).await.unwrap() > 0,
            "the child ended"
        );
        // libtest's "test … " has no newline before it.
        if let Some((_, json)) = first.split_once("first: ") {
            first = json.to_owned();
            break;
        }
    }
    let first: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(
        first["result"]["capabilities"],
        json!(["read", "operate", "decide"])
    );

    // A reinstall: a new file renamed over the running one.
    let new = bin.path().join("armageddon.new");
    std::fs::copy(&app, &new).unwrap();
    std::fs::rename(&new, &app).unwrap();
    std::fs::write(&go, b"").unwrap();
    let mut second = String::new();
    loop {
        second.clear();
        use tokio::io::AsyncBufReadExt;
        assert!(
            out.read_line(&mut second).await.unwrap() > 0,
            "the child ended"
        );
        // libtest's "test … " has no newline before it.
        if let Some((_, json)) = second.split_once("second: ") {
            second = json.to_owned();
            break;
        }
    }
    let second: Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["result"]["capabilities"], json!(["read", "operate"]));
    assert_eq!(second["result"]["decide_refused"], "binary_changed");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_socket_is_0600_in_a_0700_folder_and_goes_at_stop() {
    let mut h = Harness::start(Options::default()).await;
    assert_eq!(mode(&h.socket), 0o600);
    assert_eq!(mode(h.socket.parent().unwrap()), 0o700);
    assert_eq!(mode(&h.data), 0o700);
    h.stop().await;
    assert!(!h.socket.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_socket_folder_open_to_others_is_refused() {
    let h = Harness::prepare(Options::default());
    std::fs::set_permissions(
        h.socket.parent().unwrap(),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let e = Daemon::start(h.config()).await.err().unwrap();
    assert!(matches!(e, StartError::Config(_)), "{e:?}");
    assert_eq!(e.exit_code(), 78);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_socket_is_replaced() {
    let h = Harness::prepare(Options::default());
    // Bound, then left with nobody listening: what a daemon that was killed leaves.
    drop(std::os::unix::net::UnixListener::bind(&h.socket).unwrap());
    assert!(h.socket.exists());
    let mut h = h;
    h.running = Some(Daemon::start(h.config()).await.unwrap());
    h.client("armctl").await.ok("status", json!({})).await;
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_daemon_on_the_folder_or_the_socket_refuses_and_the_first_still_answers() {
    let h = Harness::start(Options::default()).await;
    let e = Daemon::start(h.config()).await.err().unwrap();
    assert!(matches!(e, StartError::AlreadyRunning(_)), "{e:?}");
    assert_eq!(e.exit_code(), 69);
    // Its data folder alone, or its socket alone, is enough.
    let other = Harness::prepare(Options::default());
    let mut same_data = other.config();
    same_data.data_dir = h.data.clone();
    assert!(matches!(
        Daemon::start(same_data).await.err().unwrap(),
        StartError::AlreadyRunning(_)
    ));
    let mut same_socket = other.config();
    same_socket.socket = h.socket.clone();
    assert!(matches!(
        Daemon::start(same_socket).await.err().unwrap(),
        StartError::AlreadyRunning(_)
    ));
    h.client("armctl").await.ok("status", json!({})).await;
    h.stop_now().await;
}

/// What two racing daemons share.
#[derive(Clone, Copy, Debug)]
enum Shared {
    Both,
    DataFolder,
    Socket,
}

/// Two daemons start at once from two threads, 50 rounds: exactly one starts, the other is
/// `AlreadyRunning`, and the one started answers on its socket. Each lock alone is tested:
/// sharing only the data folder, only the socket.
fn race(shared: Shared) {
    for round in 0..50 {
        let h = Harness::prepare(Options::default());
        let other = Harness::prepare(Options::default());
        let mut second = other.config();
        match shared {
            Shared::Both => second = h.config(),
            Shared::DataFolder => second.data_dir = h.data.clone(),
            Shared::Socket => second.socket = h.socket.clone(),
        }
        let start = Arc::new(Barrier::new(2));
        let started = Arc::new(Barrier::new(2));
        let racers: Vec<_> = [h.config(), second]
            .into_iter()
            .map(|config| {
                let socket = config.socket.clone();
                let (start, started) = (start.clone(), started.clone());
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                        .unwrap();
                    rt.block_on(async move {
                        start.wait();
                        let result = Daemon::start(config).await;
                        // Both have their answer before the winner stops.
                        started.wait();
                        match result {
                            Ok(running) => {
                                let mut c = Client::connect(&socket).await;
                                let hello = c.hello("armctl").await;
                                running.stop().await;
                                assert!(hello.get("result").is_some(), "{hello}");
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    })
                })
            })
            .collect();
        let results: Vec<Result<(), StartError>> =
            racers.into_iter().map(|r| r.join().unwrap()).collect();
        let won = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(won, 1, "{shared:?}, round {round}: {results:?}");
        assert!(
            results
                .iter()
                .any(|r| matches!(r, Err(StartError::AlreadyRunning(_)))),
            "{shared:?}, round {round}: {results:?}"
        );
    }
}

#[test]
fn two_daemons_racing_on_one_folder_and_socket_start_exactly_one() {
    race(Shared::Both);
}

#[test]
fn two_daemons_racing_on_one_data_folder_start_exactly_one() {
    race(Shared::DataFolder);
}

#[test]
fn two_daemons_racing_on_one_socket_start_exactly_one() {
    race(Shared::Socket);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_gives_calls_in_flight_their_grace_then_ends_them() {
    let h = Harness::start(Options {
        call_grace: SECOND,
        ..Options::default()
    })
    .await;
    let mut c = h.client("armctl").await;
    c.ok("status", json!({})).await;
    let started = std::time::Instant::now();
    h.stop_now().await;
    assert!(started.elapsed() < 10 * SECOND, "{:?}", started.elapsed());
    assert_eq!(c.line().await, None);
}

/// A client that says hello, then sends `lines` and never reads an answer. A line `pause`
/// waits a second instead.
fn unread_client(socket: std::path::PathBuf, lines: Vec<String>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let mut s = tokio::net::UnixStream::connect(&socket).await.unwrap();
        s.write_all(b"{\"id\":1,\"method\":\"hello\",\"params\":{\"client\":\"armctl\",\"client_version\":\"t\",\"api_version\":1}}\n").await.unwrap();
        for line in lines {
            if line == "pause" {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            if s.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
        // Held open, unread.
        tokio::time::sleep(Duration::from_secs(600)).await;
        drop(s);
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_ends_within_its_graces_with_a_client_that_sends_and_never_reads() {
    let mut h = Harness::start(Options {
        call_grace: SECOND,
        ..Options::default()
    })
    .await;
    let lines = (2..3002u64)
        .map(|id| format!("{{\"id\":{id},\"method\":\"status\",\"params\":{{}}}}\n"))
        .collect();
    let client = unread_client(h.socket.clone(), lines);
    tokio::time::sleep(3 * SECOND).await;
    let started = std::time::Instant::now();
    let stopped = tokio::time::timeout(40 * SECOND, h.stop()).await;
    client.abort();
    assert!(stopped.is_ok(), "the daemon's stop didn't end within 40 s");
    // The calls' grace, the connections' flush, and a margin.
    let bound = SECOND + armageddond::api::FLUSH + 3 * SECOND;
    assert!(started.elapsed() < bound, "{:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_ends_within_its_graces_with_a_subscriber_to_a_busy_log_that_never_reads() {
    let mut h = Harness::start(Options {
        call_grace: SECOND,
        ..Options::default()
    })
    .await;
    let mut app = h.app().await;
    // Long lines: the socket's buffer holds few, so the queue fills before the topic lags.
    h.script(
        "chatty",
        "yes \"INFO $(head -c 4000 /dev/zero | tr '\\0' x)\"",
    );
    app.ok(
        "bridges.register",
        common::api::command("chatty", "Chatty", "chatty", &[], json!([])),
    )
    .await;
    let lines = vec![
        "{\"id\":2,\"method\":\"subscribe\",\"params\":{\"topic\":\"bridge_log:chatty\"}}\n"
            .to_owned(),
        // By now its queue is full of log lines: this answer waits behind them.
        "pause".to_owned(),
        "{\"id\":3,\"method\":\"subscribe\",\"params\":{\"topic\":\"bridges\"}}\n".to_owned(),
    ];
    let client = unread_client(h.socket.clone(), lines);
    tokio::time::sleep(3 * SECOND).await;
    let started = std::time::Instant::now();
    let stopped = tokio::time::timeout(40 * SECOND, h.stop()).await;
    client.abort();
    assert!(stopped.is_ok(), "the daemon's stop didn't end within 40 s");
    // The calls' grace, the flush, the bridge's own grace (0.5 s here), and a margin.
    let bound = SECOND + armageddond::api::FLUSH + 4 * SECOND;
    assert!(started.elapsed() < bound, "{:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn recheck_needs_a_host_and_an_unknown_session_is_not_found() {
    let h = Harness::start(Options::default()).await;
    let mut c = Client::connect(&h.socket).await;
    c.hello("armctl").await;
    let e = c
        .err(
            "proposals.recheck",
            json!({"id": "prop_01JFZ00000000000000000000"}),
        )
        .await;
    assert_eq!(e["code"], "unknown_method", "{e}");
    for topic in [
        "bridges",
        "coverage",
        "inbox",
        "workstreams",
        "notifications",
        "home",
        "activity",
        "agents",
    ] {
        let subscribed = c.ok("subscribe", json!({"topic": topic})).await;
        assert!(
            subscribed.get("snapshot").is_some(),
            "{topic}: {subscribed}"
        );
    }
    let e = c
        .err(
            "subscribe",
            json!({"topic":"agent:ses_01JFN0000000000INVESTIGAT1"}),
        )
        .await;
    assert_eq!(e["code"], "not_found");
    // The connection still serves what it has.
    c.ok("status", json!({})).await;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn first_run_done_persists_across_restart_and_attention_methods_are_unknown() {
    use armageddon_core::clock::Clock;
    use armageddond::timer::ManualTimer;

    let clock = Arc::new(ManualTimer::new("2026-12-15T12:00:00Z".parse().unwrap()));
    let mut h = Harness::start(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut app = h.app().await;
    for method in [
        "attention.get",
        "attention.set",
        "focus.start",
        "focus.stop",
    ] {
        assert_eq!(
            app.err(method, json!({})).await["code"],
            "unknown_method",
            "{method}"
        );
    }
    assert!(
        app.ok("status", json!({}))
            .await
            .get("first_run_done_at")
            .is_none()
    );
    app.ok("first_run.done", json!({})).await;
    let at = clock.now().to_string();
    drop(app);
    h.restart().await;
    let mut app = h.app().await;
    clock.advance(Duration::from_secs(60));
    app.ok("first_run.done", json!({})).await;
    assert_eq!(app.ok("status", json!({})).await["first_run_done_at"], at);
    h.stop_now().await;
}
