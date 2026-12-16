//! The storage half of SPEC §21.2 (a scan run) and §21.6 (the laptop slept overnight), told as
//! the BRIEF's day: Dana's PAY-42 question, and a Splunk source with a 40-minute gap at night.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_core::coverage::{Health, Span};
use armageddon_proto::{EventId, ScopeId};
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
fn a_scan_run_with_overlapping_windows() {
    // §21.2. The bridge scans `mentions` and `channel:C0123` every 5 minutes, each window
    // overlapping the last by 5 minutes.
    let b = bridge("slack");
    let scopes = [("mentions", Some(300)), ("channel:C0123", Some(300))];
    let mut store = store_with("slack", &scopes, "09:00");

    // The run before, at 09:55: [09:45, 09:55) found two messages.
    let mut mention = message(1, "mentions", "09:52", "@zzz can you look at PAY-42?");
    mention["kind"] = json!("message.mention");
    let channel = message(2, "channel:C0123", "09:53", "The release is Thursday");
    let got = store
        .ingest_events(
            &b,
            &events([mention.clone(), channel.clone()]),
            now("09:55:02"),
        )
        .unwrap()
        .0;
    assert_eq!(got.accepted, 2);
    store
        .ingest_scans(
            &b,
            &reports([
                report("s-8811", "mentions", "09:45", "09:55", "complete"),
                report("s-8812", "channel:C0123", "09:45", "09:55", "complete"),
            ]),
            now("09:55:04"),
        )
        .unwrap();

    // 1–2. At 10:00 it examines [09:50, 10:00) and finds 3 messages; two came from the overlap.
    let mut dana = message(
        3,
        "mentions",
        "09:58",
        "@zzz is PAY-42 still on for Thursday?",
    );
    dana["kind"] = json!("message.mention");
    dana["actor"] = json!({"id": "U1", "name": "dana"});
    let got = store
        .ingest_events(&b, &events([mention, channel, dana]), now("10:02:40"))
        .unwrap()
        .0;
    assert_eq!((got.accepted, got.duplicates, got.updated), (1, 2, 0));
    assert!(got.rejected.is_empty());

    // 3. Two reports, both complete.
    let got = store
        .ingest_scans(
            &b,
            &reports([
                report("s-8813", "mentions", "09:50", "10:00", "complete"),
                report("s-8814", "channel:C0123", "09:50", "10:00", "complete"),
            ]),
            now("10:02:47"),
        )
        .unwrap();
    assert_eq!(got.response.accepted, 2);

    // Coverage is continuous, nothing came late, and both scopes are fresh.
    for s in ["mentions", "channel:C0123"] {
        let c = store.coverage(&b, &scope(s), None, now("10:03")).unwrap();
        assert_eq!(c.covered, [span("09:45", "10:00")], "{s}");
        assert!(c.gaps.is_empty());
        assert_eq!(c.late, 0);
        assert_eq!(c.health, Health::Fresh);
        assert_eq!(c.complete_until, Some(at("10:00")));
    }
    let response = store.coverage_response(&b).unwrap();
    let mentions = response
        .scopes
        .iter()
        .find(|s| s.scope.as_str() == "mentions")
        .unwrap();
    assert_eq!(
        mentions.last_report.as_ref().unwrap().scan_id.as_str(),
        "s-8813"
    );
    assert_eq!(
        mentions.last_report.as_ref().unwrap().received_at,
        at("10:02:47")
    );
}

/// `HH:MM` on the evening of the 15th or, before noon, the morning of the 16th.
fn night(hm: &str) -> String {
    if hm < "12:00" {
        format!("+{hm}")
    } else {
        hm.to_owned()
    }
}

#[test]
fn the_laptop_slept_overnight_and_the_gap_fills() {
    // §21.6. Slack's channel and a Splunk saved search, each scanned every 5 minutes, both
    // complete up to 18:55, then the laptop sleeps from 19:00 to 08:30.
    let slack = bridge("slack");
    let splunk = bridge("splunk");
    let mut store = store_with("slack", &[("channel:C0123", Some(300))], "08:00");
    store
        .set_hello(
            &splunk,
            &hello(&[("checkout-p95", Some(300))]),
            now("08:00"),
        )
        .unwrap();
    store
        .ingest_scans(
            &slack,
            &reports([report("s-1", "channel:C0123", "18:00", "18:55", "complete")]),
            now("18:55:04"),
        )
        .unwrap();
    store
        .ingest_scans(
            &splunk,
            &reports([report("p-1", "checkout-p95", "18:00", "18:55", "complete")]),
            now("18:55:04"),
        )
        .unwrap();

    // 3. On waking, until the backfill's reports arrive, both are stale since 19:10.
    let wake = now("+08:30");
    let c = store
        .coverage(&slack, &scope("channel:C0123"), None, wake)
        .unwrap();
    assert_eq!(c.health, Health::Stale { since: at("19:10") });
    assert_eq!(c.complete_until, Some(at("18:55")));

    // 2. Each resumes from 18:55, in steps of an hour and a bit, up to now: the step's events
    // first, then its report.
    let steps = [
        ("18:55", "20:00"),
        ("20:00", "22:00"),
        ("22:00", "00:00"),
        ("00:00", "02:10"),
        ("02:10", "02:50"),
        ("02:50", "05:00"),
        ("05:00", "08:30"),
    ];
    let mut n = 100;
    for (i, (from, to)) in steps.iter().enumerate() {
        let (from, to) = (night(from), night(to));
        let pushed = now("+08:31");
        n += 1;
        let overnight = message(n, "channel:C0123", &from, "Overnight in the channel");
        store
            .ingest_events(&slack, &events([overnight]), pushed)
            .unwrap();
        store
            .ingest_scans(
                &slack,
                &reports([report(
                    &format!("s-{n}"),
                    "channel:C0123",
                    &from,
                    &to,
                    "complete",
                )]),
                pushed,
            )
            .unwrap();
        // Splunk's 02:10–02:50 step fails: the search head was down.
        let status = if i == 4 { "failed" } else { "complete" };
        store
            .ingest_scans(
                &splunk,
                &reports([report(
                    &format!("p-{n}"),
                    "checkout-p95",
                    &from,
                    &to,
                    status,
                )]),
                pushed,
            )
            .unwrap();
    }
    // One of the 22:00 step's messages comes after the step's report: it is late.
    let straggler = message(999, "channel:C0123", "23:30", "Sent before midnight");
    store
        .ingest_events(&slack, &events([straggler]), now("+08:32"))
        .unwrap();

    // The gap closes for Slack, and the straggler is counted.
    let night_range = Some(span("19:00", "+08:30"));
    let c = store
        .coverage(&slack, &scope("channel:C0123"), night_range, now("+08:33"))
        .unwrap();
    assert_eq!(c.health, Health::Fresh);
    assert_eq!(c.covered, [span("19:00", "+08:30")]);
    assert!(c.gaps.is_empty());
    assert_eq!(c.complete_until, Some(at("+08:30")));
    assert_eq!(c.late, 1);
    let id = EventId::try_from("slack:msg:C0123:999").unwrap();
    assert!(store.event(&slack, &id).unwrap().unwrap().late);

    // Splunk is fresh again, with a 40-minute gap overnight, as the morning briefing says.
    let c = store
        .coverage(&splunk, &scope("checkout-p95"), night_range, now("+08:33"))
        .unwrap();
    assert_eq!(c.health, Health::Fresh);
    assert_eq!(c.gaps, [span("+02:10", "+02:50")]);
    assert_eq!(
        c.covered,
        [span("19:00", "+02:10"), span("+02:50", "+08:30")]
    );
}
