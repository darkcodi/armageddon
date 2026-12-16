//! The SDK's pushes (SPEC §8.2–§8.5, §17.1) against a fake daemon with scripted answers:
//! retries, backoff, `Retry-After`, `401`, `409 hello_required`, refused hellos, rejections and
//! order. §20.2 check 14.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// covers their helpers too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::time::Duration;

use armageddon_bridge::sdk::{Level, Options, PushError};
use armageddon_proto::BridgeState;
use serde_json::{Value, json};
use support::*;

const WITHIN: Duration = Duration::from_secs(20);

fn secs(waits: &[Duration]) -> Vec<f64> {
    waits.iter().map(Duration::as_secs_f64).collect()
}

fn within_a_fifth(wait: Duration, of: u64) -> bool {
    let of = Duration::from_secs(of);
    wait >= of * 80 / 100 && wait <= of * 120 / 100
}

async fn health(started: &Started) -> Value {
    read(
        http()
            .get(started.url("/v1/health"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await
    .1
}

/// §20.2 check 14: `503` and `429` are retried with backoff, `Retry-After` wins, and nothing
/// is lost or reordered.
#[tokio::test]
async fn failed_pushes_back_off_honour_retry_after_and_lose_nothing() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0 | 1) => Reply::Error(503, "unavailable", None),
        ("/v1/events", 2) => Reply::Error(429, "rate_limited", Some(7)),
        ("/v1/events", 3) => Reply::Error(503, "unavailable", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started
        .ctx()
        .push_events((1..=4).map(event).collect())
        .await
        .unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 5
        })
        .await;

    let pushes = daemon.of("/v1/events");
    for push in &pushes {
        assert_eq!(push.body, pushes[0].body, "the same batch, unchanged");
    }
    assert_eq!(
        daemon.event_ids(),
        [
            "echo:msg:ops:1",
            "echo:msg:ops:2",
            "echo:msg:ops:3",
            "echo:msg:ops:4"
        ]
        .repeat(5)
    );
    let waits = started.clock.sleeps();
    assert_eq!(waits.len(), 4, "{:?}", secs(&waits));
    assert!(within_a_fifth(waits[0], 1), "{:?}", secs(&waits));
    assert!(within_a_fifth(waits[1], 2), "{:?}", secs(&waits));
    assert_eq!(waits[2], Duration::from_secs(7), "Retry-After wins");
    assert!(within_a_fifth(waits[3], 4), "{:?}", secs(&waits));
}

/// A `4xx` without the daemon's error body (a wrong ARMAGEDDON_URL reaching some other server)
/// is retried, never taken as a refusal: nothing is dropped.
#[tokio::test]
async fn a_4xx_without_a_spec_body_is_retried_and_nothing_is_lost() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => Reply::Raw(404, "<html><body>Not Found</body></html>"),
        ("/v1/events", 1) => Reply::Raw(400, ""),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 3
        })
        .await;
    assert_eq!(daemon.event_ids(), ["echo:msg:ops:1"; 3]);
    assert!(
        started.lines.at(Level::Error).is_empty(),
        "{}",
        started.lines.text()
    );
}

/// `401`: pushing stops, the bridge's own state is `error`, and the same batch is tried again
/// every 60 s until the token is taken.
#[tokio::test]
async fn on_401_the_state_is_error_and_the_batch_is_tried_every_minute() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0..=2) => Reply::Error(401, "unauthorized", None),
        ("/v1/events", 3) => Reply::Hang,
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 4
        })
        .await;
    let waits = started.clock.sleeps();
    assert_eq!(waits, [Duration::from_secs(60); 3]);
    assert!(
        started
            .lines
            .at(Level::Error)
            .iter()
            .any(|l| l.contains("refused this bridge's token")),
        "{}",
        started.lines.text()
    );
    // The fourth try is in the daemon's hands; until it answers, the state stays `error`.
    assert_eq!(health(&started).await["state"], "error");
}

#[tokio::test]
async fn once_the_token_is_taken_again_the_state_recovers() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => Reply::Error(401, "unauthorized", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 2
        })
        .await;
    for _ in 0..200 {
        if health(&started).await["state"] != "error" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(health(&started).await["state"], "needs_settings");
}

/// `409 hello_required`: hello again, then the same batch again.
#[tokio::test]
async fn hello_required_brings_hello_then_the_same_batch() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => Reply::Error(409, "hello_required", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 2
        })
        .await;
    let calls: Vec<String> = daemon
        .calls()
        .into_iter()
        .filter(|c| c != "POST /v1/status")
        .collect();
    assert_eq!(
        calls,
        [
            "POST /v1/hello",
            "POST /v1/events",
            "POST /v1/hello",
            "POST /v1/events"
        ]
    );
    let pushes = daemon.of("/v1/events");
    assert_eq!(pushes[0].body, pushes[1].body);
}

/// A refused hello: each problem logged, the state `error`, hello again every 60 s, and nothing
/// pushed until one is accepted (SPEC §7.4).
#[tokio::test]
async fn after_a_refused_hello_nothing_is_pushed_until_one_is_accepted() {
    let refusal = json!({"error": {"code": "invalid_hello", "message": "2 problems", "problems": [
        {"path": "base_url", "message": "isn't the registered address"},
        {"path": "scopes[0].id", "message": "declared twice"}
    ]}});
    let daemon = FakeDaemon::start(move |seen, n| match (seen.path.as_str(), n) {
        ("/v1/hello", 0 | 1) => Reply::Json(422, refusal.clone()),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    let calls = daemon.calls();
    let first_push = calls.iter().position(|c| c == "POST /v1/events").unwrap();
    assert_eq!(
        &calls[..first_push],
        ["POST /v1/hello", "POST /v1/hello", "POST /v1/hello"],
        "no push before the third hello was accepted"
    );
    assert_eq!(
        started.clock.sleeps()[..2],
        [Duration::from_secs(60), Duration::from_secs(60)]
    );
    let errors = started.lines.at(Level::Error);
    for problem in [
        "base_url: isn't the registered address",
        "scopes[0].id: declared twice",
    ] {
        assert!(
            errors.iter().filter(|l| l.contains(problem)).count() >= 2,
            "{problem}: {}",
            started.lines.text()
        );
    }
}

#[tokio::test]
async fn while_hello_is_refused_health_says_error() {
    let daemon = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/hello" => Reply::Json(
            422,
            json!({"error": {"code": "invalid_hello", "message": "1 problem",
                "problems": [{"path": "base_url", "message": "isn't the registered address"}]}}),
        ),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    for _ in 0..200 {
        if health(&started).await["state"] == "error" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let health = health(&started).await;
    assert_eq!(health["state"], "error");
    assert!(
        health["message"]
            .as_str()
            .unwrap()
            .contains("base_url: isn't the registered address")
    );
}

/// A rejected event is logged and never sent again; the report of its scan goes `partial`,
/// since a rejected event isn't delivered (SPEC §8.2, §11.2).
#[tokio::test]
async fn a_rejected_event_is_logged_never_resent_and_its_report_goes_partial() {
    let daemon = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/events" => Reply::Json(
            200,
            json!({"accepted": 1, "duplicates": 0, "updated": 0, "rejected": [
                {"index": 1, "id": "echo:msg:ops:2",
                 "error": {"code": "invalid_field", "field": "occurred_at", "message": "not RFC 3339"}}
            ]}),
        ),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started
        .ctx()
        .push_scan(vec![event(1), event(2)], report("s-1", 2))
        .await
        .unwrap();
    started
        .ctx()
        .push_scan(vec![event(3)], report("s-2", 1))
        .await
        .unwrap();
    let seen = daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/scans").count() == 2
        })
        .await;
    let order: Vec<String> = seen
        .iter()
        .filter(|s| s.path == "/v1/events" || s.path == "/v1/scans")
        .map(Seen::call)
        .collect();
    assert_eq!(
        order,
        [
            "POST /v1/events",
            "POST /v1/scans",
            "POST /v1/events",
            "POST /v1/scans"
        ]
    );
    let scans = daemon.of("/v1/scans");
    assert_eq!(scans[0].body["scans"][0]["status"], "partial");
    assert_eq!(scans[0].body["scans"][0]["error"]["code"], "invalid_field");
    assert_eq!(scans[1].body["scans"][0]["status"], "complete");
    assert_eq!(
        daemon.event_ids(),
        ["echo:msg:ops:1", "echo:msg:ops:2", "echo:msg:ops:3"]
    );
    let errors = started.lines.at(Level::Error);
    assert!(
        errors
            .iter()
            .any(|l| l.contains("echo:msg:ops:2") && l.contains("not RFC 3339")),
        "{}",
        started.lines.text()
    );
}

/// A batch the daemon refuses outright (a non-retryable `4xx` with its error body) is dropped
/// and logged, and the scans it held events of go `partial`. Pushing goes on.
#[tokio::test]
async fn a_refused_batch_is_dropped_logged_and_taints_its_scan() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => Reply::Error(413, "too_large", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started
        .ctx()
        .push_scan(vec![event(1)], report("s-1", 1))
        .await
        .unwrap();
    started.ctx().push_events(vec![event(2)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 2
        })
        .await;
    assert_eq!(daemon.event_ids(), ["echo:msg:ops:1", "echo:msg:ops:2"]);
    let scans = daemon.of("/v1/scans");
    assert_eq!(scans[0].body["scans"][0]["status"], "partial");
    assert!(
        started
            .lines
            .at(Level::Error)
            .iter()
            .any(|l| l
                .contains("refused 1 event (seq 1 to 1, the first in segment 1 at byte 21) (413): too_large: too_large (fake); it is dropped")),
        "{}",
        started.lines.text()
    );
}

/// Events go before their report, whatever the batches: 600 events are two batches, then the
/// report, then what came after.
#[tokio::test]
async fn a_report_goes_only_after_all_its_events_are_delivered() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 1) => Reply::Error(503, "unavailable", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started
        .ctx()
        .push_scan((1..=600).map(event).collect(), report("s-1", 600))
        .await
        .unwrap();
    started.ctx().push_events(vec![event(601)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 4
        })
        .await;
    let order: Vec<(String, usize)> = daemon
        .seen()
        .iter()
        .filter(|s| s.path == "/v1/events" || s.path == "/v1/scans")
        .map(|s| {
            let n = s.body["events"]
                .as_array()
                .or(s.body["scans"].as_array())
                .map_or(0, Vec::len);
            (s.path.clone(), n)
        })
        .collect();
    assert_eq!(
        order,
        [
            ("/v1/events".to_owned(), 500),
            ("/v1/events".to_owned(), 100),
            ("/v1/events".to_owned(), 100),
            ("/v1/scans".to_owned(), 1),
            ("/v1/events".to_owned(), 1),
        ]
    );
}

/// A scan's events are sent with its `scan_id`, the scan run that found them (SPEC §10), so
/// the daemon and the checker can tie them to their report; one with a `scan_id` of its own
/// keeps it.
#[tokio::test]
async fn a_scans_events_carry_its_scan_id_unless_they_have_their_own() {
    let daemon = FakeDaemon::start(|_, _| Reply::Default).await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let mut own = event(2);
    own.scan_id = Some("its-own".try_into().unwrap());
    started
        .ctx()
        .push_scan(vec![event(1), own], report("s-1", 2))
        .await
        .unwrap();
    started.ctx().push_events(vec![event(3)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .filter(|s| s.path == "/v1/events")
                .flat_map(|s| s.body["events"].as_array().cloned().unwrap_or_default())
                .count()
                == 3
        })
        .await;
    let scan_ids: Vec<Value> = daemon
        .seen()
        .iter()
        .filter(|s| s.path == "/v1/events")
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap_or_default())
        .map(|e| e["scan_id"].clone())
        .collect();
    assert_eq!(scan_ids, [json!("s-1"), json!("its-own"), Value::Null]);
}

/// A status is latest-wins and goes at once, not behind a backlog of events (SPEC §8.5).
#[tokio::test]
async fn a_status_goes_at_once_and_the_latest_wins() {
    let daemon = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/events" => Reply::Hang,
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    started.ctx().set_status(
        BridgeState::Degraded,
        Some("Rate-limited by the source".to_owned()),
        None,
    );
    started.ctx().set_status(
        BridgeState::Degraded,
        Some("Behind by 2 hours".to_owned()),
        None,
    );
    let seen = daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/status" && s.body["message"] == "Behind by 2 hours")
        })
        .await;
    let last = seen.iter().rfind(|s| s.path == "/v1/status").unwrap();
    assert_eq!(last.body["state"], "degraded");
    assert_eq!(health(&started).await["message"], "Behind by 2 hours");
}

/// A status message is often an outside system's error text: the SDK cleans and cuts it, so
/// the daemon and health get at most 300 characters with nothing that hides or reorders text.
#[tokio::test]
async fn a_status_message_is_cleaned_and_cut_before_it_is_told() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    // Once the hello is taken, so the status goes as a push of its own.
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    let raw = format!(
        "source says \u{202e}gnp.exe\nRetry at 10:40\u{2028}{}",
        "x".repeat(400)
    );
    started
        .ctx()
        .set_status(BridgeState::Degraded, Some(raw), None);
    let seen = daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/status" && s.body["state"] == "degraded")
        })
        .await;
    let told = seen.iter().rfind(|s| s.path == "/v1/status").unwrap().body["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(told.chars().count(), 300);
    assert!(
        told.starts_with("source says gnp.exe Retry at 10:40 xxx"),
        "{told}"
    );
    assert!(told.ends_with("x…"), "{told}");
    assert_eq!(health(&started).await["message"], told.as_str());
}

/// At the cap, events are refused whole, and the bridge says it is degraded; reports are still
/// taken.
#[tokio::test]
async fn at_the_outbox_cap_events_are_refused_and_the_bridge_is_degraded() {
    let daemon = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/events" => Reply::Hang,
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let bridge = Room {
        options: Some(Options {
            outbox_cap: 2048,
            ..Options::default()
        }),
    };
    let started = start(bridge, &daemon, dir.path()).await;
    let (status, _) = put_settings(
        started.running.base_url().as_ref(),
        &json!({"base_revision": "r0", "values": {"room": "ops"}}),
    )
    .await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/hello" && s.body["state"] == "ok")
        })
        .await;
    assert_eq!(health(&started).await["state"], "ok");
    started
        .ctx()
        .push_events((1..=5).map(event).collect())
        .await
        .unwrap();
    let refused = started
        .ctx()
        .push_scan((6..=15).map(event).collect(), report("s-1", 10))
        .await;
    assert!(matches!(refused, Err(PushError::Full)), "{refused:?}");
    assert!(started.ctx().outbox_full());
    let mut failed = report("s-1", 10);
    failed.status = armageddon_proto::ScanStatus::Failed;
    failed.error = Some(armageddon_proto::ErrorDetail::new(
        armageddon_proto::ErrorCode::Unavailable,
        "outbox full",
    ));
    started.ctx().push_scan(vec![], failed).await.unwrap();
    let health = health(&started).await;
    assert_eq!(health["state"], "degraded", "{health}");
}

/// No line of the SDK's log holds the token or a secret, through settings, refusals and
/// retries.
#[tokio::test]
async fn the_log_never_holds_the_token_or_a_secret() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => Reply::Error(401, "unauthorized", None),
        ("/v1/events", 1) => Reply::Error(503, "unavailable", None),
        ("/v1/hello", 0) => Reply::Error(422, "invalid_hello", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let base = started.running.base_url().to_string();
    put_settings(
        &base,
        &json!({"base_revision": "r0", "values": {"room": "ops"}, "secrets": {"api_token": SECRET}}),
    )
    .await;
    put_settings(
        &base,
        &json!({"base_revision": "r0", "values": {}, "secrets": {"api_token": SECRET}}),
    )
    .await;
    put_settings(
        &base,
        &json!({"base_revision": "r1", "values": {"api_token": SECRET}}),
    )
    .await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 3
        })
        .await;
    let text = started.lines.text();
    assert!(text.contains("refused this bridge's token"), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
    assert!(!text.contains(TOKEN.trim_start_matches("armb_")), "{text}");
    assert!(!text.contains(SECRET), "{text}");
}

/// A hello refused after one was taken stops pushing too, until one is taken again.
#[tokio::test]
async fn a_hello_refused_after_one_was_taken_stops_pushing() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let take_again = Arc::new(AtomicBool::new(false));
    let switch = take_again.clone();
    let daemon = FakeDaemon::start(move |seen, n| match (seen.path.as_str(), n) {
        ("/v1/hello", 1..) if !switch.load(Ordering::SeqCst) => Reply::Json(
            422,
            json!({"error": {"code": "invalid_hello", "message": "1 problem",
                "problems": [{"path": "scopes[0].label", "message": "too long"}]}}),
        ),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    put_settings(
        started.running.base_url().as_ref(),
        &json!({"base_revision": "r0", "values": {"room": "ops"}}),
    )
    .await;
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/hello").count() >= 2
        })
        .await;
    for _ in 0..500 {
        if health(&started).await["state"] == "error" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(health(&started).await["state"], "error");

    started.ctx().push_events(vec![event(1)]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(daemon.of("/v1/events").is_empty(), "{:?}", daemon.calls());

    take_again.store(true, Ordering::SeqCst);
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    assert_eq!(health(&started).await["state"], "ok");
}

/// A push the daemon took but whose answer can't be read (empty, cut short or over 1 MiB):
/// the batch is done, and the log says its rejections are unknown.
#[tokio::test]
async fn an_answer_that_cant_be_read_is_logged_and_the_batch_counts_as_taken() {
    let over: &'static str = Box::leak(" ".repeat(1024 * 1024 + 1).into_boxed_str());
    let daemon = FakeDaemon::start(move |seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => Reply::Raw(200, ""),
        ("/v1/events", 1) => Reply::Raw(200, over),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 1
        })
        .await;
    started.ctx().push_events(vec![event(2)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 2
        })
        .await;
    started.ctx().push_events(vec![event(3)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 3
        })
        .await;
    assert_eq!(
        daemon.event_ids(),
        ["echo:msg:ops:1", "echo:msg:ops:2", "echo:msg:ops:3"]
    );
    let warnings = started.lines.at(Level::Warn);
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains("which it rejected is unknown"))
            .count(),
        2,
        "{}",
        started.lines.text()
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("cut short or over 1 MiB"))
    );
}

/// A stopping bridge waits for nothing the daemon isn't taking: with its pushes backing off,
/// it ends at once, and what it holds stays for the next start.
#[tokio::test]
async fn a_stopping_bridge_waits_for_no_push_that_is_backing_off() {
    let daemon = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/events" => Reply::Error(503, "unavailable", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start_with(
        Room::default(),
        &daemon,
        dir.path(),
        FakeClock::manual(),
        |_| {},
    )
    .await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stopping = std::time::Instant::now();
    started.running.stop(Duration::from_secs(8)).await;
    assert!(
        stopping.elapsed() < Duration::from_secs(1),
        "{:?}",
        stopping.elapsed()
    );
}

/// A push that backed off and is on its way again keeps the drain too.
#[tokio::test]
async fn a_push_on_its_way_after_backing_off_keeps_the_drain() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => Reply::Error(503, "unavailable", None),
        ("/v1/events", _) => Reply::Hang,
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/events").count() == 2
        })
        .await;
    let stopping = std::time::Instant::now();
    started.running.stop(Duration::from_millis(1500)).await;
    assert!(
        stopping.elapsed() >= Duration::from_millis(1400),
        "{:?}",
        stopping.elapsed()
    );
}

/// A push on its way keeps the drain: the bridge waits for its answer, up to the bound.
#[tokio::test]
async fn a_stopping_bridge_waits_for_a_push_on_its_way() {
    let daemon = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/events" => Reply::Hang,
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    let stopping = std::time::Instant::now();
    started.running.stop(Duration::from_millis(1500)).await;
    assert!(
        stopping.elapsed() >= Duration::from_millis(1400),
        "{:?}",
        stopping.elapsed()
    );
}

/// A daemon that can't be reached: hello says which URL it tried, and a stopping bridge ends
/// at once, its events kept.
#[tokio::test]
async fn an_unreachable_daemon_is_named_and_stopping_waits_for_nothing() {
    // A port bound and never listened on, held to the end: a connect to it is refused, and no
    // other process can take it meanwhile (one did, between a listener's drop and the push).
    let held = tokio::net::TcpSocket::new_v4().unwrap();
    held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = held.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}");
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let running = armageddon_bridge::sdk::Sdk::new(Room::default(), env(&url, dir.path()))
        .clock(FakeClock::manual())
        .log(lines.log())
        .start()
        .await
        .unwrap();
    running.ctx().push_events(vec![event(1)]).await.unwrap();
    let said = format!("the daemon at {url} can't be reached");
    let waited = std::time::Instant::now();
    while !lines.text().contains(&said) {
        assert!(waited.elapsed() < WITHIN, "{}", lines.text());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stopping = std::time::Instant::now();
    running.stop(Duration::from_secs(8)).await;
    assert!(
        stopping.elapsed() < Duration::from_secs(1),
        "{:?}",
        stopping.elapsed()
    );
    drop(held);
}

/// A bridge that pushes from configure, as the mock plays its history once its settings are
/// set: what configure makes under new settings goes only after the hello that declares them is
/// accepted, so the daemon never refuses it as "not a scope of the current hello".
#[derive(Clone, Default)]
struct Plays(Room);

impl armageddon_bridge::sdk::Bridge for Plays {
    fn describe(&self) -> armageddon_bridge::sdk::Describe {
        self.0.describe()
    }

    fn validate(
        &self,
        settings: &armageddon_bridge::sdk::Settings,
    ) -> Vec<armageddon_proto::Problem> {
        self.0.validate(settings)
    }

    async fn configure(
        &self,
        settings: &armageddon_bridge::sdk::Settings,
        ctx: &armageddon_bridge::sdk::Ctx,
    ) -> armageddon_bridge::sdk::Configured {
        let configured = self.0.configure(settings, ctx).await;
        if settings.value::<String>("room").is_some() {
            ctx.push_scan(vec![event(1), event(2)], report("s-1", 2))
                .await
                .unwrap();
        }
        configured
    }
}

#[tokio::test]
async fn what_configure_pushes_after_a_put_goes_only_after_the_hello_that_follows() {
    // The hello after the PUT is answered 503 once: until the next one is accepted, the daemon
    // still holds the hello without the scope.
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/hello", 1) => Reply::Error(503, "unavailable", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Plays::default(), &daemon, dir.path()).await;
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    let (status, _) = put_settings(
        started.running.base_url().as_ref(),
        &json!({"base_revision": "r0", "values": {"room": "ops"}}),
    )
    .await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/scans"))
        .await;
    let calls: Vec<String> = daemon
        .seen()
        .iter()
        .map(|s| s.path.clone())
        .filter(|p| p != "/v1/status")
        .collect();
    assert_eq!(
        calls,
        [
            "/v1/hello",
            "/v1/hello",
            "/v1/hello",
            "/v1/events",
            "/v1/scans"
        ],
        "the history went before the hello that declares its scope"
    );
}

/// The bridge, configured, once its hello says `ok`.
async fn configured(daemon: &FakeDaemon, dir: &std::path::Path) -> Started {
    let started = start(Room::default(), daemon, dir).await;
    let (status, _) = put_settings(
        started.running.base_url().as_ref(),
        &json!({"base_revision": "r0", "values": {"room": "ops"}}),
    )
    .await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/hello" && s.body["state"] == "ok")
        })
        .await;
    started
}

const UNREADABLE: &str = "The daemon can't read what this bridge sends";

/// A `400 invalid_json` for a batch says the daemon couldn't read the bytes sent, never that
/// the items are wrong: an error line naming the batch and none of its content, the bridge
/// `degraded` until a batch is taken, and the same report sent again, whole and `complete`.
#[tokio::test]
async fn a_400_invalid_json_is_an_error_says_degraded_and_sends_again() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/scans", 0) => Reply::Error(400, "invalid_json", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = configured(&daemon, dir.path()).await;
    started
        .ctx()
        .push_scan(vec![], report("s-secret-scan", 0))
        .await
        .unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/status" && s.body["message"] == UNREADABLE)
        })
        .await;
    let said = daemon
        .of("/v1/status")
        .into_iter()
        .find(|s| s.body["message"] == UNREADABLE)
        .unwrap();
    assert_eq!(said.body["state"], "degraded", "{}", said.body);
    daemon
        .wait_for(WITHIN, |s| {
            s.iter().filter(|s| s.path == "/v1/scans").count() == 2
        })
        .await;
    let scans = daemon.of("/v1/scans");
    assert_eq!(scans[0].body, scans[1].body);
    assert_eq!(scans[1].body["scans"][0]["status"], "complete");
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .rev()
                .find(|s| s.path == "/v1/status")
                .is_some_and(|s| s.body["state"] == "ok")
        })
        .await;
    let errors = started.lines.at(Level::Error);
    let said: Vec<&String> = errors
        .iter()
        .filter(|l| l.contains("couldn't read 1 scan (seq"))
        .collect();
    assert_eq!(said.len(), 1, "{}", started.lines.text());
    assert!(said[0].contains("400 invalid_json"), "{}", said[0]);
    assert!(said[0].contains("seq "), "{}", said[0]);
    assert!(!said[0].contains("s-secret-scan"), "{}", said[0]);
    assert!(
        started
            .lines
            .text()
            .contains("the daemon reads what this bridge sends again"),
        "{}",
        started.lines.text()
    );
}

/// A second `400 invalid_json` for the same batch: what is on disk is what it is, and one item
/// must not stop every push behind it. It is dropped, logged, and the next goes.
#[tokio::test]
async fn a_400_invalid_json_twice_for_one_batch_drops_it_and_goes_on() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/scans", 0 | 1) => Reply::Error(400, "invalid_json", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = configured(&daemon, dir.path()).await;
    started
        .ctx()
        .push_scan(vec![], report("s-1", 0))
        .await
        .unwrap();
    started.ctx().push_events(vec![event(9)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    assert_eq!(daemon.of("/v1/scans").len(), 2);
    assert_eq!(daemon.event_ids(), ["echo:msg:ops:9"]);
    let text = started.lines.text();
    // Named as the first refusal names it: by seq and place, never by content.
    assert!(
        text.contains("refused 1 scan (seq 1 to 1, the first in segment 1 at byte "),
        "{text}"
    );
    assert!(text.contains("; it is dropped"), "{text}");
}

/// The bridge, configured on a manual clock, once its hello says `ok`.
async fn configured_manually(daemon: &FakeDaemon, dir: &std::path::Path) -> Started {
    let started = start_with(Room::default(), daemon, dir, FakeClock::manual(), |_| {}).await;
    let (status, _) = put_settings(
        started.running.base_url().as_ref(),
        &json!({"base_revision": "r0", "values": {"room": "ops"}}),
    )
    .await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/hello" && s.body["state"] == "ok")
        })
        .await;
    started
}

/// Moves the manual clock on a minute at a time until `done`, so each backoff ends.
async fn advancing(
    daemon: &FakeDaemon,
    clock: &FakeClock,
    done: impl Fn(&[Seen]) -> bool,
) -> Vec<Seen> {
    let start = std::time::Instant::now();
    loop {
        let seen = daemon.seen();
        if done(&seen) {
            return seen;
        }
        assert!(start.elapsed() < WITHIN, "{seen:#?}");
        clock.advance(Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The scan ids of each push to `/v1/scans`, in order.
fn scans_sent(daemon: &FakeDaemon) -> Vec<Vec<String>> {
    daemon
        .of("/v1/scans")
        .iter()
        .map(|s| {
            s.body["scans"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["scan_id"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

/// QA d90b197/01: a scan joined the outbox after its batch was refused `400 invalid_json`, so
/// the batch sent again had grown, and its second refusal dropped both. Only what the daemon
/// couldn't read twice is dropped: the refused batch goes again as it was, and the scan that
/// joined since is sent as new, once. A `503` between the two refusals doesn't change which
/// batch it is.
#[tokio::test]
async fn a_second_400_drops_only_the_batch_refused_twice_and_sends_what_joined_it() {
    for between in [false, true] {
        let daemon = FakeDaemon::start(move |seen, n| match (seen.path.as_str(), n, between) {
            ("/v1/scans", 0, _) | ("/v1/scans", 1, false) | ("/v1/scans", 2, true) => {
                Reply::Error(400, "invalid_json", None)
            }
            ("/v1/scans", 1, true) => Reply::Error(503, "unavailable", None),
            _ => Reply::Default,
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let started = configured_manually(&daemon, dir.path()).await;
        started
            .ctx()
            .push_scan(vec![], report("s-1", 0))
            .await
            .unwrap();
        daemon
            .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/scans"))
            .await;
        // The pusher waits on the clock before it sends again: s-2 is in the outbox by then.
        started
            .ctx()
            .push_scan(vec![], report("s-2", 0))
            .await
            .unwrap();
        let tries = if between { 4 } else { 3 };
        advancing(&daemon, &started.clock, |s| {
            s.iter().filter(|s| s.path == "/v1/scans").count() == tries
        })
        .await;
        let mut expected = vec![vec!["s-1"]; tries - 1];
        expected.push(vec!["s-2"]);
        assert_eq!(scans_sent(&daemon), expected, "a 503 between: {between}");
        let text = started.lines.text();
        assert!(
            text.contains("the daemon refused 1 scan (seq 1 to 1, the first in segment 1 at byte "),
            "{text}"
        );
        assert!(text.contains("; it is dropped"), "{text}");
        assert!(!text.contains("2 scans"), "{text}");
    }
}

/// The same for events: an event that joined after its batch was refused is sent once, as new,
/// and only the event refused twice is dropped.
#[tokio::test]
async fn a_second_400_drops_only_the_events_refused_twice() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0 | 1) => Reply::Error(400, "invalid_json", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = configured_manually(&daemon, dir.path()).await;
    started.ctx().push_events(vec![event(1)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    started.ctx().push_events(vec![event(2)]).await.unwrap();
    advancing(&daemon, &started.clock, |s| {
        s.iter().filter(|s| s.path == "/v1/events").count() == 3
    })
    .await;
    let sent: Vec<Vec<String>> = daemon
        .of("/v1/events")
        .iter()
        .map(Seen::event_ids)
        .collect();
    assert_eq!(
        sent,
        [
            vec!["echo:msg:ops:1"],
            vec!["echo:msg:ops:1"],
            vec!["echo:msg:ops:2"]
        ]
    );
    let text = started.lines.text();
    assert!(
        text.contains("the daemon refused 1 event (seq 1 to 1, "),
        "{text}"
    );
    assert!(text.contains("; it is dropped"), "{text}");
}

/// A scan's events refused twice are dropped, and its report, behind them, goes `partial`:
/// the scan can't say it is complete without them. An event pushed meanwhile is sent after it.
#[tokio::test]
async fn a_scans_events_refused_twice_are_dropped_and_its_report_goes_partial() {
    let daemon = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0 | 1) => Reply::Error(400, "invalid_json", None),
        _ => Reply::Default,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let started = configured_manually(&daemon, dir.path()).await;
    started
        .ctx()
        .push_scan(vec![event(1)], report("s-1", 1))
        .await
        .unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/events"))
        .await;
    started.ctx().push_events(vec![event(2)]).await.unwrap();
    advancing(&daemon, &started.clock, |s| {
        s.iter().filter(|s| s.path == "/v1/events").count() == 3
    })
    .await;
    let sent: Vec<Vec<String>> = daemon
        .of("/v1/events")
        .iter()
        .map(Seen::event_ids)
        .collect();
    assert_eq!(
        sent,
        [
            vec!["echo:msg:ops:1"],
            vec!["echo:msg:ops:1"],
            vec!["echo:msg:ops:2"]
        ]
    );
    let reports = daemon.of("/v1/scans");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].body["scans"][0]["scan_id"], "s-1");
    assert_eq!(reports[0].body["scans"][0]["status"], "partial");
}

/// The batch the daemon couldn't read is lost when the outbox is read again (its record
/// damaged on disk), so the next batch is another. That one's first `400 invalid_json` is a
/// first: it is read again and sent again, never dropped after being sent once.
#[tokio::test]
async fn a_first_400_after_the_refused_batch_was_lost_is_handled_as_a_first() {
    let dir = tempfile::tempdir().unwrap();
    let segment = dir.path().join("outbox").join("00000001.seg");
    let daemon = FakeDaemon::start(move |seen, n| match (seen.path.as_str(), n) {
        ("/v1/scans", 0) => {
            // s-1's record is the segment's last: its last byte, in its body, fails its check,
            // and the read again that follows this answer loses it.
            let mut bytes = std::fs::read(&segment).unwrap();
            *bytes.last_mut().unwrap() ^= 0xff;
            std::fs::write(&segment, &bytes).unwrap();
            Reply::Error(400, "invalid_json", None)
        }
        ("/v1/scans", 1) => Reply::Error(400, "invalid_json", None),
        _ => Reply::Default,
    })
    .await;
    let started = configured_manually(&daemon, dir.path()).await;
    started
        .ctx()
        .push_scan(vec![], report("s-1", 0))
        .await
        .unwrap();
    daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/scans"))
        .await;
    started
        .ctx()
        .push_scan(vec![], report("s-2", 0))
        .await
        .unwrap();
    advancing(&daemon, &started.clock, |s| {
        s.iter().filter(|s| s.path == "/v1/scans").count() == 3
    })
    .await;
    assert_eq!(scans_sent(&daemon), [vec!["s-1"], vec!["s-2"], vec!["s-2"]]);
    let text = started.lines.text();
    assert!(
        text.contains("the daemon couldn't read 1 scan (seq 2 to 2, "),
        "{text}"
    );
    assert!(!text.contains("it is dropped"), "{text}");
}

/// An item the outbox accepted and can no longer read is lost: an error line names it, and the
/// bridge says `degraded` until it restarts, since an event outside any scan has no report
/// to go `partial`.
#[tokio::test]
async fn an_item_lost_from_the_outbox_is_named_and_says_degraded() {
    let dir = tempfile::tempdir().unwrap();
    let segment = dir.path().join("outbox").join("00000001.seg");
    let spoil = segment.clone();
    let daemon = FakeDaemon::start(move |seen, n| match (seen.path.as_str(), n) {
        ("/v1/events", 0) => {
            // The record's last byte, in its body: it fails its check, and is lost.
            let mut bytes = std::fs::read(&spoil).unwrap();
            *bytes.last_mut().unwrap() ^= 0xff;
            std::fs::write(&spoil, &bytes).unwrap();
            Reply::Error(503, "unavailable", None)
        }
        _ => Reply::Default,
    })
    .await;
    let started = configured(&daemon, dir.path()).await;
    started.ctx().push_events(vec![event(9)]).await.unwrap();
    daemon
        .wait_for(WITHIN, |s| {
            s.iter()
                .any(|s| s.path == "/v1/status" && s.body["message"] == LOST_ONE)
        })
        .await;
    let said = daemon
        .of("/v1/status")
        .into_iter()
        .find(|s| s.body["message"] == LOST_ONE)
        .unwrap();
    assert_eq!(said.body["state"], "degraded", "{}", said.body);
    assert_eq!(daemon.of("/v1/events").len(), 1);
    let errors = started.lines.at(Level::Error);
    let lost: Vec<&String> = errors
        .iter()
        .filter(|l| l.contains("no longer readable"))
        .collect();
    assert_eq!(lost.len(), 1, "{}", started.lines.text());
    assert!(lost[0].contains("(event)"), "{}", lost[0]);
}

const LOST_ONE: &str =
    "This bridge lost 1 item it had accepted, before sending them; its log names them";
