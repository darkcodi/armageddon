//! Hold a push after successful authentication, or after parsing when it waits
//! for the bridge's schema-check turn. No test barrier in the daemon.
use super::*;
use armageddon_proto::local_api::BridgeStatus;
use armageddond::registry::{Changed, NewMode};
use armageddond::timer::ManualTimer;
use common::api::{Harness, Options, url};
use std::net::SocketAddr;

struct Held {
    socket: TcpStream,
    bytes: Vec<u8>,
}

impl Held {
    async fn open(addr: SocketAddr, token: &Token, path: &str, body: Value) -> Self {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        let bytes = serde_json::to_vec(&body).unwrap();
        let headers = format!(
            "Expect: 100-continue\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            bytes.len()
        );
        socket
            .write_all(request("POST", path, Some(token), &headers).as_bytes())
            .await
            .unwrap();
        // Hyper sends Continue only when the authenticated handler polls the body.
        assert_eq!(response(&mut socket, 5 * SECOND).await.unwrap().0, 100);
        Self { socket, bytes }
    }

    async fn finish(mut self) -> u16 {
        self.socket.write_all(&self.bytes).await.unwrap();
        response(&mut self.socket, 5 * SECOND).await.unwrap().0
    }
}

#[tokio::test]
async fn replacement_at_the_same_address_and_time_never_takes_old_pushes() {
    let time: jiff::Timestamp = "2026-12-15T12:00:00Z".parse().unwrap();
    let timer = Arc::new(ManualTimer::new(time));
    let h = Harness::start(Options {
        timer: timer.clone(),
        ..Options::default()
    })
    .await;
    let mut app = h.app().await;
    let addr = h.daemon().local_addr();
    let reg = url("slack", "Test", URL);
    let first = app.ok("bridges.register", reg.clone()).await;
    assert_eq!(h.push("slack", "/v1/hello", &hello(URL)).await.0, 200);
    let token = h.token("slack");
    let mut previous = hello(URL);
    previous["state"] = json!("error");
    let mut held = Vec::new();
    for (path, body) in [
        ("/v1/events", events(6..7)),
        ("/v1/status", json!({"state":"degraded"})),
        (
            "/v1/scans",
            json!({"scans":[{"scan_id":"old","scope":"dms","events":0,
            "window":{"from":"2026-12-15T09:00:00Z","to":"2026-12-15T10:00:00Z"},
            "started_at":"2026-12-15T09:00:00Z","finished_at":"2026-12-15T10:00:00Z","status":"complete"}]}),
        ),
        (
            "/v1/outcomes",
            json!({"outcomes":[common::spec_json("12.5").remove(0)]}),
        ),
        ("/v1/hello", previous),
        ("/v1/hello", json!({})),
    ] {
        held.push((path, Held::open(addr, &token, path, body).await));
    }
    app.ok("bridges.remove", json!({"id":"slack"})).await;
    let next = app.ok("bridges.register", reg).await;
    assert_eq!(first["registered_at"], next["registered_at"]);
    assert_eq!(h.push("slack", "/v1/hello", &hello(URL)).await.0, 200);
    timer.advance(SECOND);
    let mut answers = Vec::new();
    for (path, body) in held {
        answers.push((path, body.finish().await));
    }
    let bridge = id("slack");
    let live = h.daemon().registry().status(&bridge).unwrap();
    let (events, scopes) = h
        .daemon()
        .store()
        .call(move |s| {
            Ok((
                s.event(&bridge, &"slack:msg:D1:6.0".try_into().unwrap())?
                    .is_some(),
                s.coverage_now(&bridge, time)?,
            ))
        })
        .await
        .unwrap();
    assert!(!events, "old event committed, answers {answers:?}");
    assert!(scopes.iter().all(|s| s.summary.last_report.is_none()));
    assert!(matches!(live.status, BridgeStatus::Ok { .. }));
    assert_eq!(live.last_seen_at, Some(time));
    assert!(answers.iter().all(|(_, code)| *code == 401), "{answers:?}");
    h.stop_now().await;
}

#[tokio::test]
async fn off_on_refuses_a_held_body_but_the_normal_retry_and_duplicate_work() {
    let (_dir, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let batch = events(4..5);
    let old = Held::open(d.server.local_addr(), &token, "/v1/events", batch.clone()).await;
    for enabled in [false, true] {
        d.registry.set_enabled(&id("slack"), enabled).await.unwrap();
    }
    assert_eq!(old.finish().await, 503);
    assert!(stored(&d, "slack", "slack:msg:D1:4.0").await.is_none());
    assert_eq!(
        d.post("/v1/events", &token, &batch).await.json["accepted"],
        1
    );
    assert_eq!(
        d.post("/v1/events", &token, &batch).await.json["duplicates"],
        1
    );
    d.close().await;
}

async fn wait_for_checker(permit: &tokio::sync::OwnedSemaphorePermit) {
    // The link and our permit own the two references. A third is the
    // checker's acquisition after parsing (for outcomes, after job one).
    tokio::time::timeout(5 * SECOND, async {
        while Arc::strong_count(permit.semaphore()) < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rotation_rejects_a_parsed_hello_and_the_second_outcome_job() {
    let (_dir, d, mut token) = ready(config()).await;
    let bridge = id("slack");
    d.hello(&token, URL).await;
    for (path, body) in [
        ("/v1/hello", hello(URL)),
        ("/v1/hello", hello("http://127.0.0.1:47901")),
        (
            "/v1/outcomes",
            json!({"outcomes":[common::spec_json("12.5").remove(0)]}),
        ),
    ] {
        let turn = d.links.check_turn(&bridge).await.unwrap();
        let (answer, next) = tokio::join!(d.post(path, &token, &body), async {
            wait_for_checker(&turn).await;
            let fresh = d.registry.regenerate(&bridge).await.unwrap().unwrap();
            drop(turn);
            fresh
        });
        assert_eq!(answer.status, 401, "{path}");
        assert!(matches!(
            d.registry.status(&bridge).unwrap().status,
            BridgeStatus::Starting {
                hello_refused: None,
                ..
            }
        ));
        token = next;
        d.hello(&token, URL).await;
    }
    d.close().await;
}

#[tokio::test]
async fn the_mode_change_retires_the_old_caller_before_links_reset() {
    let (_dir, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let bridge = id("slack");
    let next = "http://127.0.0.1:47901";
    let (release, wait) = std::sync::mpsc::channel();
    let (ready, held) = tokio::sync::oneshot::channel();
    let store = d.store.clone();
    let blocker = tokio::spawn(async move {
        store
            .call(move |_| {
                ready.send(()).unwrap();
                wait.recv_timeout(10 * SECOND).unwrap();
                Ok(())
            })
            .await
            .unwrap();
    });
    held.await.unwrap();
    let change = d.registry.update(Changed {
        id: bridge.clone(),
        name: "Test".into(),
        mode: NewMode::Url { url: next.into() },
    });
    {
        tokio::pin!(change);
        // Queue the update, but stop polling it until the next writer job
        // proves the database has changed. Links still has the old hello.
        tokio::select! {
            biased;
            _ = &mut change => panic!("update did not wait for the writer"),
            () = std::future::ready(()) => {}
        }
        release.send(()).unwrap();
        blocker.await.unwrap();
        // The first job reads the credential basis. Poll again to queue
        // activation, leaving reset waiting on the caller.
        d.store.call(|_| Ok(())).await.unwrap();
        tokio::select! {
            biased;
            _ = &mut change => panic!("update did not wait for activation"),
            () = std::future::ready(()) => {}
        }
        let rows = d.store.call(|s| s.bridges()).await.unwrap();
        assert!(d.links.known(&bridge).is_some());
        assert_eq!(
            rows[0].mode,
            d.registry.get(&bridge).unwrap().registration.mode
        );
        assert_eq!(d.get("/v1/coverage", &token).await.status, 503);
        assert_eq!(d.post("/v1/hello", &token, &hello(URL)).await.status, 503);
        change.await.unwrap();
    }
    d.hello(&token, next).await;
    d.close().await;
}

#[tokio::test]
async fn unchanged_token_on_command_restart_keeps_the_accepted_push() {
    let dir = tempfile::tempdir().unwrap();
    let d = start(dir.path(), Arc::default(), config()).await;
    let token = d.register_command("slack").await;
    d.hello(&token, URL).await;
    let old = Held::open(d.server.local_addr(), &token, "/v1/events", events(8..9)).await;
    let old_hello = Held::open(d.server.local_addr(), &token, "/v1/hello", hello(URL)).await;
    d.registry.restart(&id("slack")).await.unwrap();
    common::api::until("replacement command", async || {
        matches!(
            d.sup.status(&id("slack")),
            Some(armageddond::supervisor::RunState::Running { .. })
        )
    })
    .await;
    assert_eq!(old_hello.finish().await, 503);
    assert!(d.links.action_caller(&id("slack")).is_err());
    assert_eq!(old.finish().await, 200);
    assert!(stored(&d, "slack", "slack:msg:D1:8.0").await.is_some());
    d.hello(&token, URL).await;
    assert!(d.links.action_caller(&id("slack")).is_ok());
    d.close().await;
}

#[tokio::test]
async fn a_parsed_hello_cannot_reinstate_the_old_endpoint() {
    let (_dir, d, token) = ready(config()).await;
    let bridge = id("slack");
    let next = "http://127.0.0.1:47901";
    let body = hello(URL);
    let turn = d.links.check_turn(&bridge).await.unwrap();
    let (answer, ()) = tokio::join!(d.post("/v1/hello", &token, &body), async {
        wait_for_checker(&turn).await;
        d.registry
            .update(Changed {
                id: bridge.clone(),
                name: "Test".into(),
                mode: NewMode::Url { url: next.into() },
            })
            .await
            .unwrap();
        drop(turn);
    });
    assert_eq!(answer.status, 503);
    assert!(d.links.known(&bridge).is_none());
    d.hello(&token, next).await;
    d.close().await;
}

/// A clock for one private server. Hold its writer at the first timestamp
/// inside the job, after admission and before publishing its result.
struct WriterClock {
    calls: std::sync::atomic::AtomicUsize,
    ready: tokio::sync::Notify,
    wait: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl armageddon_core::clock::Clock for WriterClock {
    fn now(&self) -> jiff::Timestamp {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            self.ready.notify_one();
            self.wait.lock().unwrap().recv_timeout(10 * SECOND).unwrap();
        }
        jiff::Timestamp::now()
    }
}

#[tokio::test]
async fn rotation_during_a_url_hello_retires_the_previous_account() {
    rotation_during_commit(false).await;
}

#[tokio::test]
async fn rotation_during_a_command_hello_retires_the_previous_account() {
    rotation_during_commit(true).await;
}

async fn rotation_during_commit(command: bool) {
    use armageddond::supervisor::RunState;
    use common::api::until;
    let dir = tempfile::tempdir().unwrap();
    let d = start(dir.path(), Arc::default(), config()).await;
    let fake = common::fake::Fake::start().await;
    let bridge = id("slack");
    let running = async || {
        if command {
            until("bridge started", async || {
                matches!(d.sup.status(&bridge), Some(RunState::Running { .. }))
            })
            .await;
        }
    };
    let token = if command {
        d.register_command("slack").await
    } else {
        d.register_url("slack", &fake.url).await
    };
    running().await;
    let mut declaration = hello(&fake.url);
    declaration["account"] = json!({"id":"A"});
    declaration["limits"] = json!({"max_in_flight":4});
    assert_eq!(d.post("/v1/hello", &token, &declaration).await.status, 200);
    assert!(d.links.action_caller(&bridge).is_ok());
    fake.hold(true);
    fake.set_health(json!({"state":"error","version":"0.1.0"}));
    let health = tokio::spawn({
        let links = d.links.clone();
        async move { links.test(&id("slack")).await.unwrap() }
    });
    let settings = tokio::spawn({
        let links = d.links.clone();
        async move { links.settings(&id("slack")).await.unwrap() }
    });
    until("both calls reached account A", async || {
        fake.health_calls() == 1 && fake.settings_calls() == 1
    })
    .await;
    let (release, wait) = std::sync::mpsc::channel();
    let clock = Arc::new(WriterClock {
        calls: Default::default(),
        ready: Default::default(),
        wait: std::sync::Mutex::new(wait),
    });
    let server = IngestServer::bind(
        config(),
        d.registry.clone(),
        d.store.clone(),
        d.status.clone(),
        clock.clone(),
        d.executor.clone(),
    )
    .await
    .unwrap();
    declaration["account"] = json!({"id":"B"});
    let held = Held::open(
        server.local_addr(),
        &token,
        "/v1/hello",
        declaration.clone(),
    )
    .await;
    let (status, fresh) = tokio::join!(held.finish(), async {
        tokio::time::timeout(5 * SECOND, clock.ready.notified())
            .await
            .unwrap();
        // Even rotation must now consult the same writer. It cannot cut
        // between the committed hello and its publication.
        let rotate = d.registry.regenerate(&bridge);
        tokio::pin!(rotate);
        tokio::select! {
            biased;
            _ = &mut rotate => panic!("rotation bypassed the writer"),
            () = std::future::ready(()) => {}
        }
        release.send(()).unwrap();
        rotate.await.unwrap();
        running().await;
        let fresh = d.command_token("slack").await;
        assert_eq!(d.post("/v1/hello", &fresh, &json!({})).await.status, 422);
        fresh
    });
    assert_eq!(status, 200);
    let stored = d.store.call(|s| s.hellos()).await.unwrap();
    assert!(stored.is_empty(), "rotation retires the active hello");
    let previous: String = rusqlite::Connection::open_with_flags(
        dir.path().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT account FROM awaiting_hello WHERE bridge_id = 'slack'",
        [],
        |r| r.get(0),
    )
    .unwrap();
    assert_eq!(previous, "B");
    let published = d.links.known(&bridge).unwrap();
    assert_eq!(published.facts.account.as_ref().unwrap().id.as_str(), "B");
    assert_eq!(d.get("/v1/coverage", &token).await.status, 401);
    let before = d.status.get(&bridge).unwrap();
    assert_eq!(before.at, published.at);
    assert!(d.links.action_caller(&bridge).is_err());
    fake.hold(false);
    assert!(matches!(
        health.await.unwrap(),
        armageddon_proto::local_api::bridges::TestResult::Answered { .. }
    ));
    settings.await.unwrap();
    assert!(d.links.settings_revision(&bridge).is_none());
    assert_eq!(d.status.get(&bridge).as_ref(), Some(&before));
    assert!(matches!(
        d.registry.status(&bridge).unwrap().status,
        BridgeStatus::Starting {
            hello_refused: Some(_),
            ..
        }
    ));
    assert_eq!(d.get("/v1/coverage", &fresh).await.status, 409);
    assert_eq!(d.post("/v1/hello", &fresh, &declaration).await.status, 200);
    assert!(d.links.action_caller(&bridge).is_ok());
    assert!(matches!(
        d.registry.status(&bridge).unwrap().status,
        BridgeStatus::Ok { .. }
    ));
    assert_eq!(d.get("/v1/coverage", &fresh).await.status, 200);
    server.shutdown().await;
    d.close().await;
}
