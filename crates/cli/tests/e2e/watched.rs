//! BRIEF §10's Splunk as the person sees it once it has been watched 15 minutes: fresh while the
//! daemon gives its scopes their 3 intervals (SPEC §11.3), then stale, with what no scan covers
//! up to now a gap of its own. On a test clock moved past 3 × 5 minutes from its hello; the
//! mock reports on real time, its scans partial from 10:59 for good, so nothing it sends
//! after makes it fresh again.

use std::sync::Arc;

use armageddond::timer::ManualTimer;
use serde_json::json;

use crate::harness::{E2e, armctl_out, history_played, masked_line, time};

/// The p95 line of `armctl coverage`.
fn p95(plain: &str) -> &str {
    plain
        .lines()
        .find(|l| l.starts_with("splunk       saved:checkout-p95"))
        .unwrap_or_else(|| panic!("{plain}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn splunk_watched_fifteen_minutes_is_stale() {
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let mut e2e = E2e::start_on(timer.clone()).await;
    let mut api = e2e.api().await;
    e2e.url_mock(&mut api, "splunk", "splunk").await;
    let hello = e2e
        .until("coverage", "splunk's history played", async |api| {
            if !history_played(api, "splunk").await {
                return None;
            }
            let b = api.ok("bridges.get", json!({"id": "splunk"})).await;
            (b["coverage"]["fresh"] == 2).then(|| time(&b["hello"]["at"]))?
        })
        .await;
    let socket = e2e.socket();
    let plain = armctl_out(&socket, &["coverage"]);
    assert!(
        masked_line(p95(&plain)).starts_with(
            "splunk       saved:checkout-p95       fresh   complete until <t>  gaps <t>–<t>"
        ),
        "{plain}"
    );

    // Watched 15 minutes and a second: both scopes stale.
    let moved = hello + jiff::SignedDuration::from_secs(15 * 60 + 1);
    timer.set(moved);
    e2e.until("bridges", "splunk stale", async |api| {
        let b = api.ok("bridges.get", json!({"id": "splunk"})).await;
        (b["coverage"]["stale"] == 2).then_some(())
    })
    .await;
    let plain = armctl_out(&socket, &["bridges"]);
    let (line, _) = plain.trim_end().split_once("  last heard ").expect(&plain);
    assert_eq!(
        line,
        format!(
            "{:<20} {:<15} Splunk  (0 fresh, 2 stale, 0 broken)",
            "splunk", "ok"
        )
    );

    let plain = armctl_out(&socket, &["coverage"]);
    let line = p95(&plain);
    assert!(
        masked_line(line).starts_with(
            "splunk       saved:checkout-p95       stale   complete until <t>  gaps <t>–<t>, <t>–<t>"
        ),
        "{line}"
    );
    // Stale, what no window covers up to now is a gap: the stretch after its last partial scan.
    let end: jiff::Timestamp = line.rsplit_once('–').unwrap().1.parse().unwrap();
    let short = moved.duration_since(end);
    assert!(
        short >= jiff::SignedDuration::ZERO && short < jiff::SignedDuration::from_secs(1),
        "its own gap, to now ({moved}), to the second: {line}"
    );
    e2e.stop().await;
}
