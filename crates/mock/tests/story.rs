//! The mock plays its story at the story's now: the first start's history, then scans on the
//! scenario's intervals, its health, and its settings.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use armageddon_bridge::sdk::{Bridge, Scanned};
use armageddon_bridge::testing::{FakeClock, FakeDaemon};
use armageddon_mock::{Mock, Scenario};
use armageddon_proto::hello::Scope;
use armageddon_proto::{Event, Timestamp, Window};
use common::*;
use serde_json::{Value, json};

fn scan_id(report: &Value) -> &str {
    report["scan_id"].as_str().unwrap()
}

fn history_of<'a>(reports: &'a [Value], scope: &str) -> Vec<&'a Value> {
    reports
        .iter()
        .filter(|r| r["scope"] == scope && scan_id(r).starts_with('h'))
        .collect()
}

/// Slack: 24 h of complete reports per scope, back to back up to 11:23, then the SDK's own
/// scans from there; Dana's mention is the goldens' event.
#[tokio::test]
async fn slack_plays_its_last_24_hours_then_scans_on_its_intervals() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (_played, _clock) = story("slack", &daemon, dir.path()).await;
    let scopes = [
        "channel:C0123",
        "channel:C0456",
        "channel:C0789",
        "dms",
        "mentions",
    ];
    until("the history and a live scan of each scope", || {
        let reports = reports(&daemon);
        reports
            .iter()
            .filter(|r| scan_id(r).starts_with('h'))
            .count()
            == 120
            && scopes.iter().all(|s| {
                reports
                    .iter()
                    .any(|r| r["scope"] == *s && !scan_id(r).starts_with('h'))
            })
    })
    .await;
    let reports = reports(&daemon);
    for scope in scopes {
        let history = history_of(&reports, scope);
        assert_eq!(history.len(), 24, "{scope}");
        assert_eq!(history[0]["window"]["from"], "2026-12-14T11:24:00Z");
        assert_eq!(history[23]["window"]["to"], "2026-12-15T11:23:00Z");
        for pair in history.windows(2) {
            assert_eq!(
                pair[0]["window"]["to"], pair[1]["window"]["from"],
                "{scope}"
            );
        }
        assert!(history.iter().all(|r| r["status"] == "complete"), "{scope}");
        let live = reports
            .iter()
            .find(|r| r["scope"] == scope && !scan_id(r).starts_with('h'))
            .unwrap();
        assert_eq!(window(live), "11:18..11:24", "{scope}");
    }

    let events = events(&daemon);
    for event in &events {
        serde_json::from_value::<Event>(event.clone()).unwrap();
    }
    let strip = |mut event: Value| {
        let object = event.as_object_mut().unwrap();
        object.remove("observed_at");
        object.remove("scan_id");
        event
    };
    let dana = events
        .iter()
        .find(|e| e["id"] == "slack:msg:C0123:1734259200.000100" && e["scope"] == "mentions")
        .unwrap();
    let golden =
        golden("methods/events.search.json")["response"]["result"]["events"][0]["event"].clone();
    assert_eq!(strip(dana.clone()), strip(golden));
}

/// Confluence needs a base URL and a token; a value its schema refuses gets `422` at its
/// path; once both are set it is `ok` with its two scopes, says so in a new hello, and plays
/// its history.
#[tokio::test]
async fn confluence_needs_its_settings_then_watches_its_scopes() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = story("confluence", &daemon, dir.path()).await;
    until("hello", || !hellos(&daemon).is_empty()).await;
    let first = &hellos(&daemon)[0].body;
    assert_eq!(first["state"], "needs_settings");
    assert_eq!(first["message"], "Needs a base URL and a token");
    assert_eq!(first["scopes"], json!([]));

    let (status, refused) = put_settings(
        &played,
        &json!({"base_revision": "r0", "values": {"base_url": 5}}),
    )
    .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(
        refused["error"]["problems"][0]["path"], "base_url",
        "{refused}"
    );

    // A base URL alone isn't enough.
    let (status, _) = put_settings(
        &played,
        &json!({"base_revision": "r0", "values": {"base_url": "https://acme.atlassian.net/wiki"}}),
    )
    .await;
    assert_eq!(status, 200);
    until("a second hello", || hellos(&daemon).len() == 2).await;
    assert_eq!(hellos(&daemon)[1].body["state"], "needs_settings");

    let (status, _) = put_settings(
        &played,
        &json!({
            "base_revision": "r1",
            "values": {"base_url": "https://acme.atlassian.net/wiki"},
            "secrets": {"api_token": "test-secret-value"}
        }),
    )
    .await;
    assert_eq!(status, 200);
    until("a third hello", || hellos(&daemon).len() == 3).await;
    let ok = &hellos(&daemon)[2].body;
    assert_eq!(ok["state"], "ok");
    assert_eq!(ok["account"]["name"], "zzz");
    let scopes: Vec<(&str, &str)> = ok["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["id"].as_str().unwrap(), s["label"].as_str().unwrap()))
        .collect();
    assert_eq!(
        scopes,
        [
            ("comments", "Page comments"),
            ("mentions", "Mentions of @zzz")
        ]
    );
    until("its history", || {
        let reports = reports(&daemon);
        history_of(&reports, "comments").len() == 24 && history_of(&reports, "mentions").len() == 24
    })
    .await;
    let mention: Vec<Value> = events(&daemon)
        .into_iter()
        .filter(|e| e["id"] == "confluence:comment:88213")
        .collect();
    assert_eq!(mention.len(), 2, "in both scopes");
    assert!(!played.lines.text().contains("test-secret-value"));
}

/// The same window scanned twice gives the same ids and texts: nothing in an event depends on
/// when it was scanned but `observed_at` (SPEC §20.2 check 13).
#[tokio::test]
async fn a_window_scanned_again_gives_the_same_ids_and_texts() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let mock = Mock::new(Scenario::named("slack").unwrap());
    let played = play(mock.clone(), &daemon, dir.path(), &clock).await;
    let scope = Scope {
        id: "channel:C0123".parse().unwrap(),
        label: "#team-payments".into(),
        kind: "channel".into(),
        interval_seconds: Some(60),
    };
    let window = Window::new(
        Timestamp::parse("2026-12-15T09:00:00Z").unwrap(),
        Timestamp::parse("2026-12-15T10:30:00Z").unwrap(),
    )
    .unwrap();
    let scanned = || async {
        let Scanned::Complete(events) = mock.scan(&scope, window, played.running.ctx()).await
        else {
            panic!("not complete");
        };
        events
            .into_iter()
            .map(|e| {
                let mut e = serde_json::to_value(e).unwrap();
                e.as_object_mut().unwrap().remove("observed_at");
                e
            })
            .collect::<Vec<_>>()
    };
    let first = scanned().await;
    clock.advance(Duration::from_secs(600));
    assert_eq!(scanned().await, first);
    let ids: Vec<&str> = first.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "slack:msg:C0123:1734259000.000050",
            "slack:msg:C0123:1734259200.000100"
        ]
    );
}

/// A small scenario with a scope whose history has a gap and a failed span, and a live rule
/// with a health `until`, as GitLab's and Splunk's have.
const RULES: &str = r##"
now = "2026-12-15T11:24:00Z"
history = "12h"
[bridge]
name = "rules"
version = "1.0.0"
system = "gitlab"
account = { id = "U0ZZZ", name = "zzz" }
event_kinds = ["change.updated"]
[settings]
schema = { type = "object" }
[health]
message = "Rate-limited"
until = "11:40"
[[action]]
kind = "test.echo"
label = "Echo"
[[scope]]
id = "project:pay/api"
label = "pay/api"
kind = "project"
every = "5m"
history = [
    { until = "02:10" },
    { gap_until = "02:50" },
    { until = "07:10" },
    { until = "07:55", status = "failed", error = "upstream_error: GitLab answered 502" },
    { until = "10:35" },
]
live = { from = "10:35", until = "11:40", status = "partial", error = "rate_limited: Rate-limited until 11:40" }
[[event]]
id = "gitlab:mr:pay/api!123:update:1"
kind = "change.updated"
in = ["project:pay/api"]
at = "07:30"
subject = "gitlab:mr:pay/api!123"
text = "New commits"
[[event]]
id = "gitlab:mr:pay/api!123:update:2"
kind = "change.updated"
in = ["project:pay/api"]
at = "11:00"
subject = "gitlab:mr:pay/api!123"
text = "New commits again"
"##;

/// The history sends nothing for a gap, and a failed span as `failed`, with no events.
#[tokio::test]
async fn a_gap_sends_nothing_and_a_failed_span_is_failed() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let mock = Mock::new(Scenario::parse(RULES).unwrap());
    let _played = play(mock, &daemon, dir.path(), &clock).await;
    until("the history", || {
        reports(&daemon)
            .iter()
            .any(|r| r["window"]["to"] == "2026-12-15T10:35:00Z")
    })
    .await;
    let reports = reports(&daemon);
    let history: Vec<(String, &str)> = history_of(&reports, "project:pay/api")
        .into_iter()
        .map(|r| (window(r), r["status"].as_str().unwrap()))
        .collect();
    let touches_gap = history
        .iter()
        .any(|(w, _)| w.as_str() > "02:09" && w.as_str() < "02:50" && !w.starts_with("23"));
    assert!(!touches_gap, "{history:?}");
    assert!(
        history.contains(&("02:50..03:50".to_owned(), "complete")),
        "{history:?}"
    );
    assert!(
        history.contains(&("07:10..07:55".to_owned(), "failed")),
        "{history:?}"
    );
    assert!(
        history.contains(&("01:24..02:10".to_owned(), "complete")),
        "{history:?}"
    );
    // The event in the failed span isn't sent with it.
    let failed = history_of(&reports, "project:pay/api")
        .into_iter()
        .find(|r| window(r) == "07:10..07:55")
        .unwrap();
    assert_eq!(failed["events"], 0);
    assert_eq!(failed["error"]["code"], "upstream_error");
}

/// While the live rule holds, scans are `partial` with its error and the bridge is degraded
/// until 11:40; after it, a scan is `complete` and hello says `ok`.
#[tokio::test]
async fn a_live_rule_and_a_degraded_until_end_when_they_say() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let mock = Mock::new(Scenario::parse(RULES).unwrap());
    let _played = play(mock, &daemon, dir.path(), &clock).await;
    until("a live scan", || {
        reports(&daemon)
            .iter()
            .any(|r| !scan_id(r).starts_with('h'))
    })
    .await;
    let hello = &hellos(&daemon)[0].body;
    assert_eq!(
        (&hello["state"], &hello["message"]),
        (&json!("degraded"), &json!("Rate-limited"))
    );
    let status = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/status"))
        .await
        .into_iter()
        .find(|s| s.path == "/v1/status")
        .unwrap();
    assert_eq!(status.body["until"], "2026-12-15T11:40:00Z");
    let live = reports(&daemon)
        .into_iter()
        .find(|r| !scan_id(r).starts_with('h'))
        .unwrap();
    assert_eq!(live["status"], "partial");
    assert_eq!(live["error"]["code"], "rate_limited");
    assert_eq!(
        window(&live),
        "10:30..11:24",
        "from where the history ended"
    );

    // Past 11:40.
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        clock.advance(Duration::from_secs(300));
    }
    until("a complete live scan and an ok hello", || {
        reports(&daemon)
            .iter()
            .any(|r| !scan_id(r).starts_with('h') && r["status"] == "complete")
            && hellos(&daemon).iter().any(|h| h.body["state"] == "ok")
    })
    .await;
}
