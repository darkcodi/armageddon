use super::*;
use crate::domain::Registration;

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
    c.prepare_scans(3 * DAY, true);
    assert!(c.is_history(&d));
    assert_eq!(c.scan_windows(3 * DAY)[0].1.from, 2 * DAY - 60);
}

#[test]
fn time_since_v03_counts_until_the_first_scan_here_and_for_a_week() {
    let (until, at) = (100 * DAY, 102 * DAY);
    let mut c = fixture(at);
    let end = jiff::Timestamp::from_second(until).unwrap().into();
    c.wire = Some(Box::new(Registration {
        complete: [("C1".into(), end)].into(),
        v03: Some(Box::default()),
        ..Default::default()
    }));
    let since = |c: &Connection, from: Time| {
        let mut d = Delivery {
            scope: "C1".into(),
            at: from,
            ..Default::default()
        };
        assert!(!c.is_history(&d));
        d.at -= 1;
        assert!(c.is_history(&d));
    };
    // To pause it again before there was a scan loses nothing.
    for resumed in [at, at + 60] {
        c.prepare_scans(resumed, true);
        since(&c, until - 300);
        let from = until - 300;
        assert_eq!(c.watches["C1"].gaps(resumed), [win(from, resumed)]);
    }
    c.prepare_scans(until + 30 * DAY, true);
    since(&c, until + 23 * DAY);
    // A clock that was wrong there doesn't make what is new here history.
    c.prepare_scans(until - DAY, true);
    since(&c, until - DAY);

    c.record_scans(vec![report(win(until, at), at, "")], at);
    c.prepare_scans(at + DAY, true);
    since(&c, at + DAY);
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
