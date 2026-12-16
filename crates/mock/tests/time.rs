//! The story moves with the clock it first starts on, and a restart carries on from the state
//! folder: the same shift, the same world, and the history played once.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use armageddon_bridge::sdk::Options;
use armageddon_bridge::testing::{FakeClock, FakeDaemon, Reply};
use armageddon_mock::{Mock, Scenario, story_in};
use armageddon_proto::Timestamp;
use common::*;
use serde_json::{Value, json};

const DANA: &str = "slack:msg:C0123:1734259200.000100";

fn at(t: &str) -> Timestamp {
    Timestamp::parse(t).unwrap()
}

fn dana(daemon: &FakeDaemon) -> Option<Value> {
    events(daemon).into_iter().find(|e| e["id"] == DANA)
}

fn history_ids(daemon: &FakeDaemon) -> Vec<String> {
    reports(daemon)
        .iter()
        .filter_map(|r| r["scan_id"].as_str())
        .filter(|id| id.starts_with('h'))
        .map(str::to_owned)
        .collect()
}

/// Started at 15:00 on another day, the story's 11:24 is 15:00: Dana's 10:00 is 13:36, and
/// its id is the source's, unmoved.
#[tokio::test]
async fn on_another_clock_the_story_moves_with_it() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(at("2027-01-10T15:00:00Z"));
    let _played = play(
        Mock::new(Scenario::named("slack").unwrap()),
        &daemon,
        dir.path(),
        &clock,
    )
    .await;
    until("Dana's mention", || dana(&daemon).is_some()).await;
    let event = dana(&daemon).unwrap();
    assert_eq!(event["occurred_at"], "2027-01-10T13:36:00Z");
    until("the history", || history_ids(&daemon).len() == 96).await;
    let last = reports(&daemon)
        .into_iter()
        .rfind(|r| r["scan_id"] == "h0-24")
        .unwrap();
    assert_eq!(last["window"]["to"], "2027-01-10T14:59:00Z");
    assert_eq!(
        story_in(dir.path()).unwrap(),
        Some(at("2027-01-10T15:00:00Z"))
    );
}

/// A restart later keeps the first start's shift and what the actions did, and sends no
/// history again.
#[tokio::test]
async fn a_restart_carries_on_the_story() {
    let dir = tempfile::tempdir().unwrap();
    let first = FakeDaemon::accepting().await;
    let (played, _clock) = story("slack", &first, dir.path()).await;
    until("the history", || history_ids(&first).len() == 96).await;
    act(
        &played,
        1,
        "message.reply",
        json!({"in": DANA, "text": "On it"}),
        json!({}),
    )
    .await;
    outcome(&first, 1).await;
    played.running.stop(Duration::from_secs(5)).await;

    let second = FakeDaemon::accepting().await;
    let clock = FakeClock::manual_at(at("2026-12-15T13:00:00Z"));
    let played = play(
        Mock::new(Scenario::named("slack").unwrap()),
        &second,
        dir.path(),
        &clock,
    )
    .await;
    until("a scan of each scope", || {
        let scanned: std::collections::BTreeSet<String> = reports(&second)
            .iter()
            .map(|r| r["scope"].as_str().unwrap().to_owned())
            .collect();
        scanned.len() == 4
    })
    .await;
    assert!(
        history_ids(&second).is_empty(),
        "{:?}",
        history_ids(&second)
    );
    // The SDK scans on from where the first run's reports ended; what it finds is at the
    // first start's times, and the reply is there.
    until("the reply in a scan", || {
        events(&second).iter().any(|e| e["text"] == "On it")
    })
    .await;
    let reply = events(&second)
        .into_iter()
        .find(|e| e["text"] == "On it")
        .unwrap();
    assert_eq!(reply["occurred_at"], "2026-12-15T11:24:00Z");
    drop(played);
    assert_eq!(story_in(dir.path()).unwrap(), Some(now()));
}

/// The history is marked played only once it is all in the outbox: one that didn't fit plays
/// again at the next start, under the same scan ids, so the daemon takes the repeats as
/// duplicates.
#[tokio::test]
async fn a_history_that_didnt_fit_plays_again_with_the_same_ids() {
    let dir = tempfile::tempdir().unwrap();
    // Nothing leaves the outbox, and it holds a few reports.
    let first = FakeDaemon::start(|seen, _| match seen.path.as_str() {
        "/v1/scans" | "/v1/events" => Reply::Error(503, "unavailable", None),
        _ => Reply::Default,
    })
    .await;
    let small = Options {
        outbox_cap: 16 * 1024,
        ..Options::default()
    };
    let clock = FakeClock::manual_at(now());
    let mock = Mock::new(Scenario::named("slack").unwrap()).options(small);
    let played = play(mock, &first, dir.path(), &clock).await;
    until("a full outbox", || {
        played.lines.text().contains("plays at the next start")
    })
    .await;
    played.running.stop(Duration::from_millis(200)).await;

    let second = FakeDaemon::accepting().await;
    let clock = FakeClock::manual_at(at("2026-12-15T11:30:00Z"));
    let _played = play(
        Mock::new(Scenario::named("slack").unwrap()),
        &second,
        dir.path(),
        &clock,
    )
    .await;
    until("the whole history", || {
        let mut ids = history_ids(&second);
        ids.sort();
        ids.dedup();
        ids.len() == 96
    })
    .await;
    let ids = history_ids(&second);
    assert!(
        ids.len() > 96,
        "the first run's queued reports came too: {}",
        ids.len()
    );
    let dana_at: Vec<Value> = events(&second)
        .into_iter()
        .filter(|e| e["id"] == DANA)
        .map(|e| e["occurred_at"].clone())
        .collect();
    assert!(
        dana_at.iter().all(|t| t == "2026-12-15T10:00:00Z"),
        "{dana_at:?}"
    );
}
