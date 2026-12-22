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
