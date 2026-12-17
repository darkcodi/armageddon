//! M4-lapse-watch: a source is never stale, and a lapse never begins, before Armageddon was
//! watching it: its scope's declaration, or the person's last turn-on of its bridge
//! (QA 22b0674/01).

pub(super) const UNDO_V15: &str = "ALTER TABLE bridges DROP COLUMN watched_since;
     PRAGMA user_version = 14;";

use armageddon_proto::local_api::ScopeHealth;
use armageddon_proto::local_api::activity::{Happened, Lag};
use armageddon_proto::local_api::inbox::Behind;
use armageddon_proto::{PerItem, ScanReport, ScanStatus, ScopeId, Timestamp};

use super::lapses::{ns, one, report, source, sources, wake_at};
use super::*;
use crate::coverage::{Health, Span};
use crate::store::BridgeLag;

/// A time of December 2026: `"15T22:36:45"` is the 15th at 22:36:45.
fn at(day_time: &str) -> jiff::Timestamp {
    format!("2026-12-{day_time}Z").parse().unwrap()
}

fn after(time: jiff::Timestamp, n: i64) -> jiff::Timestamp {
    time.checked_add(ns(n)).unwrap()
}

/// `id` registered at `when`, its hello declaring scope `c`, scanned every 5 minutes.
pub(super) fn registered(store: &mut Store, id: &str, when: jiff::Timestamp) {
    store
        .insert_bridge(&Registration {
            id: bridge(id),
            name: id.into(),
            created_at: when.into(),
            enabled: true,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
        })
        .unwrap();
    let out = store
        .set_hello(
            &bridge(id),
            &hello_with(id, world_kinds(id), &[("c", "c")]),
            when,
        )
        .unwrap();
    assert!(out.activity.is_empty(), "{out:?}");
}

/// A `complete` report on `c` for `from`..`to`, stored at `received`: what it named in Activity.
pub(super) fn complete(
    store: &mut Store,
    on: &str,
    id: &str,
    from: jiff::Timestamp,
    to: jiff::Timestamp,
    received: jiff::Timestamp,
) -> Vec<armageddon_proto::local_api::ActivityId> {
    let report: PerItem<ScanReport> = serde_json::from_value(json!({
        "scan_id": id, "scope": "c",
        "window": {"from": from.to_string(), "to": to.to_string()},
        "status": "complete", "events": 0,
        "started_at": to.to_string(), "finished_at": to.to_string()
    }))
    .unwrap();
    let receipt = store
        .ingest_scans(&bridge(on), &[report], received)
        .unwrap();
    assert!(receipt.response.rejected.is_empty(), "{receipt:?}");
    receipt.executed.activity
}

fn behind(store: &Store, now: jiff::Timestamp) -> Vec<Behind> {
    store
        .inbox(now, at("15T00:00:00").into())
        .unwrap()
        .summary
        .behind
}

fn c() -> ScopeId {
    ScopeId::try_from("c").unwrap()
}

/// `c`'s gaps over `from`..`to`: from its coverage, and from the coverage report.
fn gaps(
    store: &Store,
    on: &str,
    from: jiff::Timestamp,
    to: jiff::Timestamp,
    now: jiff::Timestamp,
) -> Vec<(Timestamp, Timestamp)> {
    let span = Span {
        from: from.into(),
        to: to.into(),
    };
    let coverage: Vec<(Timestamp, Timestamp)> = store
        .coverage(&bridge(on), &c(), Some(span), now)
        .unwrap()
        .gaps
        .into_iter()
        .map(|g| (g.from, g.to))
        .collect();
    let report: Vec<(Timestamp, Timestamp)> = store
        .coverage_report(Some(&bridge(on)), Some(&c()), from.into(), to.into(), now)
        .unwrap()
        .remove(0)
        .gaps
        .into_iter()
        .map(|g| (g.from(), g.to()))
        .collect();
    assert_eq!(coverage, report, "one rule for both");
    coverage
}

fn health(store: &Store, on: &str, now: jiff::Timestamp) -> Health {
    store.coverage(&bridge(on), &c(), None, now).unwrap().health
}

/// QA 22b0674/01: a bridge added at 22:36:45 whose history arrives in two batches, the first
/// complete only until 22 hours back. No lapse, nothing behind between the batches, no gap
/// at the coverage's end, and stale only 3 intervals past the declaration.
#[test]
fn history_in_batches_opens_no_lapse() {
    let mut store = Store::open_in_memory().unwrap();
    let added = at("15T22:36:45");
    registered(&mut store, "gitlab", added);
    let deadline = at("15T22:51:45");

    let named = complete(
        &mut store,
        "gitlab",
        "s1",
        at("14T00:00:00"),
        at("15T00:36:45"),
        added,
    );
    assert!(named.is_empty(), "{named:?}");
    assert!(sources(&store).is_empty());
    assert_eq!(behind(&store, added), []);
    assert_eq!(health(&store, "gitlab", added), Health::Fresh);
    assert_eq!(wake_at(&store), Some(after(deadline, 1).into()));
    assert_eq!(
        gaps(&store, "gitlab", at("14T00:00:00"), added, added),
        [],
        "fresh: no gap after its coverage"
    );
    assert!(store.wake(at("15T22:40:00")).unwrap().activity.is_empty());

    let second = after(added, 500_000_000);
    let named = complete(
        &mut store,
        "gitlab",
        "s2",
        at("15T00:36:45"),
        at("15T22:30:00"),
        second,
    );
    assert!(named.is_empty(), "{named:?}");
    assert!(sources(&store).is_empty());
    assert_eq!(behind(&store, second), []);
    assert_eq!(wake_at(&store), Some(after(deadline, 1).into()));

    // Caught up past the declaration, it counts from its coverage again.
    complete(
        &mut store,
        "gitlab",
        "s3",
        at("15T22:30:00"),
        at("15T22:50:00"),
        at("15T22:50:00"),
    );
    assert_eq!(wake_at(&store), Some(after(at("15T23:05:00"), 1).into()));
    assert!(sources(&store).is_empty());
}

/// A dropped scope has no interval. It is archived, so both reads keep the trailing gap.
#[test]
fn archived_gaps_agree() {
    let mut store = Store::open_in_memory().unwrap();
    let start = at("15T08:00:00");
    let end = at("15T09:00:00");
    let until = at("15T08:05:00");
    registered(&mut store, "gitlab", start);
    complete(&mut store, "gitlab", "s1", start, until, until);
    store
        .set_hello(
            &bridge("gitlab"),
            &hello_with("gitlab", world_kinds("gitlab"), &[("d", "d")]),
            end,
        )
        .unwrap();
    assert_eq!(
        gaps(&store, "gitlab", start, end, end),
        [(until.into(), end.into())]
    );
}

/// Three failures break a scope even within its grace. Only complete scans count as
/// coverage, but the timeline shows partial and failed windows as segments, not gaps.
#[test]
fn broken_gaps_before_the_deadline_keep_only_blanks_on_the_timeline() {
    let mut store = Store::open_in_memory().unwrap();
    let gitlab = bridge("gitlab");
    let start = t("08:00");
    let until = t("08:05");
    let end = t("08:12");
    registered(&mut store, "gitlab", start);
    complete(&mut store, "gitlab", "s1", start, until, until);
    let reports = [
        report("p1", "partial", "08:05", "08:06"),
        report("f1", "failed", "08:06", "08:07"),
        report("f2", "failed", "08:07", "08:08"),
        report("f3", "failed", "08:08", "08:09"),
    ];
    let receipt = store.ingest_scans(&gitlab, &reports, end).unwrap();
    assert!(receipt.response.rejected.is_empty(), "{receipt:?}");
    let span = |from: jiff::Timestamp| Span {
        from: from.into(),
        to: end.into(),
    };
    let coverage = store
        .coverage(&gitlab, &c(), Some(span(start)), end)
        .unwrap();
    assert_eq!(coverage.health, Health::Broken);
    assert_eq!(coverage.gaps, [span(until)]);
    let scope = store
        .coverage_report(Some(&gitlab), Some(&c()), start.into(), end.into(), end)
        .unwrap()
        .remove(0);
    assert_eq!(scope.health, ScopeHealth::Broken);
    assert_eq!(
        scope.timeline.iter().map(|s| s.status).collect::<Vec<_>>(),
        [
            ScanStatus::Complete,
            ScanStatus::Partial,
            ScanStatus::Failed
        ]
    );
    assert_eq!(scope.gaps.len(), 1);
    assert_eq!(scope.gaps[0].from(), t("08:09").into());
    assert_eq!(scope.gaps[0].to(), end.into());
}

/// GitLab's pay/api: complete until 21:50:46, 46 minutes before it was added. Fresh until
/// 3 intervals past the declaration, then one lapse from exactly then, which `behind` names
/// with how far the data goes; its gap is its own.
#[test]
fn a_scope_behind_before_it_was_added_is_stale_from_its_grace() {
    let mut store = Store::open_in_memory().unwrap();
    let added = at("15T22:36:46");
    registered(&mut store, "gitlab", added);
    let named = complete(
        &mut store,
        "gitlab",
        "s1",
        at("15T21:00:00"),
        at("15T21:50:46"),
        added,
    );
    assert!(named.is_empty(), "{named:?}");
    let deadline = at("15T22:51:46");
    assert_eq!(behind(&store, deadline), []);
    assert_eq!(health(&store, "gitlab", deadline), Health::Fresh);
    assert_eq!(wake_at(&store), Some(after(deadline, 1).into()));
    assert!(store.wake(deadline).unwrap().activity.is_empty());

    let id = one(&store.wake(after(deadline, 1)).unwrap().activity);
    assert_eq!(
        sources(&store),
        [(
            id,
            source("gitlab", Some("c"), Lag::Stale, deadline, None, false)
        )]
    );
    assert_eq!(
        behind(&store, at("15T23:00:00")),
        [Behind {
            bridge: bridge("gitlab"),
            lag: Lag::Stale,
            scope: Some(c()),
            complete_until: Some(at("15T21:50:46").into()),
            since: deadline.into(),
        }]
    );
    let now = at("15T23:00:00");
    assert_eq!(
        gaps(&store, "gitlab", at("15T21:00:00"), now, now),
        [(at("15T21:50:46").into(), now.into())],
        "stale: the stretch since its coverage is a gap"
    );
}

/// The bridge of a scope complete until 08:05, turned off at 08:10 and on three days later.
fn back_after_three_days() -> Store {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    complete(
        &mut store,
        "gitlab",
        "s1",
        at("15T08:00:00"),
        at("15T08:05:00"),
        at("15T08:05:00"),
    );
    store
        .set_bridge_enabled(&bridge("gitlab"), false, at("15T08:10:00"))
        .unwrap();
    let out = store
        .set_bridge_enabled(&bridge("gitlab"), true, at("18T08:10:00"))
        .unwrap()
        .unwrap();
    assert!(out.activity.is_empty(), "no lapse at the turn-on: {out:?}");
    assert!(sources(&store).is_empty());
    assert_eq!(behind(&store, at("18T08:10:00")), []);
    let report = store
        .coverage_report(
            Some(&bridge("gitlab")),
            Some(&c()),
            at("15T08:00:00").into(),
            at("18T08:10:00").into(),
            at("18T08:10:00"),
        )
        .unwrap()
        .remove(0);
    assert_eq!(report.health, ScopeHealth::Fresh);
    assert_eq!(
        wake_at(&store),
        Some(after(at("18T08:25:00"), 1).into()),
        "3 intervals from the turn-on"
    );
    store
}

/// Turned on after three days off: no lapse then, nor "stale since" a time it was off; one from
/// the turn-on's grace if it hasn't caught up, none if it has.
#[test]
fn a_bridge_turned_on_after_days_off_has_its_grace() {
    let mut store = back_after_three_days();
    let id = one(&store.wake(after(at("18T08:25:00"), 1)).unwrap().activity);
    assert_eq!(
        sources(&store),
        [(
            id,
            source(
                "gitlab",
                Some("c"),
                Lag::Stale,
                at("18T08:25:00"),
                None,
                false
            )
        )]
    );

    let mut store = back_after_three_days();
    let named = complete(
        &mut store,
        "gitlab",
        "s2",
        at("15T08:05:00"),
        at("18T08:12:00"),
        at("18T08:12:00"),
    );
    assert!(named.is_empty());
    assert!(
        store
            .wake(after(at("18T08:25:00"), 1))
            .unwrap()
            .activity
            .is_empty()
    );
    assert!(sources(&store).is_empty());
    assert_eq!(wake_at(&store), Some(after(at("18T08:27:00"), 1).into()));
}

/// A daemon restart is no turn-on: a scope stale before it is stale at once after, its lapse
/// as it was.
#[test]
fn a_daemon_restart_is_no_turn_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    let id = {
        let mut store = Store::open(&path).unwrap();
        registered(&mut store, "gitlab", at("15T08:00:00"));
        complete(
            &mut store,
            "gitlab",
            "s1",
            at("15T08:00:00"),
            at("15T08:05:00"),
            at("15T08:05:00"),
        );
        one(&store.wake(after(at("15T08:20:00"), 1)).unwrap().activity)
    };
    let lapse = (
        id,
        source(
            "gitlab",
            Some("c"),
            Lag::Stale,
            at("15T08:20:00"),
            None,
            false,
        ),
    );

    let mut store = Store::open(&path).unwrap();
    let now = at("15T10:00:00");
    assert_eq!(
        health(&store, "gitlab", now),
        Health::Stale {
            since: at("15T08:20:00").into()
        }
    );
    assert_eq!(behind(&store, now).len(), 1);
    assert!(store.wake(now).unwrap().activity.is_empty());
    let out = store
        .set_hello(
            &bridge("gitlab"),
            &hello_with("gitlab", world_kinds("gitlab"), &[("c", "c")]),
            now,
        )
        .unwrap();
    assert!(out.activity.is_empty(), "{out:?}");
    assert_eq!(sources(&store), [lapse]);
}

/// A recovery just before turn-off leaves no open lapse to mark unwatched. The next
/// degradation still belongs to a separate watch, even within the two-minute flap.
#[test]
fn a_recovered_lapse_stays_ended_across_a_turn_on() {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    let gitlab = bridge("gitlab");
    let report = |store: &mut Store, lag, time| {
        store
            .bridge_behind(&gitlab, lag, time, time)
            .unwrap()
            .activity
    };
    let old = one(&report(
        &mut store,
        Some(BridgeLag::Failed),
        at("15T08:01:00"),
    ));
    report(&mut store, None, at("15T08:02:00"));
    store
        .set_bridge_enabled(&gitlab, false, at("15T08:02:10"))
        .unwrap();
    let on = at("15T08:03:00");
    store.set_bridge_enabled(&gitlab, true, on).unwrap();
    let new = one(&report(&mut store, Some(BridgeLag::Degraded), on));
    assert_ne!(old, new);
    assert_eq!(
        sources(&store),
        [
            (new, source("gitlab", None, Lag::Degraded, on, None, false)),
            (
                old,
                source(
                    "gitlab",
                    None,
                    Lag::Failed,
                    at("15T08:01:00"),
                    Some(at("15T08:02:00")),
                    false
                )
            )
        ]
    );
}

/// The clock need not advance between toggles. The unwatched flag still ends the episode.
#[test]
fn an_unwatched_lapse_stays_ended_even_at_the_same_instant() {
    let mut store = Store::open_in_memory().unwrap();
    let now = at("15T08:00:00");
    registered(&mut store, "gitlab", now);
    let gitlab = bridge("gitlab");
    let degrade = |store: &mut Store| {
        one(&store
            .bridge_behind(&gitlab, Some(BridgeLag::Degraded), now, now)
            .unwrap()
            .activity)
    };
    let old = degrade(&mut store);
    store.set_bridge_enabled(&gitlab, false, now).unwrap();
    store.set_bridge_enabled(&gitlab, true, now).unwrap();
    assert_ne!(degrade(&mut store), old);
}

/// QA 22b0674 (a): turned off and on again within two minutes, still stale: the lapse that
/// ended unwatched stays ended, and a new one opens 3 intervals past the turn-on.
#[test]
fn a_lapse_ended_unwatched_is_never_reopened() {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    let old = one(&store.wake(after(at("15T08:15:00"), 1)).unwrap().activity);
    let gitlab = bridge("gitlab");
    store
        .set_bridge_enabled(&gitlab, false, at("15T09:00:00"))
        .unwrap();
    let out = store
        .set_bridge_enabled(&gitlab, true, at("15T09:01:00"))
        .unwrap()
        .unwrap();
    assert!(out.activity.is_empty(), "{out:?}");
    let ended = source(
        "gitlab",
        Some("c"),
        Lag::Stale,
        at("15T08:15:00"),
        Some(at("15T09:00:00")),
        true,
    );
    assert_eq!(sources(&store), [(old.clone(), ended.clone())]);
    assert_eq!(wake_at(&store), Some(after(at("15T09:16:00"), 1).into()));

    let new = one(&store.wake(after(at("15T09:16:00"), 1)).unwrap().activity);
    assert_ne!(new, old);
    assert_eq!(
        sources(&store),
        [
            (
                new,
                source(
                    "gitlab",
                    Some("c"),
                    Lag::Stale,
                    at("15T09:16:00"),
                    None,
                    false
                )
            ),
            (old, ended)
        ]
    );

    // The bridge's own lapse, degraded before and after a minute off: a new one from the
    // turn-on, though within the flap of the old one's end.
    let own = one(&store
        .bridge_behind(
            &gitlab,
            Some(BridgeLag::Degraded),
            at("15T09:20:00"),
            at("15T09:20:00"),
        )
        .unwrap()
        .activity);
    store
        .set_bridge_enabled(&gitlab, false, at("15T09:30:00"))
        .unwrap();
    store
        .set_bridge_enabled(&gitlab, true, at("15T09:31:00"))
        .unwrap();
    let again = one(&store
        .bridge_behind(
            &gitlab,
            Some(BridgeLag::Degraded),
            at("15T09:20:00"),
            at("15T09:31:00"),
        )
        .unwrap()
        .activity);
    assert_ne!(again, own);
    let items = sources(&store);
    assert_eq!(
        items[0],
        (
            again,
            source(
                "gitlab",
                None,
                Lag::Degraded,
                at("15T09:31:00"),
                None,
                false
            )
        )
    );
    assert!(items.contains(&(
        own,
        source(
            "gitlab",
            None,
            Lag::Degraded,
            at("15T09:20:00"),
            Some(at("15T09:30:00")),
            true
        )
    )));
}

/// The bridge's own lapse begins no earlier than its turn-on either, whatever the daemon says.
#[test]
fn a_bridge_behind_since_before_its_turn_on_is_behind_from_it() {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    let gitlab = bridge("gitlab");
    store
        .set_bridge_enabled(&gitlab, false, at("15T09:00:00"))
        .unwrap();
    store
        .set_bridge_enabled(&gitlab, true, at("15T10:00:00"))
        .unwrap();
    let id = one(&store
        .bridge_behind(
            &gitlab,
            Some(BridgeLag::Degraded),
            at("15T08:30:00"),
            at("15T10:05:00"),
        )
        .unwrap()
        .activity);
    assert_eq!(
        sources(&store),
        [(
            id,
            source(
                "gitlab",
                None,
                Lag::Degraded,
                at("15T10:00:00"),
                None,
                false
            )
        )]
    );
}

/// A failing scope's lapse begins no earlier than its turn-on: its failed reports from before
/// the bridge was off don't date it.
#[test]
fn a_failing_scope_turned_on_is_failing_from_its_turn_on() {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    let gitlab = bridge("gitlab");
    for (n, minute) in ["08:01", "08:02", "08:03"].iter().enumerate() {
        let report: PerItem<ScanReport> = serde_json::from_value(json!({
            "scan_id": format!("f{n}"), "scope": "c",
            "window": {"from": "2026-12-15T08:00:00Z", "to": format!("2026-12-15T{minute}:00Z")},
            "status": "failed", "events": 0,
            "started_at": format!("2026-12-15T{minute}:00Z"),
            "finished_at": format!("2026-12-15T{minute}:00Z"),
            "error": {"code": "unavailable", "message": "429"}
        }))
        .unwrap();
        store
            .ingest_scans(&gitlab, &[report], at(&format!("15T{minute}:00")))
            .unwrap();
    }
    store
        .set_bridge_enabled(&gitlab, false, at("15T09:00:00"))
        .unwrap();
    let out = store
        .set_bridge_enabled(&gitlab, true, at("15T10:00:00"))
        .unwrap()
        .unwrap();
    let id = one(&out.activity);
    let Some((first, Happened::Source { from, .. })) = sources(&store).into_iter().next() else {
        panic!()
    };
    assert_eq!(first, id);
    assert_eq!(from, at("15T10:00:00").into());
}

/// A failing scope dropped by a hello and declared again is failing from its new declaration:
/// its failed reports from before don't date it.
#[test]
fn a_failing_scope_declared_again_is_failing_from_its_declaration() {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    let gitlab = bridge("gitlab");
    for (n, minute) in ["08:01", "08:02", "08:03"].iter().enumerate() {
        let report: PerItem<ScanReport> = serde_json::from_value(json!({
            "scan_id": format!("f{n}"), "scope": "c",
            "window": {"from": "2026-12-15T08:00:00Z", "to": format!("2026-12-15T{minute}:00Z")},
            "status": "failed", "events": 0,
            "started_at": format!("2026-12-15T{minute}:00Z"),
            "finished_at": format!("2026-12-15T{minute}:00Z"),
            "error": {"code": "unavailable", "message": "429"}
        }))
        .unwrap();
        store
            .ingest_scans(&gitlab, &[report], at(&format!("15T{minute}:00")))
            .unwrap();
    }
    let hello = |scopes: &[(&str, &str)]| hello_with("gitlab", world_kinds("gitlab"), scopes);
    store
        .set_hello(&gitlab, &hello(&[("d", "d")]), at("15T09:00:00"))
        .unwrap();
    let out = store
        .set_hello(&gitlab, &hello(&[("c", "c")]), at("15T10:00:00"))
        .unwrap();
    let id = one(&out.activity);
    let Some((first, Happened::Source { from, until, .. })) = sources(&store).into_iter().next()
    else {
        panic!()
    };
    assert_eq!((first, from, until), (id, at("15T10:00:00").into(), None));
}

/// QA 22b0674 (b): a lapse row that can't be read doesn't keep the bridge off. Its source is
/// left as it was and named in `unread`; another error still fails the turn-on.
#[test]
fn a_lapse_that_can_t_be_read_never_blocks_a_turn_on() {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    let gitlab = bridge("gitlab");
    one(&store.wake(after(at("15T08:15:00"), 1)).unwrap().activity);
    store
        .set_bridge_enabled(&gitlab, false, at("15T09:00:00"))
        .unwrap();
    // A second scope after c must still be synced when c's lapse is unreadable.
    store
        .set_hello(
            &gitlab,
            &hello_with("gitlab", world_kinds("gitlab"), &[("c", "c"), ("d", "d")]),
            at("15T09:01:00"),
        )
        .unwrap();
    // Caught up while off: fresh at the turn-on, so its sync would set its time to go stale
    // before it reads the lapse.
    complete(
        &mut store,
        "gitlab",
        "s1",
        at("15T08:00:00"),
        at("15T09:55:00"),
        at("15T09:55:00"),
    );
    store
        .conn
        .execute_batch(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE lapses SET lag = 'late';
             PRAGMA ignore_check_constraints = OFF;",
        )
        .unwrap();
    let watched_since = |store: &Store| -> i64 {
        store
            .conn
            .query_row(
                "SELECT watched_since FROM bridges WHERE bridge_id = 'gitlab'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    // Another error: the turn-on fails whole.
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER boom BEFORE UPDATE OF stale_at ON scopes
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
    assert!(
        store
            .set_bridge_enabled(&gitlab, true, at("15T09:30:00"))
            .is_err()
    );
    assert!(!store.bridges().unwrap()[0].enabled);
    assert_eq!(
        watched_since(&store),
        at("15T08:00:00").as_nanosecond() as i64
    );
    store.conn.execute_batch("DROP TRIGGER boom").unwrap();

    let out = store
        .set_bridge_enabled(&gitlab, true, at("15T10:00:00"))
        .unwrap()
        .unwrap();
    assert!(store.bridges().unwrap()[0].enabled);
    assert_eq!(
        watched_since(&store),
        at("15T10:00:00").as_nanosecond() as i64
    );
    assert_eq!(out.unread.len(), 1, "{out:?}");
    assert!(out.unread[0].starts_with("lapses: gitlab/c: "), "{out:?}");
    assert!(out.activity.is_empty(), "{out:?}");
    let stale_at: Option<i64> = store
        .conn
        .query_row("SELECT stale_at FROM scopes WHERE scope = 'c'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stale_at, None, "left as it was");
    assert_eq!(
        wake_at(&store),
        Some(after(at("15T10:15:00"), 1).into()),
        "d was synced"
    );
}

/// Only a turn from off to on moves `watched_since`: turned on while on, nothing changes.
#[test]
fn turned_on_while_on_is_no_turn_on() {
    let mut store = Store::open_in_memory().unwrap();
    registered(&mut store, "gitlab", at("15T08:00:00"));
    let out = store
        .set_bridge_enabled(&bridge("gitlab"), true, at("15T08:10:00"))
        .unwrap()
        .unwrap();
    assert!(out.activity.is_empty());
    assert_eq!(wake_at(&store), Some(after(at("15T08:15:00"), 1).into()));
    let id = one(&store.wake(after(at("15T08:15:00"), 1)).unwrap().activity);
    assert_eq!(
        sources(&store),
        [(
            id,
            source(
                "gitlab",
                Some("c"),
                Lag::Stale,
                at("15T08:15:00"),
                None,
                false
            )
        )]
    );
}

/// V14 scheduled from complete coverage even when it ended before the scope was declared.
/// The first wake after migration must move that early timer forward in one call.
#[test]
fn an_early_v14_wake_moves_to_the_declarations_deadline_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    let declared = at("15T10:00:00");
    let old = after(at("15T10:05:00"), 1);
    let new = after(at("15T10:15:00"), 1);
    {
        let mut store = Store::open(&path).unwrap();
        registered(&mut store, "gitlab", declared);
        complete(
            &mut store,
            "gitlab",
            "s1",
            at("15T09:00:00"),
            at("15T09:50:00"),
            declared,
        );
        store
            .conn
            .execute_batch(super::wire_migration::UNDO_V16)
            .unwrap();
        store.conn.execute_batch(UNDO_V15).unwrap();
        // V14 used 09:50 + three five-minute intervals + 1 ns.
        store
            .conn
            .execute(
                "UPDATE scopes SET stale_at = ?1",
                [old.as_nanosecond() as i64],
            )
            .unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    assert_eq!(wake_at(&store), Some(old.into()));
    let now = at("15T10:06:00");
    assert!(store.wake(now).unwrap().activity.is_empty());
    assert_eq!(wake_at(&store), Some(new.into()));
    assert!(sources(&store).is_empty());
    assert!(behind(&store, now).is_empty());
    let id = one(&store.wake(new).unwrap().activity);
    assert_eq!(wake_at(&store), None);
    assert_eq!(
        sources(&store),
        [(
            id,
            source(
                "gitlab",
                Some("c"),
                Lag::Stale,
                at("15T10:15:00"),
                None,
                false
            )
        )]
    );
}

/// A V14 folder: each bridge watched since its registration, and every scope's time to go stale
/// as it was, fresh, stale with its lapse, broken, on events only, or of a bridge turned off.
#[test]
fn a_version_14_database_is_watched_since_each_registration() {
    use rusqlite::Connection;

    use super::workstreams_migration::{columns, rows, schema, tables};
    use crate::store::schema::MIGRATIONS;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    {
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        registered(&mut store, "github", at("15T09:50:00"));
        for id in ["slack", "gitlab", "splunk"] {
            store
                .set_hello(
                    &bridge(id),
                    &hello_with(id, world_kinds(id), &[("c", "c")]),
                    at("15T08:00:00"),
                )
                .unwrap();
        }
        complete(
            &mut store,
            "slack",
            "s1",
            at("15T08:00:00"),
            at("15T09:50:00"),
            at("15T09:50:00"),
        );
        for (n, minute) in ["09:01", "09:02", "09:03"].iter().enumerate() {
            let report: PerItem<ScanReport> = serde_json::from_value(json!({
                "scan_id": format!("f{n}"), "scope": "c",
                "window": {"from": "2026-12-15T08:00:00Z",
                           "to": format!("2026-12-15T{minute}:00Z")},
                "status": "failed", "events": 0,
                "started_at": format!("2026-12-15T{minute}:00Z"),
                "finished_at": format!("2026-12-15T{minute}:00Z"),
                "error": {"code": "unavailable", "message": "429"}
            }))
            .unwrap();
            store
                .ingest_scans(&bridge("splunk"), &[report], at(&format!("15T{minute}:00")))
                .unwrap();
        }
        store
            .set_bridge_enabled(&bridge("jira"), false, at("15T09:30:00"))
            .unwrap();
        assert!(!store.wake(at("15T10:00:00")).unwrap().activity.is_empty());
    }

    let mut kept = Vec::new();
    let stale_at = |conn: &Connection| -> Vec<(String, Option<i64>)> {
        conn.prepare("SELECT bridge_id, stale_at FROM scopes ORDER BY bridge_id, scope")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let before = {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::wire_migration::UNDO_V16).unwrap();
        conn.execute_batch(UNDO_V15).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..14] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            kept.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
        stale_at(&conn)
    };
    assert_eq!(
        before.iter().filter(|(_, at)| at.is_some()).count(),
        2,
        "github and slack fresh, with times to go stale: {before:?}"
    );
    assert!(
        kept.iter().any(|(t, _, r)| t == "lapses" && r.len() == 2),
        "gitlab stale and splunk failing"
    );

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    for (table, cols, rows_before) in &kept {
        assert_eq!(
            &rows(store.connection(), table, cols),
            rows_before,
            "{table}"
        );
    }
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(schema(store.connection()), schema(fresh.connection()));
    assert_eq!(stale_at(store.connection()), before);
    let unequal: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM bridges WHERE watched_since != created_at",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unequal, 0);
    // And the times stand as health now works them out.
    let mut store = store;
    let named = store
        .set_hello(
            &bridge("slack"),
            &hello_with("slack", world_kinds("slack"), &[("c", "c")]),
            at("15T10:00:00"),
        )
        .unwrap();
    assert!(named.activity.is_empty());
    assert_eq!(stale_at(store.connection()), before);
}
