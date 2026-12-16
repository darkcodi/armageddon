//! SPEC §21.2, a scan run: each scope's window overlaps the last run's by 5 minutes, so of the 3
//! messages found, 2 came from the overlap. The daemon answers `accepted: 1, duplicates: 2`,
//! each event is stored once, and each scope's coverage is the union of its complete windows.
//!
//! The test plays the bridge, so it sees the daemon's answers. Where it differs from SPEC's
//! words: the times are the hour before now (coverage looks back from the daemon's now), and the
//! scopes are `dms` and `mentions`.

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use crate::harness::{E2e, Played, time};

fn at(t: Timestamp) -> String {
    t.to_string()
}

fn message(n: u32, occurred: Timestamp, scan: &str) -> Value {
    json!({"id": format!("slack:msg:D1:{n}.0"), "kind": "message.dm",
           "occurred_at": at(occurred), "scope": "dms",
           "subject": format!("slack:msg:D1:{n}.0"), "text": format!("message {n}"),
           "scan_id": scan})
}

fn report(scan: &str, scope: &str, from: Timestamp, to: Timestamp, events: u32) -> Value {
    json!({"scan_id": scan, "scope": scope, "window": {"from": at(from), "to": at(to)},
           "status": "complete", "events": events,
           "started_at": at(to), "finished_at": at(to)})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_run_whose_windows_overlap_the_last() {
    let mut e2e = E2e::start().await;
    let mut api = e2e.api().await;
    let played = Played::start();
    let token = e2e.played(&mut api, "played", &played).await;
    let min = SignedDuration::from_mins;
    // "10:00", on the minute, half an hour ago.
    let now = Timestamp::now();
    let ten =
        Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap() - min(30);

    // The last run: [09:45, 09:55), 3 messages, 2 of them in what the next run sees again.
    let first = [
        message(1, ten - min(14), "s-1-dms"),
        message(2, ten - min(9), "s-1-dms"),
        message(3, ten - min(7), "s-1-dms"),
    ];
    let (status, body) = e2e
        .push(&token, "/v1/events", &json!({"events": first}))
        .await;
    assert_eq!((status, &body["accepted"]), (200, &json!(3)), "{body}");
    let reports = [
        report("s-1-dms", "dms", ten - min(15), ten - min(5), 3),
        report("s-1-mentions", "mentions", ten - min(15), ten - min(5), 0),
    ];
    let (status, body) = e2e
        .push(&token, "/v1/scans", &json!({"scans": reports}))
        .await;
    assert_eq!((status, &body["accepted"]), (200, &json!(2)), "{body}");

    // This run: [09:50, 10:00). It finds 3 messages; 2 came from the overlap.
    let second = [
        message(2, ten - min(9), "s-2-dms"),
        message(3, ten - min(7), "s-2-dms"),
        message(4, ten - min(2), "s-2-dms"),
    ];
    let (status, body) = e2e
        .push(&token, "/v1/events", &json!({"events": second}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["accepted"], &body["duplicates"]),
        (&json!(1), &json!(2)),
        "{body}"
    );
    let reports = [
        report("s-2-dms", "dms", ten - min(10), ten, 3),
        report("s-2-mentions", "mentions", ten - min(10), ten, 0),
    ];
    let (status, body) = e2e
        .push(&token, "/v1/scans", &json!({"scans": reports}))
        .await;
    assert_eq!((status, &body["accepted"]), (200, &json!(2)), "{body}");

    // Each event once.
    let found = api
        .ok(
            "events.search",
            json!({"text": "", "bridge": "played", "limit": 1000}),
        )
        .await;
    let mut ids: Vec<&str> = found["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event"]["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "slack:msg:D1:1.0",
            "slack:msg:D1:2.0",
            "slack:msg:D1:3.0",
            "slack:msg:D1:4.0"
        ]
    );

    // Each scope: complete from 09:45 to 10:00, with no gap between, whichever the run.
    let coverage = api.ok("coverage", json!({"bridge": "played"})).await;
    let scopes = coverage["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 2, "{coverage}");
    for scope in scopes {
        assert_eq!(time(&scope["complete_until"]), Some(ten), "{scope}");
        let (from, to) = (ten - min(15), ten);
        for gap in scope["gaps"].as_array().unwrap() {
            let (gap_from, gap_to) = (time(&gap["from"]).unwrap(), time(&gap["to"]).unwrap());
            assert!(
                gap_to <= from || gap_from >= to,
                "a gap inside the union: {gap} in {scope}"
            );
        }
        let complete: Vec<(Timestamp, Timestamp)> = scope["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["status"] == "complete")
            .map(|s| (time(&s["from"]).unwrap(), time(&s["to"]).unwrap()))
            .collect();
        let first = complete.iter().map(|s| s.0).min();
        let last = complete.iter().map(|s| s.1).max();
        assert_eq!((first, last), (Some(from), Some(to)), "{scope}");
        let mut covered = from;
        let mut sorted = complete.clone();
        sorted.sort();
        for (s_from, s_to) in sorted {
            assert!(s_from <= covered, "a hole before {s_from} in {scope}");
            covered = covered.max(s_to);
        }
        assert_eq!(covered, to, "{scope}");
    }
    e2e.stop().await;
}
