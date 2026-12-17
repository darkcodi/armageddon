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
        .map(|e| e.seq)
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
        .map(|e| {
            assert_eq!(
                e.event.event.id.as_str(),
                format!("slack:msg:c:{}", e.seq - s[0])
            );
            e.seq
        })
        .collect();
    assert_eq!(got, &s[..2]);
    let first: Vec<i64> = after(store.connection(), 0, 10, 0)
        .unwrap()
        .into_iter()
        .map(|e| e.seq)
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

/// One slack event, as JSON, ingested at `at`.
fn send(store: &mut Store, event: serde_json::Value, at: &str) {
    messages(store, 0, 0);
    let event: armageddon_proto::Event = serde_json::from_value(event).unwrap();
    let (response, _) = store
        .ingest_events(
            &armageddon_proto::BridgeId::try_from("slack").unwrap(),
            &[armageddon_proto::PerItem::Valid(event)],
            j(at),
        )
        .unwrap();
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
}

fn message(id: &str, occurred: &str, scope: Option<&str>, text: &str) -> serde_json::Value {
    let mut event = json!({
        "id": id, "kind": "message.channel", "occurred_at": format!("2026-12-15T{occurred}:00Z"),
        "subject": id, "text": text
    });
    match scope {
        Some(scope) => event["scope"] = scope.into(),
        None => event["request_id"] = "req_01JFQ000000000000000000001".into(),
    }
    event
}

/// What the intake reads after `cursor`, by id: its seq, and the event's text.
fn read(store: &Store, cursor: i64) -> Vec<(i64, String, String)> {
    store
        .events_after(cursor, 100)
        .unwrap()
        .into_iter()
        .map(|e| {
            let text = e
                .event
                .event
                .text
                .map(|t| t.as_str().to_owned())
                .unwrap_or_default();
            (e.seq, e.event.event.id.as_str().to_owned(), text)
        })
        .collect()
}

/// An edit after the intake passed an event is read again, once, with its newest content and a
/// higher seq than any before it; so is a deletion. A duplicate is not read again.
#[test]
fn a_new_revision_of_an_event_takes_a_new_seq() {
    let mut store = Store::open_in_memory().unwrap();
    send(
        &mut store,
        message("slack:msg:c:a", "09:00", Some("c"), "one"),
        "09:00",
    );
    send(
        &mut store,
        message("slack:msg:c:b", "09:01", Some("c"), "two"),
        "09:01",
    );
    let cursor = store.begin_intake().unwrap();
    assert!(read(&store, cursor).is_empty());

    // A duplicate: refreshed silently, not read again.
    send(
        &mut store,
        message("slack:msg:c:a", "09:00", Some("c"), "one"),
        "09:02",
    );
    assert!(read(&store, cursor).is_empty());

    // Two edits after the cursor: read once, with the newest words.
    send(
        &mut store,
        message("slack:msg:c:a", "09:00", Some("c"), "one, edited"),
        "09:03",
    );
    let once = read(&store, cursor);
    assert_eq!(once.len(), 1);
    assert!(once[0].0 > cursor);
    send(
        &mut store,
        message("slack:msg:c:a", "09:00", Some("c"), "one, again"),
        "09:04",
    );
    let twice = read(&store, cursor);
    assert_eq!(twice.len(), 1);
    assert_eq!(
        (twice[0].1.as_str(), twice[0].2.as_str()),
        ("slack:msg:c:a", "one, again")
    );
    assert!(twice[0].0 > once[0].0);

    // A deletion is read again, deleted.
    let mut gone = message("slack:msg:c:b", "09:01", Some("c"), "two");
    gone["deleted"] = true.into();
    send(&mut store, gone, "09:05");
    let after = store.events_after(twice[0].0, 10).unwrap();
    assert_eq!(after.len(), 1);
    assert!(after[0].event.event.deleted);
    assert!(after[0].seq > twice[0].0);

    // Past the newest change seq is refused; at it, the cursor moves.
    let through = after[0].seq;
    assert!(
        store
            .record_triage(&write(j("10:00"), through + 1, &[]))
            .is_err()
    );
    store
        .record_triage(&write(j("10:00"), through, &[]))
        .unwrap();
    assert!(read(&store, through).is_empty());
    // The intake's first start begins at the newest change, not the newest rowid.
    let mut fresh = Store::open_in_memory().unwrap();
    send(
        &mut fresh,
        message("slack:msg:c:a", "09:00", Some("c"), "one"),
        "09:00",
    );
    send(
        &mut fresh,
        message("slack:msg:c:b", "09:01", Some("c"), "two"),
        "09:01",
    );
    send(
        &mut fresh,
        message("slack:msg:c:a", "09:00", Some("c"), "one, edited"),
        "09:02",
    );
    assert_eq!(fresh.begin_intake().unwrap(), 3);
}

/// History: before its scope was declared, or, with no scope or one no longer declared, before
/// its bridge was added (its first turn-on). A late event after that is not.
#[test]
fn an_event_from_before_its_scope_or_bridge_is_history() {
    let mut store = Store::open_in_memory().unwrap();
    messages(&mut store, 0, 0);
    // Slack was added at 08:00 with `c`; `d` is declared at 10:00.
    let hello = serde_json::from_value(json!({
        "protocol": "1.0", "bridge": {"name": "slack", "version": "1"},
        "base_url": "http://127.0.0.1:47900", "system": "slack", "state": "ok",
        "scopes": [{"id": "c", "label": "c", "kind": "channel"},
                   {"id": "d", "label": "d", "kind": "channel"}],
        "event_kinds": [], "action_kinds": [], "request_kinds": [{"kind": "test.ping"}]
    }))
    .unwrap();
    let slack = armageddon_proto::BridgeId::try_from("slack").unwrap();
    store.set_hello(&slack, &hello, j("10:00")).unwrap();
    let cursor = store.begin_intake().unwrap();
    for (id, occurred, scope) in [
        ("slack:msg:c:early", "07:59", Some("c")),
        ("slack:msg:c:late", "08:01", Some("c")),
        ("slack:msg:c:at", "08:00", Some("c")),
        ("slack:msg:d:early", "09:59", Some("d")),
        ("slack:msg:d:late", "10:01", Some("d")),
        ("slack:msg:x:early", "07:59", Some("x")),
        ("slack:msg:x:late", "08:01", Some("x")),
        ("slack:msg:r:early", "07:59", None),
        ("slack:msg:r:late", "08:01", None),
    ] {
        send(&mut store, message(id, occurred, scope, "hi"), "11:00");
    }
    let history: Vec<(String, bool)> = store
        .events_after(cursor, 100)
        .unwrap()
        .into_iter()
        .map(|e| (e.event.event.id.as_str().to_owned(), e.history))
        .collect();
    let expected: Vec<(String, bool)> = [
        ("slack:msg:c:early", true),
        ("slack:msg:c:late", false),
        ("slack:msg:c:at", false),
        ("slack:msg:d:early", true),
        ("slack:msg:d:late", false),
        ("slack:msg:x:early", true),
        ("slack:msg:x:late", false),
        ("slack:msg:r:early", true),
        ("slack:msg:r:late", false),
    ]
    .into_iter()
    .map(|(id, h)| (id.to_owned(), h))
    .collect();
    assert_eq!(history, expected);
}

/// History by the bridge's turn-on: what came while it was off, backfilled after the person
/// turned it on a day later, is history; an event after the turn-on is not. A daemon that was
/// down is no turn-off: its late event is triaged.
#[test]
fn what_came_while_a_bridge_was_off_is_history() {
    let mut store = Store::open_in_memory().unwrap();
    messages(&mut store, 0, 0);
    let slack = armageddon_proto::BridgeId::try_from("slack").unwrap();
    let at = |day: u8, hm: &str| format!("2026-12-{day}T{hm}:00Z");
    let on_day = |id: &str, day: u8, hm: &str| {
        let mut event = message(id, "00:00", Some("c"), "hi");
        event["occurred_at"] = at(day, hm).into();
        event
    };
    let read = |store: &Store, cursor: i64| -> Vec<(String, bool)> {
        store
            .events_after(cursor, 100)
            .unwrap()
            .into_iter()
            .map(|e| (e.event.event.id.as_str().to_owned(), e.history))
            .collect()
    };

    // The daemon was down 08:30 to 08:55: its bridge's event of 08:40 comes late.
    let cursor = store.begin_intake().unwrap();
    send(&mut store, on_day("slack:msg:c:down", 15, "08:40"), "08:55");
    assert_eq!(
        read(&store, cursor),
        [("slack:msg:c:down".to_owned(), false)]
    );
    let cursor = store.events_after(cursor, 100).unwrap()[0].seq;

    // Off at 09:00 on the 15th, on at 09:00 on the 16th, then the day backfilled.
    store
        .set_bridge_enabled(&slack, false, at(15, "09:00").parse().unwrap())
        .unwrap();
    store
        .set_bridge_enabled(&slack, true, at(16, "09:00").parse().unwrap())
        .unwrap();
    for (id, day, hm) in [
        ("slack:msg:c:off1", 15, "09:01"),
        ("slack:msg:c:off2", 16, "08:59"),
        ("slack:msg:c:after", 16, "09:00"),
        ("slack:msg:c:later", 16, "09:05"),
    ] {
        send(&mut store, on_day(id, day, hm), "10:00");
    }
    let expected: Vec<(String, bool)> = [
        ("slack:msg:c:off1", true),
        ("slack:msg:c:off2", true),
        ("slack:msg:c:after", false),
        ("slack:msg:c:later", false),
    ]
    .into_iter()
    .map(|(id, h)| (id.to_owned(), h))
    .collect();
    assert_eq!(read(&store, cursor), expected);

    // Turned on while on: no turn-on, nothing moves.
    store
        .set_bridge_enabled(&slack, true, at(16, "12:00").parse().unwrap())
        .unwrap();
    assert_eq!(read(&store, cursor), expected);
}

/// Answered: one of yours in its subject, on its bridge, after it, and not deleted.
#[test]
fn an_event_is_answered_by_your_later_reply_in_its_subject() {
    let mut store = Store::open_in_memory().unwrap();
    messages(&mut store, 0, 0);
    let cursor = store.begin_intake().unwrap();
    let mine = |id: &str, subject: &str, occurred: &str, deleted: bool| {
        let mut event = message(id, occurred, Some("c"), "mine");
        event["subject"] = subject.into();
        event["actor"] = json!({"id": "U0ME", "name": "me", "is_me": true});
        event["deleted"] = deleted.into();
        event
    };
    send(
        &mut store,
        message("slack:msg:c:asked", "09:30", Some("c"), "?"),
        "09:30",
    );
    send(
        &mut store,
        message("slack:msg:c:before", "09:30", Some("c"), "?"),
        "09:30",
    );
    send(
        &mut store,
        mine("slack:msg:c:early", "slack:msg:c:before", "09:29", false),
        "09:31",
    );
    send(
        &mut store,
        message("slack:msg:c:elsewhere", "09:30", Some("c"), "?"),
        "09:30",
    );
    send(
        &mut store,
        mine("slack:msg:c:other", "slack:msg:c:asked2", "09:40", false),
        "09:40",
    );
    send(
        &mut store,
        message("slack:msg:c:deleted", "09:30", Some("c"), "?"),
        "09:30",
    );
    send(
        &mut store,
        mine("slack:msg:c:gone", "slack:msg:c:deleted", "09:40", true),
        "09:40",
    );
    send(
        &mut store,
        mine("slack:msg:c:reply", "slack:msg:c:asked", "09:40", false),
        "09:40",
    );
    // At the same time is not after; a later message by someone else is no answer.
    send(
        &mut store,
        message("slack:msg:c:same", "09:30", Some("c"), "?"),
        "09:30",
    );
    send(
        &mut store,
        mine("slack:msg:c:at", "slack:msg:c:same", "09:30", false),
        "09:41",
    );
    send(
        &mut store,
        message("slack:msg:c:theirs", "09:30", Some("c"), "?"),
        "09:30",
    );
    let mut later = message("slack:msg:c:later", "09:45", Some("c"), "me too");
    later["subject"] = "slack:msg:c:theirs".into();
    later["actor"] = json!({"id": "U0DANA", "name": "dana"});
    send(&mut store, later, "09:45");
    let answered: Vec<(String, bool)> = store
        .events_after(cursor, 100)
        .unwrap()
        .into_iter()
        .filter(|e| e.event.event.actor.is_none())
        .map(|e| (e.event.event.id.as_str().to_owned(), e.answered))
        .collect();
    assert_eq!(
        answered,
        vec![
            ("slack:msg:c:asked".to_owned(), true),
            ("slack:msg:c:before".to_owned(), false),
            ("slack:msg:c:elsewhere".to_owned(), false),
            ("slack:msg:c:deleted".to_owned(), false),
            ("slack:msg:c:same".to_owned(), false),
            ("slack:msg:c:theirs".to_owned(), false),
        ]
    );
}

/// The workstream an event is linked to: an open one before a done one, then the one updated
/// last, then the newest link.
#[test]
fn an_event_carries_its_workstream() {
    let mut store = Store::open_in_memory().unwrap();
    let s = messages(&mut store, 0, 4);
    let done = workstream(&store, 1, "Done one", "done");
    let open = workstream(&store, 2, "Open one", "doing");
    let newer = workstream(&store, 3, "Newer one", "waiting");
    let fourth = workstream(&store, 4, "Fourth one", "next");
    let conn = store.connection();
    for (w, at) in [(&done, 9), (&newer, 5)] {
        conn.execute(
            "UPDATE workstreams SET updated_at = ?2 WHERE id = ?1",
            params![w.as_str(), at],
        )
        .unwrap();
    }
    let link = |w: &WorkstreamId, event: i64, arrived: i64| {
        conn.execute(
            "INSERT INTO workstream_events (workstream_id, event, occurred_at, arrived_at)
             VALUES (?1, ?2, 0, ?3)",
            params![w.as_str(), event, arrived],
        )
        .unwrap();
    };
    // s[0]: an open one before a done one updated later.
    link(&done, s[0], 2);
    link(&open, s[0], 1);
    // s[1]: of two open, the one updated last, though linked first.
    link(&newer, s[1], 1);
    link(&open, s[1], 2);
    // s[2]: of two open updated at once, the newest link.
    link(&open, s[2], 1);
    link(&fourth, s[2], 2);
    // s[3]: a done one alone.
    link(&done, s[3], 1);
    let titles: Vec<Option<String>> = store
        .events_after(0, 10)
        .unwrap()
        .into_iter()
        .map(|e| e.workstream.map(|w| w.title))
        .collect();
    assert_eq!(
        titles,
        ["Open one", "Newer one", "Fourth one", "Done one"]
            .map(|t| Some(t.to_owned()))
            .to_vec()
    );
}
