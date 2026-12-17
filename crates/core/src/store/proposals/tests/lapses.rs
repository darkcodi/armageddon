//! Activity's `source` items: a source falls behind, one lapse per episode at its worst, ended
//! when it is fresh again or no longer watched, and the same lapse when it flaps.

use armageddon_proto::local_api::activity::{ActivityFilter, Happened, Lag, ListActivity};
use armageddon_proto::local_api::proposals::DismissProposal;
use armageddon_proto::local_api::{ActivityId, Cursor};
use armageddon_proto::{ScanReport, ScopeId, Timestamp};
use rusqlite::types::Value as Sql;

use super::*;
use crate::effects::Executed;
use crate::store::{BridgeLag, FLAP_NS};

pub(super) fn ns(n: i64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_nanos(n)
}

/// 08:15 and a nanosecond: when slack's scope, declared at 08:00 and scanned every 5 minutes,
/// goes stale with no complete scan.
fn stale_at() -> jiff::Timestamp {
    t("08:15").checked_add(ns(1)).unwrap()
}

/// The world, slack's scope `c` scanned every 5 minutes from 08:00.
fn slack_every_5_min() -> Store {
    let mut store = world();
    let out = store
        .set_hello(
            &bridge("slack"),
            &hello_with("slack", world_kinds("slack"), &[("c", "c")]),
            t("08:00"),
        )
        .unwrap();
    assert!(out.activity.is_empty(), "fresh: {out:?}");
    store
}

/// A report on scope `c` for the window `from`..`to` (times of 15 Dec).
pub(super) fn report(id: &str, status: &str, from: &str, to: &str) -> PerItem<ScanReport> {
    let mut report = json!({
        "scan_id": id, "scope": "c",
        "window": {"from": format!("2026-12-15T{from}:00Z"), "to": format!("2026-12-15T{to}:00Z")},
        "status": status, "events": 0,
        "started_at": format!("2026-12-15T{to}:00Z"), "finished_at": format!("2026-12-15T{to}:00Z")
    });
    if status != "complete" {
        report["error"] = json!({"code": "unavailable", "message": "429"});
    }
    serde_json::from_value(report).unwrap()
}

fn scan(store: &mut Store, on: &str, report: PerItem<ScanReport>, at: &str) -> Vec<ActivityId> {
    let receipt = store.ingest_scans(&bridge(on), &[report], t(at)).unwrap();
    assert!(receipt.response.rejected.is_empty(), "{receipt:?}");
    receipt.executed.activity
}

pub(super) fn source(
    on: &str,
    scope: Option<&str>,
    lag: Lag,
    from: jiff::Timestamp,
    until: Option<jiff::Timestamp>,
    unwatched: bool,
) -> Happened {
    Happened::Source {
        bridge: bridge(on),
        scope: scope.map(|s| ScopeId::try_from(s).unwrap()),
        lag,
        from: from.into(),
        until: until.map(Timestamp::from),
        unwatched,
    }
}

/// Activity's `source` items, newest first, each by its id.
pub(super) fn sources(store: &Store) -> Vec<(ActivityId, Happened)> {
    let page = store
        .activity(&ListActivity {
            filter: ActivityFilter::Bridges,
            ..Default::default()
        })
        .unwrap();
    assert!(page.next.is_none());
    page.items.into_iter().map(|i| (i.id, i.item)).collect()
}

/// The only id named.
pub(super) fn one(named: &[ActivityId]) -> ActivityId {
    assert_eq!(named.len(), 1, "{named:?}");
    named[0].clone()
}

pub(super) fn wake_at(store: &Store) -> Option<Timestamp> {
    store.next_wake().unwrap()
}

/// With no event at all, the scope's time to go stale is in `next_wake`; `wake` then opens its
/// stale lapse, from when it went stale, and a complete scan ends it.
#[test]
fn a_scope_stale_with_no_event_opens_at_its_time_and_a_complete_scan_ends_it() {
    let mut store = slack_every_5_min();
    assert_eq!(wake_at(&store), Some(stale_at().into()));
    assert!(
        store.wake(t("08:15")).unwrap().activity.is_empty(),
        "not yet"
    );
    let id = one(&store.wake(stale_at()).unwrap().activity);
    let stale = source("slack", Some("c"), Lag::Stale, t("08:15"), None, false);
    assert_eq!(sources(&store), vec![(id.clone(), stale)]);
    assert_eq!(
        wake_at(&store),
        None,
        "stale: time alone changes nothing more"
    );
    assert!(store.wake(t("09:00")).unwrap().activity.is_empty());
    assert_eq!(sources(&store).len(), 1);

    let named = scan(
        &mut store,
        "slack",
        report("s1", "complete", "08:00", "08:20"),
        "08:20",
    );
    assert_eq!(named, vec![id.clone()]);
    let recovered = source(
        "slack",
        Some("c"),
        Lag::Stale,
        t("08:15"),
        Some(t("08:20")),
        false,
    );
    assert_eq!(sources(&store), vec![(id, recovered)]);
    assert_eq!(
        wake_at(&store),
        Some(t("08:35").checked_add(ns(1)).unwrap().into()),
        "fresh again, until 3 intervals past its coverage"
    );
}

/// A scope whose last three reports failed is failing from the first of them, and back when a
/// report ends the run.
#[test]
fn a_scope_that_fails_then_recovers() {
    let mut store = world();
    for (n, at) in [(1, "10:01"), (2, "10:02")] {
        let named = scan(
            &mut store,
            "jira",
            report(&format!("f{n}"), "failed", "10:00", "10:00"),
            at,
        );
        assert!(named.is_empty(), "{n} failed: not yet failing");
    }
    let id = one(&scan(
        &mut store,
        "jira",
        report("f3", "failed", "10:00", "10:00"),
        "10:03",
    ));
    let failing = source("jira", Some("c"), Lag::Failing, t("10:01"), None, false);
    assert_eq!(sources(&store), vec![(id.clone(), failing)]);
    assert!(
        scan(
            &mut store,
            "jira",
            report("f4", "failed", "10:00", "10:00"),
            "10:04"
        )
        .is_empty(),
        "still failing: nothing changed"
    );

    let named = scan(
        &mut store,
        "jira",
        report("c1", "complete", "10:00", "10:30"),
        "10:30",
    );
    assert_eq!(named, vec![id.clone()]);
    let back = source(
        "jira",
        Some("c"),
        Lag::Failing,
        t("10:01"),
        Some(t("10:30")),
        false,
    );
    assert_eq!(sources(&store), vec![(id, back)]);
}

/// Stale, then failing, then a partial scan that ends the failures but not the staleness: one
/// lapse, at its worst, failing.
#[test]
fn a_lapse_keeps_its_worst_lag() {
    let mut store = slack_every_5_min();
    let id = one(&store.wake(stale_at()).unwrap().activity);
    for (n, at) in [(1, "08:16"), (2, "08:17")] {
        assert!(
            scan(
                &mut store,
                "slack",
                report(&format!("f{n}"), "failed", "08:00", "08:00"),
                at
            )
            .is_empty()
        );
    }
    let named = scan(
        &mut store,
        "slack",
        report("f3", "failed", "08:00", "08:00"),
        "08:18",
    );
    assert_eq!(named, vec![id.clone()], "worse: named");
    let named = scan(
        &mut store,
        "slack",
        report("p1", "partial", "08:00", "08:19"),
        "08:19",
    );
    assert!(
        named.is_empty(),
        "stale again, failing still its worst: {named:?}"
    );
    let failing = source("slack", Some("c"), Lag::Failing, t("08:15"), None, false);
    assert_eq!(sources(&store), vec![(id, failing)]);
}

/// The daemon's word on a bridge itself: degraded, then failed, is one failed lapse with no
/// scope, ended when it says so; a bridge not watched, or `None` with nothing open, changes
/// nothing; `since` is never after now.
#[test]
fn a_bridge_degraded_then_failed_then_ok() {
    let mut store = world();
    let gitlab = bridge("gitlab");
    let out = store
        .bridge_behind(&gitlab, Some(BridgeLag::Degraded), t("09:00"), t("09:01"))
        .unwrap();
    let id = one(&out.activity);
    let degraded = source("gitlab", None, Lag::Degraded, t("09:00"), None, false);
    assert_eq!(sources(&store), vec![(id.clone(), degraded)]);
    let out = store
        .bridge_behind(&gitlab, Some(BridgeLag::Degraded), t("09:05"), t("09:05"))
        .unwrap();
    assert!(out.activity.is_empty(), "the same: {out:?}");
    let out = store
        .bridge_behind(&gitlab, Some(BridgeLag::Failed), t("09:10"), t("09:10"))
        .unwrap();
    assert_eq!(out.activity, vec![id.clone()]);
    let out = store
        .bridge_behind(&gitlab, Some(BridgeLag::Degraded), t("09:20"), t("09:20"))
        .unwrap();
    assert!(out.activity.is_empty(), "never better within one: {out:?}");
    let out = store
        .bridge_behind(&gitlab, None, t("09:40"), t("09:40"))
        .unwrap();
    assert_eq!(out.activity, vec![id.clone()]);
    let ended = source(
        "gitlab",
        None,
        Lag::Failed,
        t("09:00"),
        Some(t("09:40")),
        false,
    );
    assert_eq!(sources(&store), vec![(id, ended)]);
    let out = store
        .bridge_behind(&gitlab, None, t("09:41"), t("09:41"))
        .unwrap();
    assert_eq!(out, Executed::default(), "nothing open");

    // Not watched: no such bridge, or turned off.
    for out in [
        store
            .bridge_behind(
                &bridge("nowhere"),
                Some(BridgeLag::Failed),
                t("10:00"),
                t("10:00"),
            )
            .unwrap(),
        {
            store
                .set_bridge_enabled(&bridge("splunk"), false, t("10:00"))
                .unwrap();
            store
                .bridge_behind(
                    &bridge("splunk"),
                    Some(BridgeLag::Failed),
                    t("10:00"),
                    t("10:00"),
                )
                .unwrap()
        },
    ] {
        assert_eq!(out, Executed::default());
    }
    // A `since` after now is now.
    let id = one(&store
        .bridge_behind(
            &bridge("jira"),
            Some(BridgeLag::Degraded),
            t("12:00"),
            t("11:00"),
        )
        .unwrap()
        .activity);
    let jira = sources(&store)
        .into_iter()
        .find(|(i, _)| *i == id)
        .unwrap()
        .1;
    assert_eq!(
        jira,
        source("jira", None, Lag::Degraded, t("11:00"), None, false)
    );
}

/// Behind again within 2 minutes of the end, counted to the new `from`, is the same lapse,
/// reopened at its worst; the boundary counts; a nanosecond past it is a new lapse.
#[test]
fn a_flap_within_two_minutes_is_one_lapse() {
    let mut store = world();
    let gitlab = bridge("gitlab");
    let behind = |store: &mut Store, lag: BridgeLag, since: jiff::Timestamp| {
        store
            .bridge_behind(&gitlab, Some(lag), since, since)
            .unwrap()
            .activity
    };
    let id = one(&behind(&mut store, BridgeLag::Failed, t("09:00")));
    store
        .bridge_behind(&gitlab, None, t("09:10"), t("09:10"))
        .unwrap();
    assert_eq!(
        behind(&mut store, BridgeLag::Degraded, t("09:11")),
        vec![id.clone()]
    );
    let reopened = source("gitlab", None, Lag::Failed, t("09:00"), None, false);
    assert_eq!(sources(&store), vec![(id.clone(), reopened)]);

    store
        .bridge_behind(&gitlab, None, t("09:20"), t("09:20"))
        .unwrap();
    assert_eq!(FLAP_NS, 120_000_000_000, "2 minutes");
    let boundary = t("09:22");
    assert_eq!(
        behind(&mut store, BridgeLag::Degraded, boundary),
        vec![id.clone()]
    );

    store
        .bridge_behind(&gitlab, None, t("09:30"), t("09:30"))
        .unwrap();
    let past = t("09:32").checked_add(ns(1)).unwrap();
    let new = one(&behind(&mut store, BridgeLag::Degraded, past));
    assert_ne!(new, id);
    let items = sources(&store);
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0],
        (
            new,
            source("gitlab", None, Lag::Degraded, past, None, false)
        )
    );
    assert_eq!(
        items[1],
        (
            id,
            source(
                "gitlab",
                None,
                Lag::Failed,
                t("09:00"),
                Some(t("09:30")),
                false
            )
        )
    );
}

/// A source no longer watched ends its lapse, unwatched: its bridge turned off (no wake opens
/// one while it is off), removed, or its scope dropped by a hello. A turn-on starts a new
/// watch even within 2 minutes. A hello that changes the interval moves the time to go stale.
#[test]
fn a_source_no_longer_watched_ends_unwatched() {
    let slack = bridge("slack");
    // Off, and on again a minute later: the lapse stays ended, and a new one opens only past
    // the turn-on's grace.
    let mut store = slack_every_5_min();
    let id = one(&store.wake(stale_at()).unwrap().activity);
    let out = store
        .set_bridge_enabled(&slack, false, t("09:00"))
        .unwrap()
        .unwrap();
    assert_eq!(out.activity, vec![id.clone()]);
    let off = source(
        "slack",
        Some("c"),
        Lag::Stale,
        t("08:15"),
        Some(t("09:00")),
        true,
    );
    assert_eq!(sources(&store), vec![(id.clone(), off.clone())]);
    assert_eq!(wake_at(&store), None, "off: never stale by time");
    assert!(store.wake(t("10:00")).unwrap().activity.is_empty());
    let out = store
        .set_bridge_enabled(&slack, true, t("09:01"))
        .unwrap()
        .unwrap();
    assert!(out.activity.is_empty(), "{out:?}");
    assert_eq!(sources(&store), vec![(id.clone(), off)]);

    // Off for an hour: a new episode, from the grace of when it was watched again.
    store.set_bridge_enabled(&slack, false, t("09:02")).unwrap();
    let out = store
        .set_bridge_enabled(&slack, true, t("10:02"))
        .unwrap()
        .unwrap();
    assert!(out.activity.is_empty(), "{out:?}");
    let new = one(&store
        .wake(t("10:17").checked_add(ns(1)).unwrap())
        .unwrap()
        .activity);
    assert_ne!(new, id);
    assert_eq!(
        sources(&store)[0],
        (
            new,
            source("slack", Some("c"), Lag::Stale, t("10:17"), None, false)
        )
    );

    // Removed: its scope's lapse and its own.
    let mut store = slack_every_5_min();
    let scope = one(&store.wake(stale_at()).unwrap().activity);
    let own = one(&store
        .bridge_behind(&slack, Some(BridgeLag::Degraded), t("08:20"), t("08:20"))
        .unwrap()
        .activity);
    let mut named = store.forget_bridge(&slack, t("09:00")).unwrap().activity;
    named.sort();
    let mut both = vec![scope.clone(), own.clone()];
    both.sort();
    assert_eq!(named, both);
    for (_, item) in sources(&store) {
        let Happened::Source {
            until, unwatched, ..
        } = item
        else {
            panic!()
        };
        assert_eq!((until, unwatched), (Some(t("09:00").into()), true));
    }

    // A hello that drops the scope; then one that declares it again with a longer interval.
    let mut store = slack_every_5_min();
    let id = one(&store.wake(stale_at()).unwrap().activity);
    let out = store
        .set_hello(
            &slack,
            &hello_with("slack", world_kinds("slack"), &[("d", "d")]),
            t("09:00"),
        )
        .unwrap();
    assert_eq!(out.activity, vec![id.clone()]);
    let dropped = source(
        "slack",
        Some("c"),
        Lag::Stale,
        t("08:15"),
        Some(t("09:00")),
        true,
    );
    assert_eq!(sources(&store), vec![(id, dropped)]);
    assert_eq!(
        wake_at(&store),
        Some(t("09:15").checked_add(ns(1)).unwrap().into()),
        "d, declared at 09:00"
    );
    store
        .set_hello(
            &slack,
            &hello_every("slack", world_kinds("slack"), &[("d", "d")], Some(600)),
            t("09:05"),
        )
        .unwrap();
    assert_eq!(
        wake_at(&store),
        Some(t("09:30").checked_add(ns(1)).unwrap().into()),
        "3 × 10 minutes from 09:00"
    );
}

/// `activity.list` holds the source items among the rest, newest first, with their `until`;
/// pages through them; the bridges filter keeps only them; and with no workstream, they are
/// listed without `archived`.
#[test]
fn activity_lists_the_source_items() {
    let mut store = slack_every_5_min();
    let stale = one(&store.wake(stale_at()).unwrap().activity);
    let dismissed = reply(&mut store, "dismissed");
    store
        .dismiss(&DismissProposal { id: dismissed }, t("08:30"))
        .unwrap();
    let gitlab = one(&store
        .bridge_behind(
            &bridge("gitlab"),
            Some(BridgeLag::Degraded),
            t("08:40"),
            t("08:40"),
        )
        .unwrap()
        .activity);
    scan(
        &mut store,
        "slack",
        report("s1", "complete", "08:00", "08:50"),
        "08:50",
    );

    let all = store.activity(&ListActivity::default()).unwrap();
    let kinds: Vec<(&ActivityId, &str)> = all
        .items
        .iter()
        .map(|i| {
            let kind = match &i.item {
                Happened::Source { .. } => "source",
                Happened::Disposition { .. } => "disposition",
                _ => "other",
            };
            (&i.id, kind)
        })
        .collect();
    assert_eq!(kinds.len(), 3);
    assert_eq!(kinds[0], (&gitlab, "source"));
    assert_eq!(kinds[1].1, "disposition");
    assert_eq!(kinds[2], (&stale, "source"));
    assert_eq!(
        all.items[2].at,
        Timestamp::from(stale_at()),
        "written when found"
    );
    assert!(all.items[2].workstream.is_none());
    let Happened::Source { until, .. } = &all.items[2].item else {
        panic!()
    };
    assert_eq!(*until, Some(t("08:50").into()));

    let mut ids = Vec::new();
    let mut before: Option<Cursor> = None;
    for _ in 0..10 {
        let page = store
            .activity(&ListActivity {
                limit: Some(1),
                before: before.clone(),
                ..Default::default()
            })
            .unwrap();
        ids.extend(page.items.into_iter().map(|i| i.id));
        match page.next {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    assert_eq!(
        ids,
        all.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>()
    );
    let bridges: Vec<ActivityId> = sources(&store).into_iter().map(|(id, _)| id).collect();
    assert_eq!(bridges, vec![gitlab, stale]);
}

/// The database keeps a lapse whole: one open per source (the bridge's own too), a bridge's lag
/// only with no scope and a scope's only with one, unwatched only once ended, its source and
/// start never moved, and never removed.
#[test]
fn the_database_keeps_lapses_whole() {
    let mut store = world();
    let id = one(&store
        .bridge_behind(
            &bridge("gitlab"),
            Some(BridgeLag::Degraded),
            t("09:00"),
            t("09:00"),
        )
        .unwrap()
        .activity);
    let conn = store.connection();
    conn.execute_batch("BEGIN").unwrap();
    conn.execute(
        "INSERT INTO activity (id, at, type) VALUES ('actv_01JFA0000000000000000000L1', 0, 'source')",
        [],
    )
    .unwrap();
    let insert = |scope: Option<&str>, lag: &str, until: Option<i64>, unwatched: i64| {
        conn.execute(
            "INSERT INTO lapses (activity_id, bridge_id, scope, lag, from_at, until, unwatched)
             VALUES ('actv_01JFA0000000000000000000L1', 'gitlab', ?1, ?2, 0, ?3, ?4)",
            rusqlite::params![scope, lag, until, unwatched],
        )
        .unwrap_err()
        .to_string()
    };
    assert!(
        insert(None, "failed", None, 0).contains("UNIQUE"),
        "a second open"
    );
    assert!(insert(Some("c"), "degraded", Some(1), 0).contains("CHECK"));
    assert!(insert(None, "stale", Some(1), 0).contains("CHECK"));
    assert!(
        insert(None, "failed", None, 1).contains("CHECK"),
        "unwatched, open"
    );
    let update = |sql: &str| conn.execute(sql, [id.as_str()]).unwrap_err().to_string();
    for sql in [
        "UPDATE lapses SET from_at = 1 WHERE activity_id = ?1",
        "UPDATE lapses SET scope = 'c' WHERE activity_id = ?1",
        "UPDATE lapses SET bridge_id = 'jira' WHERE activity_id = ?1",
    ] {
        assert!(
            update(sql).contains("the same source from the same time"),
            "{sql}"
        );
    }
    assert!(update("DELETE FROM lapses WHERE activity_id = ?1").contains("never removed"));
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(sources(&store).len(), 1);
}

/// Every new lookup is a SEARCH on an index, never a SCAN.
#[test]
fn each_lookup_uses_its_index() {
    use crate::store::lapses::{DUE, LATEST, NEXT, OF_ITEM, OPEN_OF_BRIDGE, WATCHED};
    let store = world();
    let text = |s: &str| Sql::Text(s.to_owned());
    for (sql, params) in [
        (LATEST, vec![text("slack"), text("c")]),
        (LATEST, vec![text("slack"), Sql::Null]),
        (OPEN_OF_BRIDGE, vec![text("slack")]),
        (OF_ITEM, vec![text("actv_x")]),
        (DUE, vec![Sql::Integer(0)]),
        (NEXT, vec![]),
        (WATCHED, vec![text("slack"), text("c")]),
        (crate::store::report::DECLARED_PLACES, vec![text("slack")]),
        (
            crate::store::scans::SCOPE_WATCH,
            vec![text("slack"), text("c")],
        ),
    ] {
        let conn = store.connection();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!plan.is_empty());
        for step in &plan {
            assert!(!step.contains("SCAN"), "{sql}: {plan:?}");
        }
    }
}

/// A scope scanned on a timer that starts failing while fresh: its time to go stale goes, since
/// a failing scope waits for a report, not for time.
#[test]
fn a_failing_scope_has_no_time_to_go_stale() {
    let mut store = slack_every_5_min();
    scan(
        &mut store,
        "slack",
        report("c1", "complete", "08:00", "08:10"),
        "08:10",
    );
    assert_eq!(
        wake_at(&store),
        Some(t("08:25").checked_add(ns(1)).unwrap().into())
    );
    for (n, at) in [(1, "08:11"), (2, "08:12"), (3, "08:13")] {
        scan(
            &mut store,
            "slack",
            report(&format!("f{n}"), "failed", "08:10", "08:10"),
            at,
        );
    }
    let Happened::Source { lag, .. } = &sources(&store)[0].1 else {
        panic!()
    };
    assert_eq!(*lag, Lag::Failing);
    assert_eq!(wake_at(&store), None);
}

/// A bridge turned off isn't watched: a hello gives its scopes no time to go stale, and its
/// reports open no lapse.
#[test]
fn a_bridge_turned_off_opens_nothing() {
    let mut store = world();
    let slack = bridge("slack");
    store.set_bridge_enabled(&slack, false, t("08:00")).unwrap();
    let out = store
        .set_hello(
            &slack,
            &hello_with("slack", world_kinds("slack"), &[("c", "c")]),
            t("08:00"),
        )
        .unwrap();
    assert!(out.activity.is_empty());
    assert_eq!(wake_at(&store), None);
    for (n, at) in [(1, "08:11"), (2, "08:12"), (3, "08:13")] {
        let named = scan(
            &mut store,
            "slack",
            report(&format!("f{n}"), "failed", "08:10", "08:10"),
            at,
        );
        assert!(named.is_empty(), "{named:?}");
    }
    assert!(sources(&store).is_empty());
}

/// A bridge being removed isn't watched either: a report or a wake ends its lapse unwatched,
/// never recovered, and its time to go stale goes.
#[test]
fn a_bridge_being_removed_ends_its_lapses_unwatched() {
    let slack = bridge("slack");
    let mut store = slack_every_5_min();
    let id = one(&store.wake(stale_at()).unwrap().activity);
    assert!(store.mark_bridge_removing(&slack).unwrap());
    let named = scan(
        &mut store,
        "slack",
        report("c1", "complete", "08:00", "08:20"),
        "08:20",
    );
    assert_eq!(named, vec![id.clone()]);
    let ended = source(
        "slack",
        Some("c"),
        Lag::Stale,
        t("08:15"),
        Some(t("08:20")),
        true,
    );
    assert_eq!(sources(&store), vec![(id, ended)]);
    assert_eq!(wake_at(&store), None);

    // Fresh with a time when the removal starts: the wake at that time clears it.
    let mut store = slack_every_5_min();
    assert!(store.mark_bridge_removing(&slack).unwrap());
    assert_eq!(wake_at(&store), Some(stale_at().into()));
    assert!(store.wake(stale_at()).unwrap().activity.is_empty());
    assert_eq!(wake_at(&store), None, "never woken for it again");
    assert!(sources(&store).is_empty());
}

/// A clock stepped back between a lapse's start and its end: it ends at its start, never
/// before it, and nothing is refused. A scan stored at 08:10 ends a stale lapse from 08:15,
/// recovered; turning the bridge off, or removing it, at 08:10 ends it unwatched; the daemon's
/// word on the bridge itself, at a time before its lapse began, ends that one.
#[test]
fn a_clock_stepped_back_ends_a_lapse_at_its_start() {
    let ended_at_start = |store: &Store, id: &ActivityId, unwatched: bool| {
        let (_, item) = sources(store).into_iter().find(|(i, _)| i == id).unwrap();
        assert_eq!(
            item,
            source(
                "slack",
                Some("c"),
                Lag::Stale,
                t("08:15"),
                Some(t("08:15")),
                unwatched
            )
        );
    };

    // Recovered: a complete scan whose window is clamped to the earlier now.
    let mut store = slack_every_5_min();
    let id = one(&store.wake(stale_at()).unwrap().activity);
    let named = scan(
        &mut store,
        "slack",
        report("c1", "complete", "08:00", "08:20"),
        "08:10",
    );
    assert_eq!(named, vec![id.clone()]);
    ended_at_start(&store, &id, false);

    // Unwatched: turned off, or removed.
    let mut store = slack_every_5_min();
    let id = one(&store.wake(stale_at()).unwrap().activity);
    let out = store
        .set_bridge_enabled(&bridge("slack"), false, t("08:10"))
        .unwrap()
        .unwrap();
    assert_eq!(out.activity, vec![id.clone()]);
    ended_at_start(&store, &id, true);

    let mut store = slack_every_5_min();
    let id = one(&store.wake(stale_at()).unwrap().activity);
    let out = store.forget_bridge(&bridge("slack"), t("08:10")).unwrap();
    assert_eq!(out.activity, vec![id.clone()]);
    ended_at_start(&store, &id, true);

    // The bridge itself.
    let mut store = world();
    let gitlab = bridge("gitlab");
    let id = one(&store
        .bridge_behind(&gitlab, Some(BridgeLag::Degraded), t("09:00"), t("09:00"))
        .unwrap()
        .activity);
    let out = store
        .bridge_behind(&gitlab, None, t("08:50"), t("08:50"))
        .unwrap();
    assert_eq!(out.activity, vec![id.clone()]);
    assert_eq!(
        sources(&store),
        vec![(
            id,
            source(
                "gitlab",
                None,
                Lag::Degraded,
                t("09:00"),
                Some(t("09:00")),
                false
            )
        )]
    );
}
