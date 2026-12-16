use jiff::SignedDuration;

use super::super::triage::after;
use super::*;
use crate::store::{StoredTriage, TRIAGE_KEPT_NS, TriageWrite};

fn write(at: jiff::Timestamp, through: i64, events: &[i64]) -> TriageWrite {
    TriageWrite {
        at: at.into(),
        through,
        events: events.to_vec(),
        record: format!(r#"{{"through":{through}}}"#),
    }
}

fn seqs(store: &Store, cursor: i64, limit: u32) -> Vec<i64> {
    store
        .events_after(cursor, limit)
        .unwrap()
        .into_iter()
        .map(|(seq, _)| seq)
        .collect()
}

fn records(store: &Store) -> i64 {
    store
        .connection()
        .query_row("SELECT count(*) FROM triage_records", [], |row| row.get(0))
        .unwrap()
}

/// A fresh store has no cursor; the first start begins at the newest event, so nothing of the
/// past is triaged; a later start keeps it.
#[test]
fn the_intake_begins_at_the_newest_event() {
    let mut empty = Store::open_in_memory().unwrap();
    assert_eq!(empty.intake_cursor().unwrap(), None);
    assert_eq!(empty.begin_intake().unwrap(), 0);
    assert_eq!(empty.intake_cursor().unwrap(), Some(0));

    let mut store = Store::open_in_memory().unwrap();
    let past = messages(&mut store, 0, 3);
    assert_eq!(store.intake_cursor().unwrap(), None);
    assert_eq!(store.begin_intake().unwrap(), past[2]);
    assert!(seqs(&store, past[2], 10).is_empty());
    let new = messages(&mut store, 3, 2);
    assert_eq!(store.begin_intake().unwrap(), past[2]);
    assert_eq!(seqs(&store, past[2], 10), new);
}

/// The cursor moves only with its record: to the end of what the batch read, also past the
/// events the rules dropped, so none is read again.
#[test]
fn the_cursor_moves_with_its_record_past_what_was_read() {
    let mut store = Store::open_in_memory().unwrap();
    let start = store.begin_intake().unwrap();
    let s = messages(&mut store, 0, 8);
    assert_eq!(seqs(&store, start, 3), &s[..3]);
    // The rules dropped all three: an empty record, and the cursor past them.
    store.record_triage(&write(j("10:00"), s[2], &[])).unwrap();
    assert_eq!(store.intake_cursor().unwrap(), Some(s[2]));
    assert_eq!(seqs(&store, s[2], 3), &s[3..6]);
    // Two went to the model, the tail dropped: the cursor at the end of what was read.
    store
        .record_triage(&write(j("10:01"), s[5], &[s[3], s[4]]))
        .unwrap();
    assert_eq!(store.intake_cursor().unwrap(), Some(s[5]));
    assert_eq!(seqs(&store, s[5], 10), &s[6..]);
    assert_eq!(
        store.triage_records(t("00:00"), t("23:00"), 10).unwrap(),
        vec![
            StoredTriage {
                at: t("10:00"),
                after: start,
                through: s[2],
                events: vec![],
                record: format!(r#"{{"through":{}}}"#, s[2]),
            },
            StoredTriage {
                at: t("10:01"),
                after: s[2],
                through: s[5],
                events: vec![s[3], s[4]],
                record: format!(r#"{{"through":{}}}"#, s[5]),
            },
        ]
    );
}

/// Refused, and nothing written: no cursor yet; `through` at or behind it, or past the newest
/// event; an event outside what the batch read.
#[test]
fn a_record_that_would_go_back_is_refused() {
    let mut store = Store::open_in_memory().unwrap();
    let s = messages(&mut store, 0, 6);
    assert!(matches!(
        store.record_triage(&write(j("10:00"), s[0], &[])),
        Err(AgentsError::Conflict(_))
    ));
    assert_eq!(store.intake_cursor().unwrap(), None);
    store
        .connection()
        .execute(
            "INSERT INTO agent_intake (only, cursor) VALUES (1, ?1)",
            [s[2]],
        )
        .unwrap();
    for through in [s[2], s[1]] {
        assert!(matches!(
            store.record_triage(&write(j("10:00"), through, &[])),
            Err(AgentsError::Conflict(_))
        ));
    }
    for events in [vec![s[2]], vec![s[1]], vec![s[3], s[5]]] {
        assert!(matches!(
            store.record_triage(&write(j("10:00"), s[4], &events)),
            Err(AgentsError::Invalid { path: "events", .. })
        ));
    }
    // Past the newest event: it would skip events yet to come.
    assert!(matches!(
        store.record_triage(&write(j("10:00"), s[5] + 1, &[])),
        Err(AgentsError::Invalid {
            path: "through",
            ..
        })
    ));
    assert_eq!(store.intake_cursor().unwrap(), Some(s[2]));
    assert_eq!(records(&store), 0);
    store
        .record_triage(&write(j("10:00"), s[4], &[s[3], s[4]]))
        .unwrap();
    assert_eq!(store.intake_cursor().unwrap(), Some(s[4]));
}

/// A crash between the record and the cursor: the transaction rolls back, and both stay as
/// they were, so the batch is triaged again, once.
#[test]
fn a_crash_between_the_record_and_the_cursor_leaves_both() {
    let mut store = Store::open_in_memory().unwrap();
    let start = store.begin_intake().unwrap();
    let s = messages(&mut store, 0, 3);
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER crash BEFORE UPDATE ON agent_intake
             BEGIN SELECT RAISE(ABORT, 'the power went'); END;",
        )
        .unwrap();
    let err = store
        .record_triage(&write(j("10:00"), s[2], &[s[0]]))
        .unwrap_err();
    assert!(err.to_string().contains("the power went"), "{err}");
    assert_eq!(records(&store), 0);
    assert_eq!(store.intake_cursor().unwrap(), Some(start));
    assert_eq!(seqs(&store, start, 10), s);
}

/// A batch: in seq order, at most its limit (1 to 500) and its bytes, always the first.
#[test]
fn a_batch_is_bounded_and_in_order() {
    let mut store = Store::open_in_memory().unwrap();
    let s = messages(&mut store, 0, 10);
    assert_eq!(seqs(&store, 0, 3), &s[..3]);
    assert_eq!(seqs(&store, 0, 0), &s[..1]);
    assert_eq!(seqs(&store, 0, u32::MAX), s);
    assert_eq!(seqs(&store, s[9], 10), Vec::<i64>::new());
    let size: i64 = store
        .connection()
        .query_row(
            "SELECT length(CAST(event AS BLOB)) FROM events WHERE rowid = ?1",
            [s[0]],
            |row| row.get(0),
        )
        .unwrap();
    let two = usize::try_from(2 * size + 4).unwrap();
    let got: Vec<i64> = after(store.connection(), 0, 10, two)
        .unwrap()
        .into_iter()
        .map(|(seq, e)| {
            assert_eq!(e.event.id.as_str(), format!("slack:msg:c:{}", seq - s[0]));
            seq
        })
        .collect();
    assert_eq!(got, &s[..2]);
    let first: Vec<i64> = after(store.connection(), 0, 10, 0)
        .unwrap()
        .into_iter()
        .map(|(seq, _)| seq)
        .collect();
    assert_eq!(first, &s[..1]);
}

/// Records are kept 30 days: `wake` drops the older ones, a batch at a time, and `next_wake`
/// comes when the oldest is due.
#[test]
fn triage_records_are_kept_thirty_days() {
    let mut store = Store::open_in_memory().unwrap();
    store.begin_intake().unwrap();
    let s = messages(&mut store, 0, 3);
    let day0 = j("10:00");
    let kept = SignedDuration::from_nanos(TRIAGE_KEPT_NS);
    store.record_triage(&write(day0, s[0], &[s[0]])).unwrap();
    let later = day0 + SignedDuration::from_hours(24);
    store.record_triage(&write(later, s[1], &[s[1]])).unwrap();
    assert_eq!(store.next_wake().unwrap(), Some((day0 + kept).into()));
    store
        .wake(day0 + kept - SignedDuration::from_nanos(1))
        .unwrap();
    assert_eq!(records(&store), 2);
    store.wake(day0 + kept).unwrap();
    assert_eq!(records(&store), 1);
    assert_eq!(store.next_wake().unwrap(), Some((later + kept).into()));
    assert_eq!(
        store
            .triage_records(later.into(), (later + kept).into(), 10)
            .unwrap()
            .len(),
        1
    );
    store.wake(later + kept).unwrap();
    assert_eq!(records(&store), 0);
    assert_eq!(store.next_wake().unwrap(), None);
}

/// One wake drops at most 500; the next comes at once for the rest.
#[test]
fn a_wake_drops_old_records_in_batches() {
    let mut store = Store::open_in_memory().unwrap();
    store.begin_intake().unwrap();
    for seq in messages(&mut store, 0, 501) {
        store.record_triage(&write(j("10:00"), seq, &[])).unwrap();
    }
    let now = j("10:00") + SignedDuration::from_hours(24 * 31);
    store.wake(now).unwrap();
    assert_eq!(records(&store), 1);
    assert!(store.next_wake().unwrap().unwrap() <= now.into());
    store.wake(now).unwrap();
    assert_eq!(records(&store), 0);
}

/// Read for replay: by time, from inclusive to exclusive, oldest first, at most `limit`.
#[test]
fn records_are_read_by_time() {
    let mut store = Store::open_in_memory().unwrap();
    store.begin_intake().unwrap();
    let s = messages(&mut store, 0, 4);
    for (i, at) in ["10:00", "10:01", "10:02", "10:03"].into_iter().enumerate() {
        store.record_triage(&write(j(at), s[i], &[s[i]])).unwrap();
    }
    let at = |r: Vec<StoredTriage>| r.into_iter().map(|r| r.at).collect::<Vec<_>>();
    assert_eq!(
        at(store.triage_records(t("10:01"), t("10:03"), 10).unwrap()),
        [t("10:01"), t("10:02")]
    );
    assert_eq!(
        at(store.triage_records(t("10:00"), t("11:00"), 2).unwrap()),
        [t("10:00"), t("10:01")]
    );
}
