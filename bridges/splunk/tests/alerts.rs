//! An owner's fired alerts, against the fake Splunk.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Timestamp, Window};
use common::*;
use serde_json::json;
use splunk_bridge::scan::scan;

const SCOPE: &str = "owner:tf-api-custody-alerting";

fn fired_id(at: &str, alert: &str) -> String {
    format!("splunk:fired:search/{alert}:{}", sid(at, CUSTODY))
}

fn partial(scanned: Scanned) -> (Vec<String>, ErrorCode, String) {
    match scanned {
        Scanned::Partial(events, error) => (ids(&events), error.code, error.message),
        other => panic!("not partial: {other:?}"),
    }
}

fn fired_calls(world: &Shared) -> Vec<String> {
    calls(world)
        .into_iter()
        .filter(|c| c.contains("/fired_alerts/"))
        .collect()
}

#[tokio::test]
async fn an_owners_scan_reports_the_alerts_it_owns_that_fired_in_the_window() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(scan(&session, SCOPE, window(), now()).await.into_scanned());

    let silence = fired_id("2026-12-15T09:55:30Z", "custody%20gw%20silence");
    let errors = fired_id("2026-12-15T09:59:10Z", "custody-gw-errors");
    assert_eq!(ids(&events), [errors.clone(), silence.clone()]);

    let fired = find(&events, &silence);
    let job = sid("2026-12-15T09:55:30Z", CUSTODY);
    assert_eq!(fired["kind"], "alert.fired");
    assert_eq!(fired["scope"], SCOPE);
    assert_eq!(
        fired["subject"],
        "splunk:search:search/custody%20gw%20silence"
    );
    assert_eq!(fired["subject_title"], "custody gw silence");
    assert_eq!(fired["occurred_at"], "2026-12-15T09:55:30Z");
    assert_eq!(fired["text"], "Alert custody gw silence fired");
    assert_eq!(fired["location"], json!({"label": "search"}));
    assert_eq!(
        fired["fields"],
        json!({
            "severity": "high", "alert_name": "custody gw silence", "app": "search",
            "owner": CUSTODY, "sid": job
        })
    );
    assert_eq!(
        fired["url"],
        format!("http://127.0.0.1/app/search/search?sid={job}")
    );
    assert_eq!(find(&events, &errors)["fields"]["severity"], "medium");

    assert_eq!(
        fired_calls(&world),
        [
            "GET /servicesNS/-/-/alerts/fired_alerts/-?count=100&offset=0&sort_key=trigger_time&sort_dir=desc&output_mode=json"
        ]
    );
}

#[tokio::test]
async fn more_fired_alerts_than_five_pages_is_partial() {
    let world = Shared::default();
    world.lock().unwrap().fired_many = Some(600);
    let session = session(&world).await;
    let (events, code, message) =
        partial(scan(&session, SCOPE, window(), now()).await.into_scanned());
    assert_eq!(events.len(), 500);
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(message, "more than 500 fired alerts since the window");
    assert_eq!(fired_calls(&world).len(), 5);
}

#[tokio::test]
async fn a_window_older_than_splunk_keeps_alerts_is_partial() {
    let world = Shared::default();
    let session = session(&world).await;
    let at = |s: &str| Timestamp::parse(s).unwrap();
    let old = Window::new(at("2026-12-13T10:00:00Z"), at("2026-12-15T10:00:00Z")).unwrap();
    let (events, _, message) = partial(scan(&session, SCOPE, old, now()).await.into_scanned());
    assert_eq!(events.len(), 3);
    assert_eq!(
        message,
        "the window starts before the oldest fired alert Splunk keeps"
    );
}

#[tokio::test]
async fn a_short_backfill_window_from_three_days_ago_is_partial() {
    let world = Shared::default();
    let session = session(&world).await;
    let at = |s: &str| Timestamp::parse(s).unwrap();
    let backfill = Window::new(at("2026-12-12T08:00:00Z"), at("2026-12-12T10:00:00Z")).unwrap();
    let (events, code, message) =
        partial(scan(&session, SCOPE, backfill, now()).await.into_scanned());
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(
        message,
        "the window starts before the oldest fired alert Splunk keeps"
    );
}

#[tokio::test]
async fn a_recent_two_hour_window_ending_at_now_is_complete() {
    let world = Shared::default();
    let session = session(&world).await;
    let at = |s: &str| Timestamp::parse(s).unwrap();
    let recent = Window::new(at("2026-12-15T08:00:00Z"), now()).unwrap();
    let events = complete(scan(&session, SCOPE, recent, now()).await.into_scanned());
    assert_eq!(events.len(), 3);
}

#[tokio::test]
async fn a_refused_token_fails_the_alerts_scan() {
    let world = Shared::default();
    world.lock().unwrap().fail = Some(("/fired_alerts/", 401));
    let session = session(&world).await;
    match scan(&session, SCOPE, window(), now()).await.into_scanned() {
        Scanned::Failed(error) => assert_eq!(error.code, ErrorCode::Unauthorized),
        other => panic!("not failed: {other:?}"),
    }
}

#[tokio::test]
async fn an_alert_owner_is_a_scope_the_sdk_scans() {
    let started = start_with(json!({"alert_owners": [CUSTODY]})).await;
    let hellos = started.daemon.of("/v1/hello");
    let scopes = hellos.last().unwrap().body["scopes"].clone();
    assert_eq!(
        scopes,
        json!([{
            "id": SCOPE, "label": "Alerts of tf-api-custody-alerting",
            "kind": "alerts", "interval_seconds": 120
        }])
    );
    let seen = started.daemon.seen();
    let reports = reports(&seen);
    let [(_, report)] = reports.as_slice() else {
        panic!("one report: {reports:?}");
    };
    assert_eq!(report["scope"], SCOPE);
    assert_eq!(report["status"], "complete", "{report}");
    assert_eq!(report["events"], 1);
}
