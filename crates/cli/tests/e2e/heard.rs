//! "Last heard from" (`last_seen_at`) is the latest of a hello, a push of any kind (events,
//! scans, outcomes, status) or a health answer, and never goes back: not when the daemon's clock
//! is set back and a push made then, and not across a restart, where the stored hello is older
//! than the last health answer. On a test clock, so each time is exact.

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::store::RequestState;
use armageddond::timer::ManualTimer;
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::harness::{E2e, Played, time};
use crate::requests::{stored, thread};

/// Waits until `bridge`'s `last_seen_at` is `at`.
async fn heard_at(e2e: &E2e, at: Timestamp, after: &str) {
    e2e.until("bridges", after, async |api| {
        let b = api.ok("bridges.get", json!({"id": "played"})).await;
        (time(&b["last_seen_at"]) == Some(at)).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn last_heard_from_is_the_latest_of_anything_the_bridge_said() {
    let start: Timestamp = "2026-12-15T10:00:00Z".parse().unwrap();
    let timer = Arc::new(ManualTimer::new(start));
    let mut e2e = E2e::start_on(timer.clone()).await;
    let mut api = e2e.api().await;
    let played = Played::start();
    let token = e2e.played(&mut api, "played", &played).await;
    heard_at(&e2e, start, "the hello").await;
    let ten = Duration::from_secs(10);
    let now = || armageddon_core::clock::Clock::now(&*timer);

    timer.advance(ten);
    let event = json!({"id": "slack:msg:D1:1.0", "kind": "message.dm",
                       "occurred_at": start.to_string(), "scope": "dms",
                       "subject": "slack:msg:D1:1.0", "text": "one"});
    let (status, body) = e2e
        .push(&token, "/v1/events", &json!({"events": [event]}))
        .await;
    assert_eq!(status, 200, "{body}");
    heard_at(&e2e, now(), "the events").await;

    timer.advance(ten);
    let report = json!({"scan_id": "s-1", "scope": "dms",
                        "window": {"from": start.to_string(), "to": now().to_string()},
                        "status": "complete", "events": 1,
                        "started_at": now().to_string(), "finished_at": now().to_string()});
    let (status, body) = e2e
        .push(&token, "/v1/scans", &json!({"scans": [report]}))
        .await;
    assert_eq!(status, 200, "{body}");
    heard_at(&e2e, now(), "the scans").await;

    let bridge = "played".try_into().unwrap();
    let id = thread(&e2e, &bridge, "slack:msg:D1:1.0").await;
    e2e.until("bridges", "the request was sent", async |_| {
        (stored(&e2e, &id).await.state == RequestState::Sent).then_some(())
    })
    .await;
    timer.advance(ten);
    let outcome = json!({"type": "request", "request_id": id.as_str(), "status": "completed",
                         "at": now().to_string(), "events": 0});
    let (status, body) = e2e
        .push(&token, "/v1/outcomes", &json!({"outcomes": [outcome]}))
        .await;
    assert_eq!((status, &body["accepted"]), (200, &json!(1)), "{body}");
    heard_at(&e2e, now(), "the outcome").await;

    timer.advance(ten);
    let (status, body) = e2e
        .push(
            &token,
            "/v1/status",
            &json!({"state": "ok", "message": null}),
        )
        .await;
    assert_eq!(status, 204, "{body}");
    heard_at(&e2e, now(), "the status").await;

    // The health check, a minute after the hello.
    let minute = start + jiff::SignedDuration::from_mins(1);
    timer.set(minute);
    heard_at(&e2e, minute, "the health answer").await;
    assert!(
        played
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "GET /v1/health")
    );

    // A push read on a clock set back doesn't move it back.
    timer.set(start + jiff::SignedDuration::from_secs(5));
    let (status, body) = e2e
        .push(
            &token,
            "/v1/events",
            &json!({"events": [{"id": "slack:msg:D1:2.0",
               "kind": "message.dm", "occurred_at": start.to_string(), "scope": "dms",
               "subject": "slack:msg:D1:2.0", "text": "two"}]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let b: Value = api.ok("bridges.get", json!({"id": "played"})).await;
    assert_eq!(time(&b["last_seen_at"]), Some(minute), "{b}");

    // A restart: the stored hello says 10:00:00, the last health answer 10:01:00.
    drop(api);
    e2e.restart().await;
    let mut api = e2e.api().await;
    let b: Value = api.ok("bridges.get", json!({"id": "played"})).await;
    assert_eq!(time(&b["last_seen_at"]), Some(minute), "{b}");
    // Its immediate health answer at 10:00:05 settles it, without moving the
    // persisted time back. Wait for that round before moving the clock again.
    e2e.until("bridges", "the startup health answer", async |api| {
        let b = api.ok("bridges.get", json!({"id": "played"})).await;
        (b["status"]["state"] == "ok" && time(&b["status"]["since"]) == Some(now())).then_some(())
    })
    .await;
    // The next periodic health answer moves it forward.
    let later = now() + jiff::SignedDuration::from_mins(2);
    timer.set(later);
    heard_at(&e2e, later, "a health answer after the restart").await;
    e2e.restart().await;
    let mut api = e2e.api().await;
    let b: Value = api.ok("bridges.get", json!({"id": "played"})).await;
    assert_eq!(time(&b["last_seen_at"]), Some(later), "{b}");
    e2e.stop().await;
}

/// Three manual health checks reach the same counter as periodic checks.
/// Keep the clock still so the only HTTP calls are the ones we request.
#[tokio::test(flavor = "multi_thread")]
async fn armctl_bridges_explains_a_500_and_a_refused_connection() {
    use crate::harness::armctl_out;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpSocket};

    let timer = Arc::new(ManualTimer::new(Timestamp::now()));
    let mut e2e = E2e::start_on(timer).await;
    let mut api = e2e.api().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    // Reserve the second port without listening. No other test can take it.
    let unused = TcpSocket::new_v4().unwrap();
    unused.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    for (id, addr) in [
        ("broken", listener.local_addr().unwrap()),
        ("silent", unused.local_addr().unwrap()),
    ] {
        let played = Played {
            url: format!("http://{addr}"),
            calls: Default::default(),
        };
        e2e.played(&mut api, id, &played).await;
    }
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = BufReader::new((&mut socket).take(16 * 1024));
            let mut line = String::new();
            request.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /v1/health "));
            while line != "\r\n" {
                line.clear();
                assert_ne!(request.read_line(&mut line).await.unwrap(), 0);
            }
            socket.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        }
    });
    for (id, failure) in [
        ("broken", json!({"kind":"status","status":500})),
        ("silent", json!({"kind":"connect"})),
    ] {
        for _ in 0..3 {
            api.ok("bridges.test", json!({"id":id})).await;
        }
        let bridge = api.ok("bridges.get", json!({"id":id})).await;
        assert_eq!(bridge["status"]["state"], "unreachable");
        assert_eq!(bridge["status"]["failure"], failure);
    }
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    let output = armctl_out(&e2e.socket(), &["bridges"]);
    for (id, why) in [
        ("broken", "Broken: it answered 500"),
        ("silent", "Silent: nothing answers on its port"),
    ] {
        let line = output.lines().find(|l| l.starts_with(id)).unwrap();
        assert!(line.contains("unreachable") && line.contains(why), "{line}");
    }
    e2e.stop().await;
}
