//! Watched queries with count limits, against the fake Splunk.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{Timestamp, Window};
use common::*;
use serde_json::json;
use splunk_bridge::scan::scan;

const QUIET: &str = "splunk:breach:quiet:1797327900000:5m";
const NOISY: &str = "splunk:breach:noisy:1797328200000:5m";
const QUIET_AGAIN: &str = "splunk:breach:quiet:1797328800000:5m";

fn window_at(from: &str, to: &str) -> Window {
    let at = |s: &str| Timestamp::parse(s).unwrap();
    Window::new(at(from), at(to)).unwrap()
}

fn pairs(form: &[(String, String)]) -> Vec<(&str, &str)> {
    form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

#[tokio::test]
async fn a_bucket_with_fewer_lines_than_the_min_is_a_breach() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(
        scan(&session, "query:quiet", window(), now())
            .await
            .into_scanned(),
    );

    assert_eq!(ids(&events), [QUIET]);
    let breach = find(&events, QUIET);
    assert_eq!(breach["kind"], "query.threshold_breached");
    assert_eq!(breach["scope"], "query:quiet");
    assert_eq!(breach["subject"], "splunk:search:armageddon/quiet");
    assert_eq!(breach["subject_title"], "quiet");
    assert_eq!(breach["occurred_at"], "2026-12-15T09:51:00Z");
    assert_eq!(
        breach["text"],
        "0 lines in the 5 minutes from 2026-12-15 09:45 UTC: fewer than the min of 1"
    );
    assert_eq!(
        breach["fields"],
        json!({
            "value": 0, "threshold": 1, "query": GW_ERRORS, "bucket_minutes": 5,
            "bucket_start": "2026-12-15T09:45:00Z", "bucket_end": "2026-12-15T09:50:00Z"
        })
    );
    let url = breach["url"].as_str().unwrap();
    assert!(
        url.ends_with("&earliest=1797327900&latest=1797328200"),
        "{url}"
    );

    let searches = searches(&world);
    let [form] = searches.as_slice() else {
        panic!("one search: {searches:?}");
    };
    assert_eq!(
        pairs(form),
        [
            (
                "search",
                "search index=app level=ERROR | eval bucket_start=if(isnull(_raw), -1, floor(_time/300)*300) | stats count by bucket_start"
            ),
            ("earliest_time", "1797327600.000"),
            ("latest_time", "1797328500.000"),
            ("exec_mode", "oneshot"),
            ("count", "4"),
            ("f", "bucket_start"),
            ("f", "count"),
        ]
    );
}

#[tokio::test]
async fn a_bucket_with_more_lines_than_the_max_is_a_breach() {
    let world = Shared::default();
    let session = session(&world).await;
    let events = complete(
        scan(&session, "query:noisy", window(), now())
            .await
            .into_scanned(),
    );

    assert_eq!(ids(&events), [NOISY]);
    let breach = find(&events, NOISY);
    assert_eq!(breach["occurred_at"], "2026-12-15T09:56:00Z");
    assert_eq!(
        breach["text"],
        "1 line in the 5 minutes from 2026-12-15 09:50 UTC: more than the max of 0"
    );
    assert_eq!(breach["fields"]["value"], 1);
    assert_eq!(breach["fields"]["threshold"], 0);
}

#[tokio::test]
async fn a_run_of_breached_buckets_is_one_event() {
    let world = Shared::default();
    let session = session(&world).await;
    let run = window_at("2026-12-15T09:56:00Z", "2026-12-15T10:06:00Z");
    let events = complete(
        scan(&session, "query:noisy", run, now())
            .await
            .into_scanned(),
    );
    assert_eq!(ids(&events), [NOISY]);
}

#[tokio::test]
async fn a_run_from_an_earlier_window_gives_no_event() {
    let world = Shared::default();
    let session = session(&world).await;
    let later = window_at("2026-12-15T10:01:00Z", "2026-12-15T10:11:00Z");
    let events = complete(
        scan(&session, "query:noisy", later, now())
            .await
            .into_scanned(),
    );
    assert!(events.is_empty(), "{events:?}");
}

#[tokio::test]
async fn a_breach_after_a_good_bucket_starts_a_new_run() {
    let world = Shared::default();
    let session = session(&world).await;
    let later = window_at("2026-12-15T10:06:00Z", "2026-12-15T10:16:00Z");
    let events = complete(
        scan(&session, "query:quiet", later, now())
            .await
            .into_scanned(),
    );
    assert_eq!(ids(&events), [QUIET_AGAIN]);
}

#[tokio::test]
async fn the_same_window_gives_the_same_breach() {
    let world = Shared::default();
    let session = session(&world).await;
    let first = complete(
        scan(&session, "query:quiet", window(), now())
            .await
            .into_scanned(),
    );
    let again = complete(
        scan(&session, "query:quiet", window(), now())
            .await
            .into_scanned(),
    );
    assert_eq!(first, again);
}

#[tokio::test]
async fn a_window_with_no_settled_bucket_searches_nothing() {
    let world = Shared::default();
    let session = session(&world).await;
    let at = |s: &str| Timestamp::parse(s).unwrap();
    let short = Window::new(at("2026-12-15T09:56:30Z"), at("2026-12-15T09:58:00Z")).unwrap();
    let events = complete(
        scan(&session, "query:noisy", short, now())
            .await
            .into_scanned(),
    );
    assert!(events.is_empty());
    assert!(searches(&world).is_empty());
}

#[tokio::test]
async fn a_count_query_that_makes_a_table_is_partial() {
    let world = Shared::default();
    let session = session(&world).await;
    let scanned = scan(&session, "query:table-count", window(), now()).await;
    match scanned.into_scanned() {
        Scanned::Partial(events, error) => {
            assert!(events.is_empty());
            assert!(error.message.contains("makes a table"), "{}", error.message);
        }
        other => panic!("not partial: {other:?}"),
    }
}

#[tokio::test]
async fn a_splunk_warning_makes_a_count_partial() {
    let world = Shared::default();
    world.lock().unwrap().warning = Some("Search auto-finalized after time limit");
    let session = session(&world).await;
    match scan(&session, "query:quiet", window(), now())
        .await
        .into_scanned()
    {
        Scanned::Partial(events, error) => {
            assert_eq!(ids(&events), [QUIET]);
            assert!(
                error.message.contains("auto-finalized"),
                "{}",
                error.message
            );
        }
        other => panic!("not partial: {other:?}"),
    }
}
