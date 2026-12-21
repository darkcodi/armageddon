//! Terminal ownership over private Unix sockets. The injected launcher
//! exposes independent MCP gates. The only child is a pipe reader we own.

use super::*;
use armageddon_agents::mcp::endpoint::End;
use armageddon_proto::local_api::agents::live::LiveHandover;
use common::api::Client;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

const OPEN: &str = "agents.open_live";
const STARTED: &str = "agents.live_started";
const BACK: &str = "agents.hand_back";

fn child() -> Child {
    Command::new("/bin/cat")
        .env_clear()
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn reap(mut child: Child) {
    drop(child.stdin.take());
    assert!(
        timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

async fn seeded(limit: usize) -> (Harness, Arc<FakeLauncher>, Record, HostSessionId) {
    let mut h = Harness::start(Options {
        call_grace: Duration::from_millis(500),
        ..Options::default()
    })
    .await;
    queue(&h, AgentKind::Lead).await;
    let (launcher, record) =
        start_with_limit(&mut h, vec![working(), working(), working()], limit).await;
    until("initial driver", async || !turns(&record).is_empty()).await;
    let id = launcher.launched()[0].0.session.clone();
    (h, launcher, record, id)
}

async fn running() -> (Harness, Arc<FakeLauncher>, Record, HostSessionId) {
    seeded(armageddon_proto::local_api::MAX_LINE).await
}

async fn offer(app: &mut Client, id: &HostSessionId) -> LiveHandover {
    let value = app.ok(OPEN, json!({"session":id})).await;
    let offer: LiveHandover = serde_json::from_value(value).unwrap();
    offer.check().unwrap();
    offer
}

fn key(id: &HostSessionId, offer: &LiveHandover) -> Value {
    json!({"session":id,"live":offer.live})
}

fn started(key: &Value, pid: u32) -> Value {
    let mut p = key.clone();
    p["pid"] = json!(pid);
    p
}

async fn saved_pid(h: &Harness, id: &HostSessionId) -> Option<u32> {
    let id = id.clone();
    h.daemon()
        .store()
        .call(move |s| Ok(s.agent_session_record(&id)?.unwrap().live_pid))
        .await
        .unwrap()
}

async fn resumed(h: &Harness, id: &HostSessionId, record: &Record) {
    until("returned to idle", async || {
        matches!(stored(h, id).await.state, SessionState::Idle)
    })
    .await;
    assert_eq!(turns(record).len(), 1);
}

#[tokio::test]
async fn live_only_the_owning_socket_can_register_its_child_and_return_after_both_ends() {
    let (mut h, launcher, record, id) = running().await;
    let (connect, end) = launcher.terminal_next();
    let mut app = h.app().await;
    let hand = offer(&mut app, &id).await;
    assert_eq!(hand.program, "/fake/claude");
    assert!(
        !serde_json::to_string(&hand)
            .unwrap()
            .contains(launcher.secret())
    );
    assert!(hand.env.iter().all(|(name, _)| name != "PRIVATE_TOKEN"));
    assert!(record.actions().contains(&HostAction::Stopped));
    let p = key(&id, &hand);
    let mut other = h.app().await;
    let process = child();
    let pid = process.id().unwrap();
    for method in [OPEN, STARTED, BACK] {
        assert_eq!(
            other.err(method, started(&p, pid)).await["code"],
            "conflict"
        );
    }
    let stale = json!({"session":id,"live":"live_01JFZ000000000000000000ABC"});
    assert_eq!(app.err(BACK, stale.clone()).await["code"], "conflict");
    assert_eq!(
        app.err(STARTED, started(&stale, pid)).await["code"],
        "conflict"
    );
    for bad in [0, 1, u32::MAX] {
        assert_eq!(
            app.err(STARTED, started(&p, bad)).await["code"],
            "invalid_params"
        );
    }
    let gone = child();
    let stale_pid = gone.id().unwrap();
    reap(gone).await;
    assert_eq!(
        app.err(STARTED, started(&p, stale_pid)).await["code"],
        "conflict"
    );
    let mut forged = started(&p, std::process::id());
    forged["app_pid"] = json!(armageddon_agents::mcp::endpoint::parent_of(
        std::process::id()
    ));
    assert_eq!(app.err(STARTED, forged).await["code"], "conflict");
    assert_eq!(saved_pid(&h, &id).await, None);
    let mut registration = started(&p, pid);
    registration["app_pid"] = json!(1);
    let start = app.send(STARTED, registration).await;
    let back = app.send(BACK, p.clone()).await;
    for _ in 0..2 {
        let reply = app.line().await.unwrap();
        if reply["id"] == start {
            assert_eq!(reply["result"], json!({}));
        } else {
            assert_eq!(reply["id"], back);
            assert_eq!(reply["error"]["code"], "conflict");
        }
    }
    assert_eq!(saved_pid(&h, &id).await, Some(pid));
    assert_eq!(app.err(STARTED, started(&p, pid)).await["code"], "conflict");
    connect.send(()).unwrap();
    assert_eq!(app.err(BACK, p.clone()).await["code"], "conflict");
    reap(process).await;
    // Two outstanding calls race on the same socket. Exactly one waits
    // for the endpoint, and the other must already have been refused.
    let a = app.send(BACK, p.clone()).await;
    let b = app.send(BACK, p.clone()).await;
    let refused = app.line().await.unwrap();
    assert_eq!(refused["error"]["code"], "conflict");
    assert_eq!(turns(&record).len(), 1);
    assert!(matches!(
        stored(&h, &id).await.state,
        SessionState::Live { .. }
    ));
    end.send(End::Closed).unwrap();
    let accepted = app.reply(if refused["id"] == a { b } else { a }).await;
    assert_eq!(accepted["result"]["id"], json!(id));
    resumed(&h, &id, &record).await;
    assert_eq!(saved_pid(&h, &id).await, None);
    assert_eq!(app.err(BACK, p).await["code"], "conflict");
    drop((app, other, launcher));
    h.stop().await;
}

#[tokio::test]
async fn live_disconnect_waits_for_a_child_even_when_saving_its_pid_failed() {
    let (mut h, launcher, record, id) = running().await;
    let (connect, end) = launcher.terminal_next();
    let mut app = h.app().await;
    let hand = offer(&mut app, &id).await;
    let p = key(&id, &hand);
    let process = child();
    let pid = process.id().unwrap();
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_pid BEFORE UPDATE OF live_pid ON agent_sessions
          WHEN NEW.live_pid IS NOT NULL BEGIN SELECT RAISE(ABORT,'test'); END;",
        )
        .unwrap();
    assert_eq!(app.err(STARTED, started(&p, pid)).await["code"], "internal");
    assert_eq!(saved_pid(&h, &id).await, None);
    connect.send(()).unwrap();
    end.send(End::Closed).unwrap();
    assert_eq!(app.err(BACK, p).await["code"], "conflict");
    drop(app);
    assert!(
        timeout(Duration::from_millis(150), async {
            until("premature return", async || {
                !matches!(stored(&h, &id).await.state, SessionState::Live { .. })
            })
            .await
        })
        .await
        .is_err()
    );
    reap(process).await;
    resumed(&h, &id, &record).await;
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn live_restart_first_app_adopts_the_terminal_and_must_wait_for_its_child() {
    let (mut h, launcher, record, id) = running().await;
    let (connect, _end) = launcher.terminal_next();
    let mut app = h.app().await;
    let hand = offer(&mut app, &id).await;
    let p = key(&id, &hand);
    let process = child();
    let pid = process.id().unwrap();
    app.ok(STARTED, started(&p, pid)).await;
    connect.send(()).unwrap();
    drop(launcher);
    timeout(Duration::from_secs(5), h.stop()).await.unwrap();
    assert_eq!(turns(&record).len(), 1);
    drop(app);
    let (launcher, record) = start_injected(&mut h, vec![working()]).await;
    let cli = h.client("armctl").await;
    let mut owner = h.app().await;
    let mut other = h.app().await;
    assert_eq!(saved_pid(&h, &id).await, Some(pid));
    assert_eq!(
        owner.err(STARTED, started(&p, pid)).await["code"],
        "conflict"
    );
    assert_eq!(owner.err(BACK, p.clone()).await["code"], "conflict");
    assert!(turns(&record).is_empty());
    reap(process).await;
    assert_eq!(other.err(BACK, p.clone()).await["code"], "conflict");
    assert_eq!(owner.ok(BACK, p).await["id"], json!(id));
    until("returned to idle after adoption", async || {
        matches!(stored(&h, &id).await.state, SessionState::Idle)
    })
    .await;
    assert!(turns(&record).is_empty());
    assert!(launcher.launched().is_empty());
    drop((owner, other, cli, launcher));
    h.stop().await;
}

async fn raw_app(h: &Harness) -> BufReader<tokio::net::UnixStream> {
    let stream = tokio::net::UnixStream::connect(&h.socket).await.unwrap();
    let mut socket = BufReader::new(stream);
    socket.get_mut().write_all(b"{\"id\":1,\"method\":\"hello\",\"params\":{\"client\":\"app\",\"client_version\":\"test\",\"api_version\":1}}\n").await.unwrap();
    assert!(read(&mut socket).await["result"].is_object());
    socket
}

async fn read(socket: &mut BufReader<tokio::net::UnixStream>) -> Value {
    let mut line = String::new();
    timeout(Duration::from_secs(10), socket.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

fn open_line(id: &HostSessionId) -> Vec<u8> {
    let request = json!({"method":OPEN,"params":{"session":id},"id":2});
    armageddon_proto::local_api::wire::encode_line(&request).unwrap()
}

#[tokio::test]
async fn live_half_close_drains_the_offer_then_returns_the_unstarted_session() {
    let (mut h, launcher, record, id) = running().await;
    let (_connect, end) = launcher.terminal_next();
    let mut app = raw_app(&h).await;
    app.get_mut().write_all(&open_line(&id)).await.unwrap();
    app.get_mut().shutdown().await.unwrap();
    let response = read(&mut app).await;
    assert_eq!(response["id"], 2);
    assert!(response["result"]["live"].is_string());
    assert_eq!(turns(&record).len(), 1);
    end.send(End::NeverConnected).unwrap();
    resumed(&h, &id, &record).await;
    drop((app, launcher));
    h.stop().await;
}

#[tokio::test]
async fn live_writer_failure_returns_the_session_even_when_the_reader_remains_open() {
    let (mut h, launcher, record, id) = running().await;
    let (_connect, end) = launcher.terminal_next();
    let app = raw_app(&h).await.into_inner().into_std().unwrap();
    app.shutdown(std::net::Shutdown::Read).unwrap();
    let mut writer = tokio::net::UnixStream::from_std(app).unwrap();
    writer.write_all(&open_line(&id)).await.unwrap();
    until("live despite the lost response", async || {
        matches!(stored(&h, &id).await.state, SessionState::Live { .. })
    })
    .await;
    // The host revokes an offer if the endpoint closes before acceptance.
    // Wait for the daemon to finish closing its writer after EPIPE.
    until("the reader closed too", async || {
        writer.write_all(b"\n").await.is_err()
    })
    .await;
    end.send(End::NeverConnected).unwrap();
    resumed(&h, &id, &record).await;
    drop((writer, launcher));
    h.stop().await;
}

#[tokio::test]
async fn live_over_limit_reply_is_reclaimed_without_a_disconnect() {
    let (mut h, launcher, record, id) = seeded(512).await;
    let (_connect, end) = launcher.terminal_next();
    let mut app = h.app().await;
    let answer = app.call(OPEN, json!({"session":id})).await;
    assert_eq!(answer["error"]["code"], "internal");
    end.send(End::NeverConnected).unwrap();
    resumed(&h, &id, &record).await;
    assert!(app.hello("app").await["result"].is_object());
    drop((app, launcher));
    h.stop().await;
}

#[tokio::test]
async fn live_shutdown_during_hand_back_is_bounded_and_the_next_app_disconnect_returns_it() {
    let (mut h, launcher, _, id) = running().await;
    let (_connect, _end) = launcher.terminal_next();
    let mut app = h.app().await;
    let p = key(&id, &offer(&mut app, &id).await);
    app.send(BACK, p.clone()).await;
    app.send(BACK, p).await;
    assert_eq!(app.line().await.unwrap()["error"]["code"], "conflict");
    drop(launcher);
    timeout(Duration::from_secs(5), h.stop()).await.unwrap();
    drop(app);
    let (launcher, record) = start_injected(&mut h, vec![working()]).await;
    assert!(matches!(
        stored(&h, &id).await.state,
        SessionState::Live { .. }
    ));
    let owner = h.app().await;
    drop(owner);
    until("abandoned restart", async || {
        matches!(stored(&h, &id).await.state, SessionState::Idle)
    })
    .await;
    assert!(turns(&record).is_empty());
    assert!(launcher.launched().is_empty());
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn live_failed_launch_returns_safe_words_and_armctl_never_gets_decide() {
    let (mut h, launcher, _, id) = running().await;
    let mut app = h.app().await;
    launcher.fail_next("private launch detail");
    let err = app.err(OPEN, json!({"session":id})).await;
    assert_eq!(err["code"], "unavailable");
    assert!(!err.to_string().contains("private launch detail"));
    assert!(!matches!(
        stored(&h, &id).await.state,
        SessionState::Live { .. }
    ));
    drop((app, launcher));
    h.set_app(Some("/nowhere/armageddon".into()));
    let (launcher, _) = start_injected(&mut h, vec![]).await;
    for name in ["armctl", "app"] {
        let mut cli = h.client(name).await;
        for method in [OPEN, STARTED, BACK] {
            let err = cli.err(method, json!({})).await;
            assert_eq!(err["code"], "forbidden");
            assert_eq!(err["capability"], "decide");
        }
    }
    assert!(launcher.launched().is_empty());
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn live_disconnect_while_parking_does_not_let_a_new_socket_claim_the_offer() {
    let mut h = Harness::start(Options::default()).await;
    queue(&h, AgentKind::Lead).await;
    let gate = Gate::new();
    let delayed = Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone()), Step::Hang]],
    };
    let (launcher, record) = resume(&mut h, vec![delayed, working()]).await;
    let id = launcher.launched()[0].0.session.clone();
    let (_connect, end) = launcher.terminal_next();
    let mut app = h.app().await;
    app.send(OPEN, json!({"session":id})).await;
    // Parse errors reply inline. The open is dispatched but the fake
    // driver cannot park until we let it take the interrupt.
    assert_eq!(app.err(OPEN, json!({})).await["code"], "invalid_params");
    drop(app);
    let mut other = h.app().await;
    gate.open();
    until("parked after disconnect", async || {
        matches!(stored(&h, &id).await.state, SessionState::Live { .. })
    })
    .await;
    let SessionState::Live { live, .. } = stored(&h, &id).await.state else {
        panic!("not live")
    };
    assert_eq!(
        other.err(BACK, json!({"session":id,"live":live})).await["code"],
        "conflict"
    );
    end.send(End::NeverConnected).unwrap();
    resumed(&h, &id, &record).await;
    drop((other, launcher));
    h.stop().await;
}
