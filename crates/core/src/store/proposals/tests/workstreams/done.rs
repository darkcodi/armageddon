//! The board's foot (V46): workstreams done this week, counted from Monday 00:00.

use super::*;
use crate::store::proposals::workstreams::done::{next, next_week, week_start};
use jiff::tz::TimeZone;

fn at(text: &str) -> jiff::Timestamp {
    text.parse().unwrap()
}

fn wire(text: &str) -> Timestamp {
    at(text).into()
}

/// Tuesday 2026-12-15's week, in UTC: it began on Monday the 14th.
const MONDAY: &str = "2026-12-14T00:00:00Z";
const NEXT_MONDAY: &str = "2026-12-21T00:00:00Z";

fn set(store: &mut Store, ws: &WorkstreamId, state: WorkstreamState, now: jiff::Timestamp) {
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws.clone(),
                state,
            },
            now,
        )
        .unwrap();
}

fn done_at(store: &Store, ws: &WorkstreamId) -> Option<i64> {
    store
        .connection()
        .query_row(
            "SELECT done_at FROM workstreams WHERE id=?1",
            [ws.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

fn done(store: &Store) -> Option<(u32, Timestamp)> {
    store
        .workstreams(&ListWorkstreams::default())
        .unwrap()
        .done
        .map(|d| (d.count, d.since))
}

/// A store counting in UTC, started on Tuesday at 09:00.
fn started() -> Store {
    let mut store = world();
    store.set_zone(TimeZone::UTC);
    // The first week changes nothing shown.
    assert!(!store.resume(t("09:00")).unwrap().board);
    assert_eq!(done(&store), Some((0, wire(MONDAY))));
    store
}

#[test]
fn done_at_is_set_on_done_kept_when_archived_and_cleared_when_reopened() {
    let mut store = started();
    let ws = new_ws(&mut store, "PAY-42", &[], t("08:00"));
    set(&mut store, &ws, WorkstreamState::Doing, t("09:00"));
    assert_eq!(done_at(&store, &ws), None);
    set(&mut store, &ws, WorkstreamState::Done, t("10:00"));
    assert_eq!(done_at(&store, &ws), Some(now_ns(t("10:00")).unwrap()));
    // Archiving a finished card doesn't unfinish it.
    set(&mut store, &ws, WorkstreamState::Archived, t("11:00"));
    assert_eq!(done_at(&store, &ws), Some(now_ns(t("10:00")).unwrap()));
    assert_eq!(done(&store).unwrap().0, 1);
    for (back, done, then) in [
        (WorkstreamState::Next, "12:00", "12:10"),
        (WorkstreamState::Doing, "12:20", "12:30"),
        (WorkstreamState::Waiting, "12:40", "12:50"),
    ] {
        set(&mut store, &ws, WorkstreamState::Done, t(done));
        assert_eq!(done_at(&store, &ws), Some(now_ns(t(done)).unwrap()));
        set(&mut store, &ws, back, t(then));
        assert_eq!(done_at(&store, &ws), None, "{back:?}");
    }
    // Archived straight from doing: never done.
    set(&mut store, &ws, WorkstreamState::Doing, t("13:00"));
    set(&mut store, &ws, WorkstreamState::Archived, t("13:30"));
    assert_eq!(done_at(&store, &ws), None);
    assert_eq!(done(&store).unwrap().0, 0);
    // Done again keeps the first time.
    let other = new_ws(&mut store, "PAY-43", &[], t("08:00"));
    set(&mut store, &other, WorkstreamState::Done, t("14:00"));
    set(&mut store, &other, WorkstreamState::Done, t("15:00"));
    assert_eq!(done_at(&store, &other), Some(now_ns(t("14:00")).unwrap()));
    // One made done.
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES ('ws_made', 'Made', 'done', ?1, ?1)",
            [now_ns(t("16:00")).unwrap()],
        )
        .unwrap();
    assert_eq!(done(&store), Some((2, wire(MONDAY))));
}

#[test]
fn the_count_starts_at_this_weeks_monday() {
    let mut store = world();
    store.set_zone(TimeZone::UTC);
    let ws = new_ws(&mut store, "PAY-42", &[], at("2026-12-01T08:00:00Z"));
    // No week before the store's start.
    assert_eq!(done(&store), None);
    let last_week = at("2026-12-13T23:59:59.999999999Z");
    set(&mut store, &ws, WorkstreamState::Done, last_week);
    let monday = new_ws(&mut store, "PAY-43", &[], at("2026-12-01T08:00:00Z"));
    set(&mut store, &monday, WorkstreamState::Done, at(MONDAY));
    // Something done and no week: due at once.
    assert_eq!(
        store.next_wake().unwrap(),
        Some(crate::store::time::from_ns(i64::MIN))
    );
    store.wake(t("09:00")).unwrap();
    assert_eq!(done(&store), Some((1, wire(MONDAY))));
    // Every workstream, shown or not.
    let all = store
        .workstreams(&ListWorkstreams { include_done: true })
        .unwrap();
    assert_eq!(all.done.map(|d| d.count), Some(1));
}

#[test]
fn a_new_week_wakes_the_store_only_while_something_is_counted() {
    let mut store = started();
    assert_eq!(next(store.connection(), &TimeZone::UTC).unwrap(), None);
    assert_eq!(store.next_wake().unwrap(), None);
    let ws = new_ws(&mut store, "PAY-42", &[], t("08:00"));
    set(&mut store, &ws, WorkstreamState::Done, t("10:00"));
    assert_eq!(store.next_wake().unwrap(), Some(wire(NEXT_MONDAY)));
    // Not yet.
    let early = store.wake(at("2026-12-20T23:59:59.999999999Z")).unwrap();
    assert!(!early.board);
    let out = store.wake(at(NEXT_MONDAY)).unwrap();
    assert!(out.board);
    assert_eq!(done(&store), Some((0, wire(NEXT_MONDAY))));
    assert_eq!(store.next_wake().unwrap(), None);
    assert!(!store.wake(at(NEXT_MONDAY)).unwrap().board);
    // A restart in the same week changes nothing.
    assert!(!store.resume(at("2026-12-22T09:00:00Z")).unwrap().board);
}

#[test]
fn a_zone_changed_since_never_moves_the_week_back() {
    let mut store = started();
    // Fourteen hours ahead it's Tuesday 23:00, and that week began at 10:00 UTC on the 13th:
    // earlier than the week counted, so it stays.
    store.set_zone(TimeZone::posix("<+14>-14").unwrap());
    assert!(!store.wake(t("09:00")).unwrap().board);
    assert_eq!(done(&store).unwrap().1, wire(MONDAY));
    // Twelve hours behind it's still Monday 21:00, a week that began at 12:00 UTC: later, so
    // the week moves to it.
    store.set_zone(TimeZone::posix("<-12>12").unwrap());
    assert!(store.wake(t("09:00")).unwrap().board);
    assert_eq!(done(&store).unwrap().1, wire("2026-12-14T12:00:00Z"));
    // Back to UTC, its Monday 00:00 is earlier again: no move.
    store.set_zone(TimeZone::UTC);
    assert!(!store.wake(t("10:00")).unwrap().board);
    assert_eq!(done(&store).unwrap().1, wire("2026-12-14T12:00:00Z"));
    assert!(store.wake(at(NEXT_MONDAY)).unwrap().board);
    assert_eq!(done(&store).unwrap().1, wire(NEXT_MONDAY));
}

#[test]
fn a_week_begins_at_monday_00_00_in_the_zone_across_its_clock_changes() {
    let new_york = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    assert_eq!(
        week_start(t("09:00"), &new_york),
        Some(at("2026-12-14T05:00:00Z"))
    );
    // Monday 00:00 itself begins its week; a moment before is the week before.
    let monday = at("2026-12-14T05:00:00Z");
    assert_eq!(week_start(monday, &new_york), Some(monday));
    assert_eq!(
        week_start(at("2026-12-14T04:59:59Z"), &new_york),
        Some(at("2026-12-07T05:00:00Z"))
    );
    assert_eq!(
        next_week(monday, &new_york),
        Some(at("2026-12-21T05:00:00Z"))
    );
    // A zone whose clocks change at Monday midnight: forward on 2027-03-08, so that Monday
    // begins at 01:00 (UTC-2); back on 2027-11-01 at 01:00 to 00:00, so it begins at the first
    // 00:00 (still UTC-2).
    let zone = TimeZone::posix("<-03>3<-02>,M3.2.1/0,M11.1.1/1").unwrap();
    let skipped = at("2027-03-08T03:00:00Z");
    assert_eq!(next_week(at("2027-03-01T03:00:00Z"), &zone), Some(skipped));
    assert_eq!(week_start(skipped, &zone), Some(skipped));
    assert_eq!(week_start(at("2027-03-09T12:00:00Z"), &zone), Some(skipped));
    let repeated = at("2027-11-01T02:00:00Z");
    assert_eq!(next_week(at("2027-10-25T02:00:00Z"), &zone), Some(repeated));
    // Inside the repeated hour, the second 00:30 too, the week is the one begun at the first.
    assert_eq!(
        week_start(at("2027-11-01T03:30:00Z"), &zone),
        Some(repeated)
    );
    assert_eq!(next_week(repeated, &zone), Some(at("2027-11-08T03:00:00Z")));
}

#[test]
fn v46_counts_what_was_already_done() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    {
        let store = Store::open(&path).unwrap();
        store
            .connection()
            .execute_batch(super::super::wire_migration::UNDO_V46)
            .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO workstreams (id, title, state, created_at, updated_at)
                 VALUES ('ws_old', 'Old', 'done', ?1, ?2), ('ws_was', 'Was', 'archived', ?1, ?2)",
                params![now_ns(t("08:00")).unwrap(), now_ns(t("10:00")).unwrap()],
            )
            .unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    store.set_zone(TimeZone::UTC);
    store.resume(t("11:00")).unwrap();
    // Archived before V46: whether it was ever done isn't known.
    assert_eq!(done(&store), Some((1, wire(MONDAY))));
}

#[test]
fn the_started_line_query_uses_its_index() {
    let store = world();
    let plan: Vec<String> = store
        .connection()
        .prepare(
            "EXPLAIN QUERY PLAN SELECT cause FROM proposals WHERE state_name = 'accepted'
             AND json_extract(state, '$.workstream') = ?1 AND cause IS NOT NULL LIMIT 1",
        )
        .unwrap()
        .query_map(["ws_x"], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|p| p.contains("USING INDEX proposals_started (<expr>=?)")),
        "{plan:?}"
    );
}
