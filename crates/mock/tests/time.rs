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

/// Started at 15:00 on another day, the story's 11:24 is 15:00: Dana's 09:21 is 12:57, and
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
    assert_eq!(event["occurred_at"], "2027-01-10T12:57:00Z");
    until("the history", || history_ids(&daemon).len() == 120).await;
    let last = reports(&daemon)
        .into_iter()
        .rfind(|r| r["scan_id"] == "h0-24")
        .unwrap();
    assert_eq!(last["window"]["to"], "2027-01-10T14:59:00Z");
    let begun = story_in(dir.path()).unwrap().unwrap();
    assert_eq!(begun.started_at, at("2027-01-10T15:00:00Z"));
    assert_eq!(begun.scenario.as_deref(), Some("slack"));
}

/// Given its now (`--now`), the story's history is at its own times however long the start
/// takes: the clock has run 2 s past 11:24 by the time the world first opens, as on a loaded
/// machine, and Dana is still 09:21:00 to the second.
#[tokio::test]
async fn a_story_given_its_now_keeps_its_times_through_a_slow_start() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    clock.advance(Duration::from_secs(2));
    let _played = play(
        Mock::new(Scenario::named("slack").unwrap()).story_at(now()),
        &daemon,
        dir.path(),
        &clock,
    )
    .await;
    until("the history", || history_ids(&daemon).len() == 120).await;
    assert_eq!(
        dana(&daemon).unwrap()["occurred_at"],
        "2026-12-15T09:21:00Z"
    );
    let last = reports(&daemon)
        .into_iter()
        .rfind(|r| r["scan_id"] == "h0-24")
        .unwrap();
    assert_eq!(last["window"]["to"], "2026-12-15T11:23:00Z");
    assert_eq!(story_in(dir.path()).unwrap().unwrap().started_at, now());
}

/// A restart later keeps the first start's shift and what the actions did, and sends no
/// history again.
#[tokio::test]
async fn a_restart_carries_on_the_story() {
    let dir = tempfile::tempdir().unwrap();
    let first = FakeDaemon::accepting().await;
    let (played, _clock) = story("slack", &first, dir.path()).await;
    until("the history", || history_ids(&first).len() == 120).await;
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

    // The first reports wait for a retry, so they come together, as under load.
    let second = FakeDaemon::start(|seen, n| match (seen.path.as_str(), n) {
        ("/v1/scans", 0) => Reply::Error(503, "unavailable", None),
        _ => Reply::Default,
    })
    .await;
    let clock = FakeClock::manual_at(at("2026-12-15T13:00:00Z"));
    let played = play(
        Mock::new(Scenario::named("slack").unwrap()),
        &second,
        dir.path(),
        &clock,
    )
    .await;
    until("the first reports refused", || {
        !second.of("/v1/scans").is_empty()
    })
    .await;
    // The scans meanwhile wait in the outbox; the retry's backoff is on the manual clock.
    tokio::time::sleep(Duration::from_millis(500)).await;
    clock.advance(Duration::from_secs(2));
    // Every scope the hello declares: reports that come together pass over any count short
    // of all of them.
    until("a scan of each scope", || {
        let scanned: std::collections::BTreeSet<String> = reports(&second)
            .iter()
            .map(|r| r["scope"].to_string())
            .collect();
        let declared: std::collections::BTreeSet<String> = hellos(&second)
            .last()
            .and_then(|h| h.body["scopes"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|s| s["id"].to_string())
            .collect();
        !declared.is_empty() && scanned == declared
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
    assert_eq!(story_in(dir.path()).unwrap().unwrap().started_at, now());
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
        ids.len() == 120
    })
    .await;
    let ids = history_ids(&second);
    assert!(
        ids.len() > 120,
        "the first run's queued reports came too: {}",
        ids.len()
    );
    let dana_at: Vec<Value> = events(&second)
        .into_iter()
        .filter(|e| e["id"] == DANA)
        .map(|e| e["occurred_at"].clone())
        .collect();
    assert!(
        dana_at.iter().all(|t| t == "2026-12-15T09:21:00Z"),
        "{dana_at:?}"
    );
}

/// A state folder keeps the story it began with: another scenario there is refused, and says
/// whose story it is, rather than push one story's events as another's.
#[tokio::test]
async fn another_scenario_on_a_folder_with_a_story_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let first = FakeDaemon::accepting().await;
    let (played, _clock) = story("slack", &first, dir.path()).await;
    until("slack's history", || history_ids(&first).len() == 120).await;
    played.running.stop(Duration::from_millis(500)).await;

    let second = FakeDaemon::accepting().await;
    let (_played, _clock) = story("jira", &second, dir.path()).await;
    until("hello", || !hellos(&second).is_empty()).await;
    let hello = &hellos(&second)[0].body;
    assert_eq!(hello["state"], "error", "{hello}");
    let said = hello["message"].as_str().unwrap();
    assert!(
        said.contains("this state folder has the story of slack"),
        "{said}"
    );
    assert!(history_ids(&second).is_empty());
}

/// The mock's folders are for the person's account alone, as the SDK's are.
#[tokio::test]
async fn the_mocks_folders_are_its_accounts_alone() {
    use std::os::unix::fs::PermissionsExt;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (_played, _clock) = story("slack", &daemon, dir.path()).await;
    until("the history", || history_ids(&daemon).len() == 120).await;
    armageddon_mock::queue(
        dir.path(),
        "message.reply",
        &armageddon_mock::Outcome::Succeeded,
    )
    .unwrap();
    let mode = |path: &str| {
        std::fs::metadata(dir.path().join(path))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    for folder in ["mock", "mock/next", "mock/next/message.reply"] {
        assert_eq!(mode(folder), 0o700, "{folder}");
    }
    assert_eq!(mode("mock/world.json"), 0o600);
}

/// Started on another day, every time of the story moves by as much: Splunk's spans and gaps
/// are the coverage golden's, moved, and GitLab's `until` is 11:40 moved.
#[tokio::test]
async fn on_another_day_the_timelines_and_untils_move_together() {
    let start = at("2027-03-02T09:00:00Z");
    let shift = start.as_jiff().duration_since(now().as_jiff());
    let moved = |t: &str| {
        armageddon_proto::Timestamp::from(at(t).as_jiff().checked_add(shift).unwrap()).to_string()
    };

    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(start);
    let mock = Mock::new(Scenario::named("splunk").unwrap());
    let _played = play(mock, &daemon, dir.path(), &clock).await;
    let golden = golden("methods/coverage.json")["response"]["result"]["scopes"].clone();
    until("the history", || {
        golden.as_array().unwrap().iter().all(|s| {
            let id = s["scope"].as_str().unwrap();
            timeline(&reports(&daemon), id)
                .0
                .last()
                .map(|l| l.1.clone())
                == Some(moved("2026-12-15T11:23:00Z"))
        })
    })
    .await;
    for scope in golden.as_array().unwrap() {
        let id = scope["scope"].as_str().unwrap();
        let (spans, gaps) = timeline(&reports(&daemon), id);
        let want: Vec<Span> = scope["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                let at = |f: &str| moved(t[f].as_str().unwrap());
                (
                    at("from"),
                    at("to"),
                    t["status"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(spans, want, "{id}");
        let want_gaps: Vec<(String, String)> = scope["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["from"] != "2026-12-15T11:23:00Z")
            .map(|g| {
                (
                    moved(g["from"].as_str().unwrap()),
                    moved(g["to"].as_str().unwrap()),
                )
            })
            .collect();
        assert_eq!(gaps, want_gaps, "{id}");
    }

    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(start);
    let mock = Mock::new(Scenario::named("gitlab").unwrap());
    let _played = play(mock, &daemon, dir.path(), &clock).await;
    let status = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/status"))
        .await
        .into_iter()
        .find(|s| s.path == "/v1/status")
        .unwrap();
    assert_eq!(status.body["until"], moved("2026-12-15T11:40:00Z"));
}
