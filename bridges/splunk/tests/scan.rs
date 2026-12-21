//! Scans, against a fake Splunk with a few log lines.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::ErrorCode;
use common::*;
use serde_json::json;
use splunk_bridge::client::LINE_FIELDS;
use splunk_bridge::scan::scan;

const GW: &str = "query:gw-errors";
const NEWEST: &str = "splunk:event:app~8~4E1F:8:977@1797328770500";
const MIDDLE: &str = "splunk:event:app~8~4E1F:8:31@1797328500123";
const OLDEST: &str = "splunk:event:app~7~4E1F:7:2001@1797328330000";

fn partial(scanned: Scanned) -> (Vec<String>, ErrorCode, String) {
    match scanned {
        Scanned::Partial(events, error) => (ids(&events), error.code, error.message),
        other => panic!("not partial: {other:?}"),
    }
}

fn failed(scanned: Scanned) -> (ErrorCode, String) {
    match scanned {
        Scanned::Failed(error) => (error.code, error.message),
        other => panic!("not failed: {other:?}"),
    }
}

#[tokio::test]
async fn a_watched_query_reports_each_log_line_in_the_window() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(scan(&session, GW, window(), now()).await.into_scanned());

    assert_eq!(ids(&events), [NEWEST, MIDDLE, OLDEST]);
    let line = find(&events, MIDDLE);
    assert_eq!(line["kind"], "query.result");
    assert_eq!(line["scope"], GW);
    assert_eq!(line["subject"], "splunk:search:armageddon/gw-errors");
    assert_eq!(line["subject_title"], "gw-errors");
    assert_eq!(line["occurred_at"], "2026-12-15T09:55:00.123Z");
    assert_eq!(
        line["text"],
        "{\"level\":\"ERROR\",\"msg\":\"withdrawal stuck\",\"source\":\"gw/src/withdrawals.rs:130\"}"
    );
    assert_eq!(line["text_format"], "plain");
    assert_eq!(line["location"], json!({"label": "app"}));
    assert_eq!(
        line["fields"],
        json!({
            "query": GW_ERRORS, "index": "app", "host": "gw-2",
            "source": ["/var/log/gw.log", "gw/src/withdrawals.rs:130"],
            "sourcetype": "gw:json"
        })
    );
    let url = line["url"].as_str().unwrap();
    let expected = "http://127.0.0.1/app/search/search?q=search+index%3Dapp+level%3DERROR&earliest=1797328500&latest=1797328501";
    assert_eq!(url, expected);
    assert!(line.get("actor").is_none());
    assert_ne!(line["truncated"], true);

    let searches = searches(&world);
    let [form] = searches.as_slice() else {
        panic!("one search: {searches:?}");
    };
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut expected = vec![
        ("search", "search index=app level=ERROR"),
        ("earliest_time", "1797328200.000"),
        ("latest_time", "1797328800.000"),
        ("exec_mode", "oneshot"),
        ("count", "51"),
    ];
    expected.extend(LINE_FIELDS.iter().map(|f| ("f", *f)));
    assert_eq!(pairs, expected);
    assert_eq!(
        calls(&world),
        ["POST /services/search/jobs?output_mode=json"]
    );
}

#[tokio::test]
async fn a_second_scan_gives_the_same_events() {
    let world = Shared::default();
    let session = session(&world).await;
    let first = complete(scan(&session, GW, window(), now()).await.into_scanned());
    let second = complete(scan(&session, GW, window(), now()).await.into_scanned());
    let json = |events: &[armageddon_proto::Event]| events.iter().map(json_of).collect::<Vec<_>>();
    assert_eq!(json(&first), json(&second));
}

#[tokio::test]
async fn more_lines_than_the_limit_make_the_scan_partial() {
    let world = Shared::default();
    let session = session(&world).await;
    let (ids, code, message) = partial(
        scan(&session, "query:few", window(), now())
            .await
            .into_scanned(),
    );
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().all(|id| id != OLDEST), "{ids:?}");
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(message, "more than 2 lines in the window");
    let count = searches(&world)[0]
        .iter()
        .find(|(k, _)| k == "count")
        .map(|(_, v)| v.clone());
    assert_eq!(count.as_deref(), Some("3"));
}

#[tokio::test]
async fn a_warning_from_splunk_makes_the_scan_partial_and_keeps_the_lines() {
    let world = Shared::default();
    world.lock().unwrap().warning = Some("Search auto-finalized after time limit (30 seconds).");
    let session = session(&world).await;
    let (ids, _, message) = partial(scan(&session, GW, window(), now()).await.into_scanned());
    assert_eq!(ids, [NEWEST, MIDDLE, OLDEST]);
    assert_eq!(
        message,
        "Splunk says: Search auto-finalized after time limit (30 seconds)."
    );
}

#[tokio::test]
async fn a_query_that_makes_a_table_is_partial_and_empty() {
    let world = Shared::default();
    let session = session(&world).await;
    let (ids, _, message) = partial(
        scan(&session, "query:counts", window(), now())
            .await
            .into_scanned(),
    );
    assert!(ids.is_empty());
    assert_eq!(
        message,
        "2 rows are not log lines: a watched query must not make a table"
    );
}

#[tokio::test]
async fn a_search_splunk_refuses_fails_with_splunks_words() {
    let world = Shared::default();
    let session = session(&world).await;
    let (code, message) = failed(
        scan(&session, "query:broken", window(), now())
            .await
            .into_scanned(),
    );
    assert_eq!(code, ErrorCode::UpstreamError);
    assert!(
        message.starts_with("Splunk refused the search: Error in 'rex' command"),
        "{message}"
    );
    assert!(message.chars().count() <= 200, "{message}");
}

#[tokio::test]
async fn a_refused_token_or_a_rate_limit_fails_the_scan() {
    for (status, code) in [
        (401, ErrorCode::Unauthorized),
        (429, ErrorCode::RateLimited),
        (503, ErrorCode::UpstreamError),
    ] {
        let world = Shared::default();
        world.lock().unwrap().fail = Some(("/services/search/jobs", status));
        let session = session(&world).await;
        let (got, _) = failed(scan(&session, GW, window(), now()).await.into_scanned());
        assert_eq!(got, code, "HTTP {status}");
    }
}

#[tokio::test]
async fn an_unknown_scope_is_partial_and_empty() {
    let world = Shared::default();
    let session = session(&world).await;
    let (ids, _, message) = partial(
        scan(&session, "query:gone", window(), now())
            .await
            .into_scanned(),
    );
    assert!(ids.is_empty());
    assert_eq!(message, "query:gone is not a scope of this bridge");
    assert!(calls(&world).is_empty());
}

#[tokio::test]
async fn the_sdk_pushes_the_lines_before_the_complete_report() {
    let started = start().await;
    let seen = started.daemon.seen();
    let reports = reports(&seen);
    let [(at, report)] = reports.as_slice() else {
        panic!("one report: {reports:?}");
    };
    assert_eq!(report["scope"], GW);
    assert_eq!(report["status"], "complete", "{report}");
    assert_eq!(report["window"]["from"], "2026-12-15T09:58:00Z");
    assert_eq!(report["window"]["to"], "2026-12-15T10:00:00Z");
    assert_eq!(report["events"], 1);
    let pushed: Vec<(usize, String)> = seen
        .iter()
        .enumerate()
        .filter(|(_, s)| s.path == "/v1/events")
        .flat_map(|(i, s)| {
            let events = s.body["events"].as_array().cloned().unwrap_or_default();
            events
                .into_iter()
                .map(move |e| (i, e["id"].as_str().unwrap().to_owned()))
        })
        .collect();
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert!(pushed[0].0 < *at, "the line came after its report");
    assert_eq!(pushed[0].1, NEWEST);
}

#[tokio::test]
async fn rate_limit_sets_degraded_until_retry_after_and_recovers_on_next_scan() {
    let started = start().await;
    {
        let mut world = started.world.lock().unwrap();
        world.fail = Some(("/services/search/jobs", 429));
        world.retry_after = Some("120");
    }

    started.clock.advance(Duration::from_secs(120));
    started
        .daemon
        .wait_for(WITHIN, |seen| {
            reports(seen).len() >= 2
                && seen
                    .iter()
                    .any(|s| s.path == "/v1/status" && s.body["state"] == "degraded")
        })
        .await;
    let statuses = started.daemon.of("/v1/status");
    let degraded = statuses
        .iter()
        .find(|s| s.body["state"] == "degraded")
        .unwrap();
    assert_eq!(degraded.body["message"], "Rate-limited by Splunk");
    assert_eq!(degraded.body["until"], "2026-12-15T10:04:00Z");

    {
        let mut world = started.world.lock().unwrap();
        world.fail = None;
        world.retry_after = None;
    }

    started.clock.advance(Duration::from_secs(120));
    started
        .daemon
        .wait_for(WITHIN, |seen| {
            seen.iter()
                .any(|s| s.path == "/v1/status" && s.body["state"] == "ok")
        })
        .await;
    let statuses = started.daemon.of("/v1/status");
    let ok = statuses.last().unwrap();
    assert_eq!(ok.body["state"], "ok");
    assert!(ok.body.get("until").is_none(), "{}", ok.body);
}

fn pushed_ids(seen: &[armageddon_bridge::testing::Seen]) -> Vec<String> {
    seen.iter()
        .filter(|s| s.path == "/v1/events")
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap_or_default())
        .map(|e| e["id"].as_str().unwrap().to_owned())
        .collect()
}

/// After a `partial` scan caused by exceeding `max_lines`, the SDK shrinks the retry window in
/// half instead of widening it, so the scan completes and delivers the missed older lines.
#[tokio::test]
async fn a_partial_max_lines_scan_shrinks_and_delivers_all_lines() {
    let started = start_with(json!({
        "queries": [{"name": "few", "query": GW_ERRORS, "max_lines": 2}],
        "interval_minutes": 10
    }))
    .await;

    // Initial window 09:50..10:00 has 3 error lines (> max_lines 2) -> partial, missing OLDEST.
    let initial = reports(&started.daemon.seen());
    assert_eq!(initial.len(), 1, "{initial:?}");
    assert_eq!(initial[0].1["status"], "partial");
    assert_eq!(initial[0].1["window"]["from"], "2026-12-15T09:50:00Z");
    assert_eq!(initial[0].1["window"]["to"], "2026-12-15T10:00:00Z");
    assert!(!pushed_ids(&started.daemon.seen()).contains(&OLDEST.to_owned()));

    // Next tick at 10:10 shrinks to 5-min sub-windows (09:50..09:55, 09:55..10:00) and catches
    // up to 10:10, completing every window and delivering OLDEST too.
    started.clock.advance(Duration::from_secs(600));
    let seen = started
        .daemon
        .wait_for(WITHIN, |seen| {
            reports(seen).iter().any(|(_, r)| {
                r["status"] == "complete" && r["window"]["to"] == "2026-12-15T10:10:00Z"
            })
        })
        .await;

    let summary: Vec<(String, String, String)> = reports(&seen)
        .into_iter()
        .map(|(_, r)| {
            (
                r["window"]["from"]
                    .as_str()
                    .unwrap()
                    .get(11..19)
                    .unwrap()
                    .to_owned(),
                r["window"]["to"]
                    .as_str()
                    .unwrap()
                    .get(11..19)
                    .unwrap()
                    .to_owned(),
                r["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("09:50:00".into(), "10:00:00".into(), "partial".into()),
            ("09:50:00".into(), "09:55:00".into(), "complete".into()),
            ("09:55:00".into(), "10:00:00".into(), "complete".into()),
            ("10:00:00".into(), "10:10:00".into(), "complete".into()),
        ]
    );
    let ids = pushed_ids(&seen);
    for expected in [OLDEST, MIDDLE, NEWEST] {
        assert!(
            ids.iter().any(|id| id == expected),
            "missing {expected}: {ids:?}"
        );
    }
}

/// A burst of > `max_lines` inside a window narrower than the SDK's 5-minute `scan_overlap` still
/// shrinks, advances past the burst without getting stuck in the overlap, and catches up.
#[tokio::test]
async fn a_burst_narrower_than_scan_overlap_shrinks_and_catches_up() {
    let started = start_with(json!({
        "queries": [{"name": "few", "query": GW_ERRORS, "max_lines": 2}],
        "interval_minutes": 2
    }))
    .await;

    // Initial scan 09:58..10:00 has only NEWEST (1 <= 2) -> complete.
    assert_eq!(reports(&started.daemon.seen())[0].1["status"], "complete");

    // Inject 3 error lines across 10:00..10:02 (all within 2 min, narrower than 5-min overlap).
    {
        let mut world = started.world.lock().unwrap();
        world
            .extra_lines
            .push(error_line("2026-12-15T10:00:20Z", "burst-1", "8:1001"));
        world
            .extra_lines
            .push(error_line("2026-12-15T10:01:10Z", "burst-2", "8:1002"));
        world
            .extra_lines
            .push(error_line("2026-12-15T10:01:40Z", "burst-3", "8:1003"));
    }

    // 10:02: 09:58..10:02 has 4 lines (> 2) -> partial -> shrinks to 2 min.
    started.clock.advance(Duration::from_secs(120));
    started
        .daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 2)
        .await;
    assert_eq!(reports(&started.daemon.seen())[1].1["status"], "partial");

    // 10:04: 09:58..10:00 complete, then 10:00..10:02 has 3 lines (> 2) -> partial -> shrinks to 1 min.
    started.clock.advance(Duration::from_secs(120));
    started
        .daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 4)
        .await;
    assert_eq!(reports(&started.daemon.seen())[3].1["status"], "partial");

    // 10:06: 1-min windows complete (10:00..10:01, 10:01..10:02) and catch all the way up to 10:06.
    started.clock.advance(Duration::from_secs(120));
    let seen = started
        .daemon
        .wait_for(WITHIN, |seen| {
            reports(seen).iter().any(|(_, r)| {
                r["status"] == "complete" && r["window"]["to"] == "2026-12-15T10:06:00Z"
            })
        })
        .await;

    let ids = pushed_ids(&seen);
    for expected in [
        NEWEST,
        "splunk:event:app~8~4E1F:8:1001@1797328820000",
        "splunk:event:app~8~4E1F:8:1002@1797328870000",
        "splunk:event:app~8~4E1F:8:1003@1797328900000",
    ] {
        assert!(
            ids.iter().any(|id| id == expected),
            "missing {expected}: {ids:?}"
        );
    }
}
