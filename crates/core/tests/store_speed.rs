//! How fast the store is, measured and printed, never asserted (machines differ). Run with
//! `cargo test --release -p armageddon-core --test store_speed -- --ignored --nocapture`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Instant;

use armageddon_core::store::{SearchQuery, Store};
use armageddon_proto::ScopeId;
use common::*;
use serde_json::{Value, json};

const WORDS: &[&str] = &[
    "release",
    "deploy",
    "checkout",
    "latency",
    "review",
    "ticket",
    "pipeline",
    "merge",
    "alert",
    "payments",
    "rollout",
    "incident",
    "customer",
    "staging",
    "database",
    "migration",
    "thread",
    "question",
    "approve",
    "blocked",
    "tomorrow",
    "meeting",
    "build",
    "failed",
    "green",
    "error",
    "timeout",
    "queue",
    "worker",
    "cache",
    "config",
    "secret",
    "token",
    "branch",
    "commit",
];

/// A message of about 30 words, deterministic in `n`. One in a hundred has "zebra".
fn chatty(n: u32, scope: &str) -> Value {
    let mut x = u64::from(n)
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1);
    let mut text = Vec::new();
    for _ in 0..30 {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        text.push(WORDS[(x >> 33) as usize % WORDS.len()]);
    }
    if n.is_multiple_of(100) {
        text.push("zebra");
    }
    let minute = n / 60 % 1440;
    let mut v = message(
        n,
        scope,
        &format!("{:02}:{:02}:{:02}", minute / 60, minute % 60, n % 60),
        &text.join(" "),
    );
    v["title"] = json!(format!("Thread {}", n % 997));
    v["actor"] = json!({"id": format!("U{}", n % 50), "name": format!("person{}", n % 50)});
    v
}

fn time<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let out = f();
    println!("{what}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    out
}

#[test]
#[ignore = "a measurement: run it by name, in release"]
fn speed() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("speed.db")).unwrap();
    let b = bridge("slack");
    store
        .set_hello(
            &b,
            &hello(&[("c", Some(300)), ("busy", Some(300))]),
            now("00:00"),
        )
        .unwrap();

    let batches: Vec<_> = (0..20u32)
        .map(|i| events((i * 500..(i + 1) * 500).map(|n| chatty(n, "c"))))
        .collect();
    time("10,000 new events, 20 batches of 500", || {
        for batch in &batches {
            assert_eq!(
                store
                    .ingest_events(&b, batch, now("12:00"))
                    .unwrap()
                    .0
                    .accepted,
                500
            );
        }
    });
    time("the same 10,000 again, all duplicates", || {
        for batch in &batches {
            assert_eq!(
                store
                    .ingest_events(&b, batch, now("12:01"))
                    .unwrap()
                    .0
                    .duplicates,
                500
            );
        }
    });

    for i in 20..200u32 {
        let batch = events((i * 500..(i + 1) * 500).map(|n| chatty(n, "c")));
        store.ingest_events(&b, &batch, now("12:02")).unwrap();
    }
    let size = std::fs::metadata(dir.path().join("speed.db"))
        .unwrap()
        .len()
        + std::fs::metadata(dir.path().join("speed.db-wal"))
            .map(|m| m.len())
            .unwrap_or(0);
    println!(
        "100,000 events: {:.0} MiB on disk with the WAL",
        size as f64 / 1048576.0
    );

    for text in [
        "zebra",
        "checkout latency",
        "release",
        "person7 rollout",
        "nothinglikethis",
    ] {
        let found = time(&format!("FTS over 100,000: {text:?}"), || {
            store.search(&SearchQuery::new(text)).unwrap()
        });
        println!("  {} found (limit 50)", found.len());
    }

    // A scope with 100,000 five-minute reports: a year of scans.
    let busy = ScopeId::try_from("busy").unwrap();
    for chunk in 0..1000u32 {
        let reports: Vec<_> = (0..100u32)
            .map(|i| {
                let n = chunk * 100 + i;
                let from = jiff::Timestamp::from_second(1_700_000_000 + i64::from(n) * 300).unwrap();
                let to = jiff::Timestamp::from_second(1_700_000_000 + i64::from(n + 1) * 300).unwrap();
                item(json!({
                    "scan_id": format!("r{n}"), "scope": "busy",
                    "window": {"from": from.to_string(), "to": to.to_string()},
                    "status": if n % 7 == 0 { "partial" } else { "complete" },
                    "error": if n % 7 == 0 { json!({"code": "rate_limited", "message": "x"}) } else { Value::Null },
                    "events": 1, "started_at": to.to_string(), "finished_at": to.to_string()
                }))
            })
            .collect();
        store.ingest_scans(&b, &reports, now("12:03")).unwrap();
    }
    let c = time("coverage of a scope with 100,000 reports", || {
        store.coverage(&b, &busy, None, now("12:04")).unwrap()
    });
    println!(
        "  {} covered intervals, {} gaps",
        c.covered.len(),
        c.gaps.len()
    );
    let batch = events((300_000..300_500u32).map(|n| chatty(n, "busy")));
    time(
        "500 new events into that scope (lateness reads its coverage)",
        || store.ingest_events(&b, &batch, now("12:05")).unwrap().0,
    );
    time("GET /v1/coverage for the bridge", || {
        store.coverage_response(&b).unwrap()
    });
}
