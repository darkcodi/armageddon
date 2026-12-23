use super::*;

fn win(from: Time, to: Time) -> Window {
    Window { from, to }
}

fn fixture(at: Time) -> Connection {
    let mut c = Connection {
        source: Source::Slack,
        scopes: vec!["C1".into()],
        enabled: true,
        interval: 1,
        ..Default::default()
    };
    c.prepare_scans(at, false);
    c
}

fn report(window: Window, at: Time, result: &str) -> Coverage {
    Coverage {
        scope: "C1".into(),
        window: Some(window),
        at,
        partial: result == "partial",
        error: (!result.is_empty()).then(|| result.to_owned()),
        ..Default::default()
    }
}

#[test]
fn coverage_and_gaps_partition_the_range_even_with_out_of_order_windows() {
    for left in 0..6 {
        for right in 0..6 {
            let mut watch = fixture(8).watches.remove("C1").unwrap();
            let ranges = [win(5, 8), win(1, 2), win(left, right), win(5, 7)];
            for w in ranges {
                watch.cover(w);
            }
            assert!(watch.covered.windows(2).all(|ws| ws[0].to < ws[1].from));
            for to in 0..10 {
                let gaps = watch.gaps(to);
                for t in 0..10 {
                    let covered = ranges.iter().any(|w| w.contains(t));
                    assert_eq!(watch.covered.iter().any(|w| w.contains(t)), covered);
                    assert_eq!(gaps.iter().any(|w| w.contains(t)), t < to && !covered);
                }
            }
        }
    }
}

#[test]
fn partial_halves_from_exact_start_failure_waits_and_failed_growth_slows_probes() {
    let mut w = fixture(60).watches.remove("C1").unwrap();
    w.record(&report(win(0, 120), 120, "partial"), 1);
    assert_eq!(w.window(120), win(0, 60));
    assert_eq!(w.next_due, 120);
    w.record(&report(win(0, 60), 120, "failed"), 1);
    assert_eq!(w.next_due, 180);
    assert_eq!(w.window(180), win(0, 60));
    assert!(w.covered.is_empty());
    for start in [0, 60] {
        let window = w.window(600);
        assert_eq!(window, win(start, start + 60));
        w.record(&report(window, 600, ""), 1);
    }
    assert_eq!(w.window(600), win(120, 240));
    w.record(&report(win(120, 240), 600, "partial"), 1);
    for start in [120, 180, 240, 300] {
        let window = w.window(600);
        assert_eq!(window, win(start, start + 60));
        w.record(&report(window, 600, ""), 1);
    }
    assert_eq!(w.window(600), win(360, 480));
    w.record(&report(win(360, 480), 600, ""), 1);
    assert_eq!(w.grow_after, 2);
}

#[test]
fn one_second_saturation_is_not_a_busy_loop_or_a_checkpoint() {
    let mut w = fixture(3).watches.remove("C1").unwrap();
    w.record(&report(win(0, 3), 3, "partial"), 1);
    assert_eq!(w.window(3), win(0, 1));
    w.record(&report(win(0, 1), 3, "partial"), 1);
    assert_eq!(w.next_due, 63);
    assert_eq!(w.window(63), win(0, 1));
    assert!(w.covered.is_empty());
    w.record(&report(win(0, 1), 63, ""), 1);
    assert_eq!(w.window(63), win(1, 2));
}

#[test]
fn narrowed_overlap_walks_forward_without_moving_a_checkpoint_back() {
    let mut w = fixture(100).watches.remove("C1").unwrap();
    w.record(&report(win(0, 100), 100, ""), 1);
    assert_eq!(w.window(120), win(40, 120));
    w.record(&report(win(40, 120), 120, "partial"), 1);
    w.record(&report(win(40, 80), 120, ""), 1);
    assert_eq!(w.covered, [win(0, 100)]);
    assert_eq!(w.window(120), win(80, 120));
    w.record(&report(win(80, 120), 120, ""), 1);
    assert_eq!(w.covered, [win(0, 120)]);
    assert_eq!(w.window(180), win(80, 160));
    assert!(!w.incomplete());
}

#[test]
fn only_explicit_resume_moves_the_history_cutoff() {
    let mut c = fixture(DAY);
    let mut d = Delivery {
        scope: "C1".into(),
        at: DAY + 1,
        ..Default::default()
    };
    c.prepare_scans(2 * DAY, false);
    assert!(!c.is_history(&d));
    assert_eq!(c.scan_windows(2 * DAY)[0].1.from, DAY - 60);
    c.prepare_scans(2 * DAY, true);
    assert!(c.is_history(&d));
    assert_eq!(c.scan_windows(2 * DAY)[0].1.from, 2 * DAY - 60);
    d.at = 2 * DAY;
    assert!(!c.is_history(&d));

    c.record_scans(
        vec![report(win(2 * DAY - 60, 2 * DAY), 2 * DAY, "")],
        2 * DAY,
    );
    // Paused for a day: the gap is caught up and sorted like normal intake.
    c.prepare_scans(3 * DAY, true);
    assert!(!c.is_history(&d));
    assert_eq!(c.scan_windows(3 * DAY)[0].1.from, 2 * DAY - 60);
    d.at = 2 * DAY - 1;
    assert!(c.is_history(&d));
}

#[test]
fn resume_sorts_everything_from_the_paused_gap_however_long() {
    let mut c = fixture(DAY);
    c.record_scans(vec![report(win(DAY - 60, DAY), DAY, "")], DAY);
    let night = |at| Delivery {
        scope: "C1".into(),
        at,
        ..Default::default()
    };
    // Paused in the evening, resumed ten hours later.
    let morning = DAY + 10 * 3600;
    c.prepare_scans(morning, true);
    assert!(!c.is_history(&night(DAY + 3600)));
    assert!(c.is_history(&night(DAY - 1)));
    // Paused again for three weeks: all of it is still sorted.
    let later = morning + 21 * DAY;
    c.prepare_scans(later, true);
    assert!(!c.is_history(&night(DAY + 3600)));
    assert!(!c.is_history(&night(later - 1)));
    assert!(c.is_history(&night(DAY - 1)));
    assert_eq!(c.watches["C1"].health(1, later + 180), Health::Fresh);
}

#[test]
fn outage_beyond_24_hours_survives_restart_and_backfills_only_due_watches() {
    let mut c = fixture(DAY);
    c.record_scans(vec![report(win(0, DAY), DAY, "")], DAY);
    c.scopes.push("C2".into());
    c.prepare_scans(4 * DAY, false);
    let windows = c.scan_windows(4 * DAY);
    assert!(windows.contains(&("C1", win(DAY - 60, 2 * DAY - 60))));
    assert!(windows.contains(&("C2", win(4 * DAY - 60, 4 * DAY))));
    c.record_scans(
        vec![
            report(win(DAY - 60, 2 * DAY - 60), 4 * DAY, ""),
            Coverage {
                scope: "C2".into(),
                ..report(win(4 * DAY - 60, 4 * DAY), 4 * DAY, "")
            },
        ],
        4 * DAY,
    );
    assert_eq!(c.coverage.len(), 2);
    let mut c: Connection = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
    c.prepare_scans(4 * DAY, false);
    for (start, end) in [
        (2 * DAY - 60, 3 * DAY - 60),
        (3 * DAY - 60, 4 * DAY - 60),
        (4 * DAY - 60, 4 * DAY),
    ] {
        assert_eq!(c.scan_windows(4 * DAY), [("C1", win(start, end))]);
        c.record_scans(vec![report(win(start, end), 4 * DAY, "")], 4 * DAY);
    }
    assert!(!c.scan_due(4 * DAY));
    assert_eq!(c.watches["C1"].covered, [win(0, 4 * DAY)]);
}

#[test]
fn old_profile_resumes_the_last_success_and_fills_known_interior_gaps_first() {
    let mut c: Connection = serde_json::from_value(serde_json::json!({
        "source":"Slack", "enabled":true, "interval":1, "scopes":["C1"],
        "coverage":[
            {"scope":"C1","at":DAY,"count":2,"error":null},
            {"scope":"C1","at":3*DAY,"count":1,"error":null},
            {"scope":"C1","at":3*DAY+30,"count":0,"error":"failed"}
        ]
    }))
    .unwrap();
    c.prepare_scans(3 * DAY + 60, false);
    let w = c.watches.get_mut("C1").unwrap();
    assert_eq!(w.window(3 * DAY + 60), win(DAY - 60, 2 * DAY - 60));
    w.record(&report(win(DAY - 60, 2 * DAY - 60), 3 * DAY + 60, ""), 1);
    assert_eq!(w.window(3 * DAY + 60), win(2 * DAY - 60, 2 * DAY));
    w.record(&report(win(2 * DAY - 60, 2 * DAY), 3 * DAY + 60, ""), 1);
    assert_eq!(w.window(3 * DAY + 60), win(3 * DAY, 3 * DAY + 60));
    assert_eq!(w.covered, [win(DAY - 60, 3 * DAY)]);
}

#[test]
fn health_counts_only_hard_failures_and_resume_grants_a_new_grace_period() {
    let mut c = fixture(200);
    let w = c.watches.get_mut("C1").unwrap();
    assert_eq!(w.health(1, 380), Health::Fresh);
    assert_eq!(w.health(1, 381), Health::Stale);
    for at in [400, 460, 520] {
        w.record(&report(win(0, 200), at, "failed"), 1);
    }
    assert_eq!(w.health(1, 520), Health::Broken);
    w.record(&report(win(0, 200), 580, "partial"), 1);
    assert_eq!(w.health(1, 580), Health::Stale);
    c.prepare_scans(600, true);
    assert_eq!(c.watches["C1"].health(1, 780), Health::Fresh);
    c.prepare_scans(781, false);
    assert_eq!(c.watches["C1"].health(1, 781), Health::Stale);
    c.record_scans(vec![report(win(0, 781), 781, "")], 781);
    assert_eq!(c.watches["C1"].health(1, 781), Health::Fresh);
}

#[test]
fn deferred_watches_remain_due_even_on_a_forced_scan() {
    let mut c = fixture(300);
    c.scopes.push("C2".into());
    c.prepare_scans(300, false);
    c.record_scans(
        vec![
            report(win(0, 300), 300, ""),
            Coverage {
                scope: "C2".into(),
                ..report(win(0, 300), 300, "")
            },
        ],
        300,
    );
    assert!(!c.scan_due(320));
    c.last_scan = 0;
    let (_, window) = c.scan_windows(320)[0];
    c.record_scans(vec![report(window, 320, "")], 320);
    assert_eq!(c.scan_windows(320), [("C2", win(240, 320))]);
}

fn wire_fixture(scopes: &[(&str, u32)], at: Time) -> Connection {
    let hello: armageddon_proto::Hello = serde_json::from_value(serde_json::json!({
        "protocol": "1.0",
        "bridge": {"name": "GitLab", "version": "1"},
        "base_url": "http://127.0.0.1:8888",
        "system": "gitlab",
        "state": "ok",
        "scopes": scopes.iter().map(|(id, interval)| serde_json::json!({
            "id": id, "kind": "author", "label": id, "interval_seconds": interval
        })).collect::<Vec<_>>(),
        "event_kinds": [],
        "action_kinds": [{"kind": "test.echo", "label": "Test"}],
        "request_kinds": [{"kind": "test.ping"}, {"kind": "scan"}]
    }))
    .unwrap();
    let interval = scopes
        .iter()
        .map(|(_, s)| *s)
        .min()
        .unwrap_or(300)
        .div_ceil(60)
        .max(1);
    let mut c = Connection {
        source: Source::Protocol,
        scopes: scopes.iter().map(|(id, _)| (*id).to_owned()).collect(),
        enabled: true,
        interval,
        wire: Some(Box::new(crate::domain::Registration {
            mode: crate::domain::BridgeMode::Builtin(Source::GitLab),
            hello: Some(hello),
            online: true,
            ..Default::default()
        })),
        ..Default::default()
    };
    c.prepare_scans(at, false);
    c
}

fn scope_report(scope: &str, window: Window, at: Time, result: &str) -> Coverage {
    Coverage {
        scope: scope.into(),
        ..report(window, at, result)
    }
}

#[test]
fn bridge_complete_scan_arriving_after_window_end_is_not_incomplete() {
    let mut c = wire_fixture(&[("mine", 300), ("fast", 30)], 1000);
    // Bridge seed ticked 1 s after hello and each scan took 2 s to finish.
    c.record_scans(
        vec![
            scope_report("mine", win(701, 1001), 1003, ""),
            scope_report("fast", win(971, 1001), 1003, ""),
        ],
        1003,
    );
    for (scope, expected_due) in [("mine", 1003 + 300), ("fast", 1003 + 60)] {
        let w = &c.watches[scope];
        assert!(!w.incomplete(), "{scope}");
        assert!(w.gaps(1001).is_empty(), "{scope}");
        assert_eq!(c.watch_health(scope, w, 1003), Health::Fresh, "{scope}");
        assert_eq!(w.next_due, expected_due, "{scope}");
    }
    // Repeated manual scan ("Scan now") and an overlapping out-of-order report
    // must both stay complete and up to date.
    c.record_scans(vec![scope_report("mine", win(701, 1010), 1012, "")], 1012);
    assert!(!c.watches["mine"].incomplete());
    assert!(c.watches["mine"].gaps(1010).is_empty());
    c.record_scans(vec![scope_report("mine", win(701, 1005), 1015, "")], 1015);
    assert!(!c.watches["mine"].incomplete());
    assert_eq!(c.watches["mine"].covered, [win(701, 1010)]);
}

#[test]
fn bridge_partial_failure_and_interior_gaps_stay_incomplete_until_covered() {
    let mut c = wire_fixture(&[("mine", 300)], 1000);
    c.record_scans(vec![scope_report("mine", win(700, 1000), 1002, "")], 1002);
    assert!(!c.watches["mine"].incomplete());

    // Partial scan marks the watch incomplete and waits one interval.
    c.record_scans(
        vec![scope_report("mine", win(700, 1300), 1302, "partial")],
        1302,
    );
    assert!(c.watches["mine"].incomplete());
    assert!(!c.watches["mine"].failed());
    assert_eq!(c.watches["mine"].next_due, 1302 + 300);

    // Next complete scan (arriving 3 s after window end) clears incomplete.
    c.record_scans(vec![scope_report("mine", win(700, 1600), 1603, "")], 1603);
    assert!(!c.watches["mine"].incomplete());
    assert_eq!(c.watches["mine"].covered, [win(700, 1600)]);

    // Failed scan marks incomplete; subsequent complete scan clears it.
    c.record_scans(
        vec![scope_report("mine", win(1300, 1900), 1902, "failed")],
        1902,
    );
    assert!(c.watches["mine"].incomplete());
    assert!(c.watches["mine"].failed());
    c.record_scans(vec![scope_report("mine", win(1300, 2200), 2204, "")], 2204);
    assert!(!c.watches["mine"].incomplete());
    assert!(!c.watches["mine"].failed());

    // Two interior gaps: filling only the first leaves the watch incomplete.
    c.record_scans(vec![scope_report("mine", win(3000, 3300), 3302, "")], 3302);
    c.record_scans(vec![scope_report("mine", win(4000, 4300), 4302, "")], 4302);
    assert!(c.watches["mine"].incomplete());
    assert_eq!(
        c.watches["mine"].gaps(4300),
        [win(2200, 3000), win(3300, 4000)]
    );
    c.record_scans(vec![scope_report("mine", win(2200, 3000), 4310, "")], 4310);
    assert!(c.watches["mine"].incomplete());
    assert_eq!(c.watches["mine"].gaps(4300), [win(3300, 4000)]);
    c.record_scans(vec![scope_report("mine", win(3300, 4000), 4320, "")], 4320);
    assert!(!c.watches["mine"].incomplete());
    assert!(c.watches["mine"].gaps(4300).is_empty());
}

#[test]
fn bridge_stale_catchup_keeps_next_due_immediate_until_fresh() {
    let mut c = wire_fixture(&[("mine", 300)], 1000);
    c.record_scans(vec![scope_report("mine", win(700, 1000), 1002, "")], 1002);
    // Outage to 11_800: first catch-up step is still stale, so next_due stays at r.at.
    c.record_scans(
        vec![scope_report("mine", win(700, 4300), 11_802, "")],
        11_802,
    );
    assert_eq!(
        c.watch_health("mine", &c.watches["mine"], 11_802),
        Health::Stale
    );
    assert_eq!(c.watches["mine"].next_due, 11_802);

    // Final catch-up step reaches fresh: next_due moves one interval out.
    c.record_scans(
        vec![scope_report("mine", win(4000, 11_805), 11_808, "")],
        11_808,
    );
    assert_eq!(
        c.watch_health("mine", &c.watches["mine"], 11_808),
        Health::Fresh
    );
    assert!(!c.watches["mine"].incomplete());
    assert_eq!(c.watches["mine"].next_due, 11_808 + 300);
}

#[test]
fn bridge_prepare_scans_repairs_persisted_buggy_watches_without_hiding_real_gaps() {
    use armageddon_proto::{ScanId, ScanStatus, scans::LastReport};
    let mut c = wire_fixture(
        &[
            ("fixed", 300),
            ("gapped", 300),
            ("partial", 300),
            ("empty", 300),
        ],
        1000,
    );
    let last = |status| LastReport {
        scan_id: ScanId::try_from("scan-1").unwrap(),
        status,
        received_at: jiff::Timestamp::from_second(2002).unwrap().into(),
    };
    let wire = c.wire.as_mut().unwrap();
    wire.reports
        .insert("fixed".into(), last(ScanStatus::Complete));
    wire.reports
        .insert("gapped".into(), last(ScanStatus::Complete));
    wire.reports
        .insert("partial".into(), last(ScanStatus::Partial));

    let make = |start, covered, backfill_from, retry| Watch {
        start,
        watched_since: 1000,
        resumed: 0,
        covered,
        next_due: 2002,
        failures: 0,
        backfill_from,
        retry,
        step: DAY,
        streak: 0,
        grow_after: 2,
        probing: false,
    };
    c.watches.insert(
        "fixed".into(),
        make(700, vec![win(701, 2000)], Some(701), Some(win(2000, 2002))),
    );
    c.watches.insert(
        "gapped".into(),
        make(700, vec![win(701, 1300), win(1800, 2000)], Some(1800), None),
    );
    c.watches.insert(
        "partial".into(),
        make(700, vec![win(700, 1700)], Some(1700), Some(win(1700, 2000))),
    );
    c.watches
        .insert("empty".into(), make(700, vec![], None, None));

    c.prepare_scans(2010, false);

    assert!(!c.watches["fixed"].incomplete());
    assert!(c.watches["fixed"].gaps(2000).is_empty());

    assert!(c.watches["gapped"].incomplete());
    assert_eq!(c.watches["gapped"].gaps(2000), [win(1300, 1800)]);

    assert!(c.watches["partial"].incomplete());

    assert_eq!(c.watches["empty"].start, 1000);
    c.record_scans(vec![scope_report("empty", win(701, 2011), 2013, "")], 2013);
    assert!(!c.watches["empty"].incomplete());
    assert!(c.watches["empty"].gaps(2011).is_empty());
}
