//! Scan reports in (SPEC §8.3, §11.1, §11.2) and coverage out (§8.6, §11.3).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_core::coverage::{Health, Span};
use armageddon_core::store::Store;
use armageddon_proto::{ScanStatus, ScopeId};
use common::*;
use serde_json::json;

fn scope(id: &str) -> ScopeId {
    ScopeId::try_from(id).unwrap()
}

fn span(from: &str, to: &str) -> Span {
    Span {
        from: at(from),
        to: at(to),
    }
}

#[test]
fn a_window_more_than_5_minutes_ahead_is_clamped_to_now() {
    let b = bridge("slack");
    let mut store = store_with("slack", &[("a", None), ("b", None), ("c", None)], "11:00");
    let got = store
        .ingest_scans(
            &b,
            &reports([
                // Exactly 5 minutes ahead: kept.
                report("s1", "a", "11:50", "12:05", "complete"),
                // A nanosecond more: clamped.
                report("s2", "b", "11:50", "12:05:00.000000001", "complete"),
                // Starting after now too: from comes back to now, and the window is empty.
                report("s3", "c", "12:03", "12:10", "complete"),
            ]),
            now("12:00"),
        )
        .unwrap();
    assert_eq!(got.response.accepted, 3);
    assert_eq!(got.clamped, [1, 2]);
    let covered = |s: &str| store.coverage(&b, &scope(s), None, now("12:00")).unwrap();
    assert_eq!(covered("a").complete_until, Some(at("12:05")));
    assert_eq!(covered("b").complete_until, Some(at("12:00")));
    assert_eq!(covered("b").covered, [span("11:50", "12:00")]);
    // An empty window covers nothing, but it is still a complete report ending at now.
    assert_eq!(covered("c").complete_until, Some(at("12:00")));
    assert!(covered("c").covered.is_empty());
    let response = store.coverage_response(&b).unwrap();
    let until: Vec<_> = response.scopes.iter().map(|s| s.complete_until).collect();
    assert_eq!(
        until,
        [Some(at("12:05")), Some(at("12:00")), Some(at("12:00"))]
    );
}

#[test]
fn a_duplicate_scan_id_is_accepted_and_the_first_copy_wins() {
    let b = bridge("slack");
    let mut store = store_with("slack", &[("a", None)], "09:00");
    let first = report("s1", "a", "10:00", "10:10", "complete");
    let second = report("s1", "a", "10:00", "10:50", "complete");
    let got = store
        .ingest_scans(&b, &reports([first, second.clone()]), now("10:10"))
        .unwrap();
    assert_eq!(got.response.accepted, 2);
    let got = store
        .ingest_scans(&b, &reports([second]), now("10:50"))
        .unwrap();
    assert_eq!(got.response.accepted, 1);
    let coverage = store.coverage(&b, &scope("a"), None, now("10:50")).unwrap();
    assert_eq!(coverage.covered, [span("10:00", "10:10")]);
    assert_eq!(coverage.last_report.unwrap().received_at, at("10:10"));
}

#[test]
fn bad_reports_are_rejected_by_index() {
    let b = bridge("slack");
    let mut store = store_with("slack", &[("a", None)], "09:00");
    let mut no_error = report("s3", "a", "10:00", "10:10", "partial");
    no_error.as_object_mut().unwrap().remove("error");
    let mut backwards = report("s4", "a", "10:00", "10:10", "complete");
    backwards["window"] = json!({"from": "2026-12-15T10:10:00Z", "to": "2026-12-15T10:00:00Z"});
    let got = store
        .ingest_scans(
            &b,
            &reports([
                report("s1", "a", "10:00", "10:10", "complete"),
                report("s2", "undeclared", "10:00", "10:10", "complete"),
                no_error,
                backwards,
            ]),
            now("10:10"),
        )
        .unwrap();
    assert_eq!(got.response.accepted, 1);
    let rejected: Vec<(u32, Option<&str>)> = got
        .response
        .rejected
        .iter()
        .map(|r| (r.index, r.error.field.as_deref()))
        .collect();
    assert_eq!(
        rejected,
        [(1, Some("scope")), (2, Some("error")), (3, Some("window"))]
    );

    // No hello: no scope is declared, so every report is rejected.
    let mut bare = Store::open_in_memory().unwrap();
    let got = bare
        .ingest_scans(
            &b,
            &reports([report("s1", "a", "10:00", "10:10", "complete")]),
            now("10:10"),
        )
        .unwrap();
    assert_eq!((got.response.accepted, got.response.rejected.len()), (0, 1));
}

#[test]
fn complete_until_is_the_largest_to_even_when_a_backfill_arrives_last() {
    let b = bridge("slack");
    let mut store = store_with("slack", &[("a", Some(300))], "09:00");
    for (id, from, to) in [("s1", "10:00", "10:10"), ("s2", "08:00", "09:00")] {
        store
            .ingest_scans(
                &b,
                &reports([report(id, "a", from, to, "complete")]),
                now("10:10"),
            )
            .unwrap();
    }
    store
        .ingest_scans(
            &b,
            &reports([report("s3", "a", "10:10", "10:20", "failed")]),
            now("10:20"),
        )
        .unwrap();
    let response = store.coverage_response(&b).unwrap();
    assert_eq!(response.scopes.len(), 1);
    assert_eq!(response.scopes[0].complete_until, Some(at("10:10")));
    let last = response.scopes[0].last_report.as_ref().unwrap();
    assert_eq!(
        (last.scan_id.as_str(), last.status),
        ("s3", ScanStatus::Failed)
    );

    let coverage = store.coverage(&b, &scope("a"), None, now("10:20")).unwrap();
    assert_eq!(coverage.complete_until, Some(at("10:10")));
    assert_eq!(
        coverage.covered,
        [span("08:00", "09:00"), span("10:00", "10:10")]
    );
    assert_eq!(coverage.gaps, [span("09:00", "10:00")]);
    let ranged = store
        .coverage(&b, &scope("a"), Some(span("08:30", "10:30")), now("10:20"))
        .unwrap();
    assert_eq!(
        ranged.covered,
        [span("08:30", "09:00"), span("10:00", "10:10")]
    );
    // Fresh until 10:25: the stretch after 10:10 is no gap yet (SPEC §11.3).
    assert_eq!(ranged.gaps, [span("09:00", "10:00")]);
    let stale = store
        .coverage(&b, &scope("a"), Some(span("08:30", "10:30")), now("10:26"))
        .unwrap();
    assert_eq!(stale.gaps, [span("09:00", "10:00"), span("10:10", "10:30")]);
}

#[test]
fn health_through_the_store_stale_broken_and_never_stale() {
    let b = bridge("slack");
    let first = [("a", Some(300)), ("never", None), ("quiet", Some(300))];
    let mut store = store_with("slack", &first, "09:00");
    let health = |store: &Store, s: &str, t: &str| {
        store.coverage(&b, &scope(s), None, now(t)).unwrap().health
    };
    // No complete report: counted from the hello at 09:00.
    assert_eq!(health(&store, "a", "09:15"), Health::Fresh);
    assert_eq!(
        health(&store, "a", "09:15:00.000000001"),
        Health::Stale { since: at("09:15") }
    );
    assert_eq!(health(&store, "never", "+23:00"), Health::Fresh);

    store
        .ingest_scans(
            &b,
            &reports([report("s1", "a", "09:10", "09:20", "complete")]),
            now("09:20"),
        )
        .unwrap();
    assert_eq!(health(&store, "a", "09:35"), Health::Fresh);
    for (n, t) in [("f1", "09:25"), ("f2", "09:30"), ("f3", "09:35")] {
        store
            .ingest_scans(&b, &reports([report(n, "a", "09:20", t, "failed")]), now(t))
            .unwrap();
    }
    assert_eq!(health(&store, "a", "09:35"), Health::Broken);

    // A later hello keeps the time the scope was first declared.
    store
        .set_hello(
            &b,
            &hello(&[("a", Some(300)), ("new", Some(300)), ("quiet", Some(300))]),
            now("10:00"),
        )
        .unwrap();
    assert_eq!(
        health(&store, "quiet", "10:00"),
        Health::Stale { since: at("09:15") },
        "declared at 09:00, not again at 10:00"
    );
    assert_eq!(
        health(&store, "never", "10:00"),
        Health::Fresh,
        "an undeclared scope has no interval"
    );
    assert_eq!(
        health(&store, "new", "10:16"),
        Health::Stale { since: at("10:15") }
    );
    let all: Vec<String> = store
        .coverage_all(&b, now("10:16"))
        .unwrap()
        .into_iter()
        .map(|c| c.scope.as_str().to_owned())
        .collect();
    assert_eq!(all, ["a", "new", "quiet"]);
}
