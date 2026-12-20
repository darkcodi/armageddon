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
        decisions: Vec::new(),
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

#[test]
fn per_event_decisions_persist_link_runs_and_read_back_with_session_briefs() {
    use crate::store::NewEventDecision;
    use armageddon_proto::local_api::triage::{GetEventTriage, TriageOutcome, WorkstreamDecision};

    let mut store = Store::open_in_memory().unwrap();
    let start = store.begin_intake().unwrap();
    assert_eq!(start, 0);

    let ws_linked = workstream(&store, 10, "Linked WS", "doing");
    let ws_created = workstream(&store, 11, "Created WS", "next");

    let mut raw_event = message("slack:msg:c:1", "09:10", Some("c"), "Need eyes on deploy");
    raw_event["title"] = "Deploy alert".into();
    raw_event["raw"] = json!({"secret_raw_blob": true});
    send(&mut store, raw_event, "09:10");
    send(
        &mut store,
        message("slack:msg:c:2", "09:11", Some("c"), "Bot noise"),
        "09:11",
    );
    let seqs = seqs(&store, 0, 10);
    assert_eq!(seqs.len(), 2);

    // Create one real session in agent_sessions; reference a second unknown session id too.
    let mut rec = record(1, AgentRole::Drafter, "09:12");
    rec.workstream = Some(ws_linked.clone());
    store.save_session(&rec, t("09:12")).unwrap();
    let ses1 = rec.id.clone();
    let ses2 = sid(2);
    let ses_missing = sid(99);
    let mut rec2 = record(2, AgentRole::Investigator, "09:13");
    store.save_session(&rec2, t("09:13")).unwrap();
    go(&mut store, &mut rec2, Name::Working, "09:14").unwrap();

    let slack: BridgeId = "slack".parse().unwrap();
    let ev1: armageddon_proto::EventId = "slack:msg:c:1".parse().unwrap();
    let ev2: armageddon_proto::EventId = "slack:msg:c:2".parse().unwrap();

    // event_revision = 0 is rejected cleanly.
    let bad = TriageWrite {
        at: t("09:15"),
        through: seqs[0],
        events: vec![seqs[0]],
        record: "{}".into(),
        decisions: vec![NewEventDecision {
            bridge: slack.clone(),
            event_id: ev1.clone(),
            event_revision: 0,
            outcome: TriageOutcome::Decided,
            playbook: None,
            workstream: WorkstreamDecision::None,
            needs_you: true,
            reason: "bad rev".into(),
            runs: Vec::new(),
        }],
    };
    assert!(matches!(
        store.record_triage(&bad),
        Err(AgentsError::Invalid {
            path: "decisions",
            ..
        })
    ));

    // Commit first batch with two decisions.
    let first_write = TriageWrite {
        at: t("09:15"),
        through: seqs[1],
        events: vec![seqs[0]],
        record: r#"{"batch":1}"#.into(),
        decisions: vec![
            NewEventDecision {
                bridge: slack.clone(),
                event_id: ev1.clone(),
                event_revision: 1,
                outcome: TriageOutcome::Decided,
                playbook: Some("reply".into()),
                workstream: WorkstreamDecision::Linked {
                    workstream: ws_linked.clone(),
                },
                needs_you: true,
                reason: "Direct question".into(),
                runs: vec![ses_missing.clone(), ses1.clone(), ses1.clone()],
            },
            NewEventDecision {
                bridge: slack.clone(),
                event_id: ev2.clone(),
                event_revision: 1,
                outcome: TriageOutcome::Skipped {
                    reason: "bot noise".into(),
                },
                playbook: None,
                workstream: WorkstreamDecision::Created {
                    workstream: ws_created.clone(),
                },
                needs_you: false,
                reason: "Filtered out".into(),
                runs: Vec::new(),
            },
        ],
    };
    store.record_triage(&first_write).unwrap();

    // Edit ev1 so a second decision is recorded at a later timestamp.
    let mut edited = message(
        "slack:msg:c:1",
        "09:10",
        Some("c"),
        "Need eyes on deploy ASAP",
    );
    edited["title"] = "Deploy alert".into();
    send(&mut store, edited, "09:16");
    let after_edit = store.events_after(seqs[1], 10).unwrap();
    assert_eq!(after_edit.len(), 1);
    let second_write = TriageWrite {
        at: t("09:17"),
        through: after_edit[0].seq,
        events: vec![after_edit[0].seq],
        record: r#"{"batch":2}"#.into(),
        decisions: vec![NewEventDecision {
            bridge: slack.clone(),
            event_id: ev1.clone(),
            event_revision: 2,
            outcome: TriageOutcome::Fallback {
                reason: "timeout".into(),
            },
            playbook: None,
            workstream: WorkstreamDecision::Linked {
                workstream: ws_linked.clone(),
            },
            needs_you: true,
            reason: "Model timed out".into(),
            runs: vec![ses1.clone()],
        }],
    };
    store.record_triage(&second_write).unwrap();

    // link_triage_run attaches to newest decision only, is idempotent, and returns false when absent.
    assert!(store.link_triage_run(&slack, &ev1, &ses2).unwrap());
    assert!(!store.link_triage_run(&slack, &ev1, &ses2).unwrap());
    let unknown_ev: armageddon_proto::EventId = "slack:msg:c:999".parse().unwrap();
    assert!(!store.link_triage_run(&slack, &unknown_ev, &ses2).unwrap());

    // event_triage returns FoundEvent without raw, decisions newest-first, and unique existing briefs.
    let detail = store
        .event_triage(&GetEventTriage {
            bridge: slack.clone(),
            id: ev1.clone(),
        })
        .unwrap();
    let found = detail.event.as_ref().unwrap();
    assert_eq!(found.event.id, ev1);
    assert_eq!(found.revision, 2);
    assert_eq!(found.event.raw, None);

    assert_eq!(detail.decisions.len(), 2);
    let newest = &detail.decisions[0];
    let older = &detail.decisions[1];
    assert_eq!(newest.event_revision, 2);
    assert_eq!(newest.at, t("09:17"));
    assert_eq!(
        newest.outcome,
        TriageOutcome::Fallback {
            reason: "timeout".into()
        }
    );
    assert_eq!(newest.playbook, None);
    assert_eq!(newest.runs, vec![ses1.clone(), ses2.clone()]);
    assert!(newest.record_seq.is_some());

    assert_eq!(older.event_revision, 1);
    assert_eq!(older.at, t("09:15"));
    assert_eq!(older.outcome, TriageOutcome::Decided);
    assert_eq!(older.playbook.as_deref(), Some("reply"));
    assert_eq!(
        older.workstream,
        WorkstreamDecision::Linked {
            workstream: ws_linked.clone()
        }
    );
    assert_eq!(older.runs, vec![ses1.clone(), ses_missing.clone()]);
    assert!(older.record_seq.is_some());
    assert!(newest.record_seq > older.record_seq);

    // Unique existing sessions only: ses1 and ses2 (ses_missing omitted).
    let brief_ids: Vec<SessionId> = detail.runs.iter().map(|b| b.id.clone()).collect();
    assert_eq!(brief_ids, vec![ses1.clone(), ses2.clone()]);

    // Deleting the event returns event: None while preserving audit decisions.
    let mut tomb = message("slack:msg:c:1", "09:10", Some("c"), "");
    tomb["deleted"] = true.into();
    send(&mut store, tomb, "09:18");
    let after_delete = store
        .event_triage(&GetEventTriage {
            bridge: slack.clone(),
            id: ev1.clone(),
        })
        .unwrap();
    assert_eq!(after_delete.event, None);
    assert_eq!(after_delete.decisions.len(), 2);

    // 30-day retention drops triage_records -> record_seq becomes None (ON DELETE SET NULL).
    let future = j("09:17") + SignedDuration::from_nanos(TRIAGE_KEPT_NS);
    store.wake(future).unwrap();
    let after_drop = store
        .event_triage(&GetEventTriage {
            bridge: slack.clone(),
            id: ev1.clone(),
        })
        .unwrap();
    assert_eq!(after_drop.decisions.len(), 2);
    assert!(after_drop.decisions.iter().all(|d| d.record_seq.is_none()));

    // Deleting a linked workstream sets workstream_id = NULL, which decodes cleanly as None.
    store
        .connection()
        .execute(
            "DELETE FROM workstreams WHERE id = ?1",
            [ws_created.as_str()],
        )
        .unwrap();
    let ev2_detail = store
        .event_triage(&GetEventTriage {
            bridge: slack,
            id: ev2,
        })
        .unwrap();
    assert_eq!(ev2_detail.decisions.len(), 1);
    assert_eq!(ev2_detail.decisions[0].workstream, WorkstreamDecision::None);
}

#[test]
fn list_triage_events_filters_orders_derives_titles_and_dismisses() {
    use crate::store::NewEventDecision;
    use armageddon_proto::local_api::triage::{
        DismissTriageEvent, ListTriageEvents, TriageOutcome, WorkstreamDecision,
    };

    let mut store = Store::open_in_memory().unwrap();
    // Register slack and jira bridges.
    messages(&mut store, 0, 0);
    let slack: BridgeId = "slack".parse().unwrap();
    let jira: BridgeId = "jira".parse().unwrap();
    store
        .insert_bridge(&Registration {
            id: jira.clone(),
            name: "jira".into(),
            created_at: t("08:00"),
            enabled: true,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47901").unwrap()),
        })
        .unwrap();

    store.begin_intake().unwrap();

    // 1. Event with explicit title and multiline text.
    let mut e1 = message(
        "slack:msg:c:1",
        "09:01",
        Some("c"),
        "  First line\n\tsecond line  ",
    );
    e1["title"] = "  Explicit\nTitle  ".into();
    send(&mut store, e1, "09:01");

    // 2. Event with no title, falling back to subject_title.
    let mut e2 = message("slack:msg:c:2", "09:02", Some("c"), "Check PAY-42");
    e2["subject_title"] = "#team-payments: release planning".into();
    send(&mut store, e2, "09:02");

    // 3. Event on jira with neither title nor subject_title, falling back to kind, no text.
    let e3: Event = serde_json::from_value(json!({
        "id": "jira:issue:PAY-42",
        "kind": "issue.updated",
        "occurred_at": "2026-12-15T09:03:00Z",
        "subject": "jira:issue:PAY-42",
        "request_id": "req_01JFQ000000000000000000001"
    }))
    .unwrap();
    let (resp, _) = store
        .ingest_events(&jira, &[PerItem::Valid(e3)], j("09:03"))
        .unwrap();
    assert!(resp.rejected.is_empty());

    // 4. Event that will be deleted.
    send(
        &mut store,
        message("slack:msg:c:4", "09:04", Some("c"), "will delete"),
        "09:04",
    );

    let seqs = seqs(&store, 0, 10);
    assert_eq!(seqs.len(), 4);

    let mk = |bridge: &BridgeId, id: &str, needs_you: bool, reason: &str| NewEventDecision {
        bridge: bridge.clone(),
        event_id: id.parse().unwrap(),
        event_revision: 1,
        outcome: TriageOutcome::Decided,
        playbook: None,
        workstream: WorkstreamDecision::None,
        needs_you,
        reason: reason.into(),
        runs: Vec::new(),
    };

    store
        .record_triage(&TriageWrite {
            at: t("09:10"),
            through: seqs[0],
            events: vec![seqs[0]],
            record: "{}".into(),
            decisions: vec![mk(&slack, "slack:msg:c:1", true, "r1")],
        })
        .unwrap();
    store
        .record_triage(&TriageWrite {
            at: t("09:11"),
            through: seqs[1],
            events: vec![seqs[1]],
            record: "{}".into(),
            decisions: vec![mk(&slack, "slack:msg:c:2", false, "r2")],
        })
        .unwrap();
    store
        .record_triage(&TriageWrite {
            at: t("09:12"),
            through: seqs[2],
            events: vec![seqs[2]],
            record: "{}".into(),
            decisions: vec![mk(&jira, "jira:issue:PAY-42", true, "r3")],
        })
        .unwrap();
    store
        .record_triage(&TriageWrite {
            at: t("09:13"),
            through: seqs[3],
            events: vec![seqs[3]],
            record: "{}".into(),
            decisions: vec![mk(&slack, "slack:msg:c:4", true, "r4")],
        })
        .unwrap();

    // Delete slack:msg:c:4 so it is excluded from triage.list.
    let mut tomb = message("slack:msg:c:4", "09:04", Some("c"), "");
    tomb["deleted"] = true.into();
    send(&mut store, tomb, "09:14");

    // Unfiltered list: 3 live events, newest first, with clean derived titles and summaries.
    let all = store
        .list_triage_events(&ListTriageEvents::default())
        .unwrap();
    assert!(!all.more);
    assert_eq!(all.items.len(), 3);
    assert_eq!(all.items[0].decision.event_id.as_str(), "jira:issue:PAY-42");
    assert_eq!(all.items[0].event_title, "issue.updated");
    assert_eq!(all.items[0].event_summary, "");
    assert_eq!(all.items[1].decision.event_id.as_str(), "slack:msg:c:2");
    assert_eq!(all.items[1].event_title, "#team-payments: release planning");
    assert_eq!(all.items[1].event_summary, "Check PAY-42");
    assert_eq!(all.items[2].decision.event_id.as_str(), "slack:msg:c:1");
    assert_eq!(all.items[2].event_title, "Explicit Title");
    assert_eq!(all.items[2].event_summary, "First line second line");

    // Bridge filter + needs_you_only filter.
    let slack_needs = store
        .list_triage_events(&ListTriageEvents {
            bridge: Some(slack.clone()),
            needs_you_only: true,
            ..ListTriageEvents::default()
        })
        .unwrap();
    assert_eq!(slack_needs.items.len(), 1);
    assert_eq!(
        slack_needs.items[0].decision.event_id.as_str(),
        "slack:msg:c:1"
    );

    // Time range filter: from inclusive, to exclusive.
    let window = store
        .list_triage_events(&ListTriageEvents {
            from: Some(t("09:11")),
            to: Some(t("09:12")),
            ..ListTriageEvents::default()
        })
        .unwrap();
    assert_eq!(window.items.len(), 1);
    assert_eq!(window.items[0].decision.event_id.as_str(), "slack:msg:c:2");

    // Limit + more flag.
    let page = store
        .list_triage_events(&ListTriageEvents {
            limit: Some(2),
            ..ListTriageEvents::default()
        })
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.more);

    // Dismissing a needs_you=false event does nothing.
    assert!(
        !store
            .dismiss_triage_event(
                &DismissTriageEvent {
                    bridge: slack.clone(),
                    id: "slack:msg:c:2".parse().unwrap(),
                },
                t("09:20"),
            )
            .unwrap()
    );

    // Dismissing slack:msg:c:1 marks it dismissed and hides it unless include_dismissed is set.
    let dismiss = DismissTriageEvent {
        bridge: slack.clone(),
        id: "slack:msg:c:1".parse().unwrap(),
    };
    assert!(store.dismiss_triage_event(&dismiss, t("09:20")).unwrap());
    assert!(!store.dismiss_triage_event(&dismiss, t("09:21")).unwrap());

    let without_dismissed = store
        .list_triage_events(&ListTriageEvents::default())
        .unwrap();
    assert_eq!(without_dismissed.items.len(), 2);

    let with_dismissed = store
        .list_triage_events(&ListTriageEvents {
            include_dismissed: true,
            ..ListTriageEvents::default()
        })
        .unwrap();
    assert_eq!(with_dismissed.items.len(), 3);
    let dismissed_row = with_dismissed
        .items
        .iter()
        .find(|r| r.decision.event_id.as_str() == "slack:msg:c:1")
        .unwrap();
    assert!(dismissed_row.decision.dismissed);
    assert_eq!(dismissed_row.decision.dismissed_at, Some(t("09:20")));
}

#[test]
fn intake_marks_sent_by_armageddon_and_event_current_flags_tracks_updates() {
    use crate::store::time::to_ns;

    fn reg_bridge(store: &mut Store, id: &BridgeId, created: &str) {
        store
            .insert_bridge(&Registration {
                id: id.clone(),
                name: id.as_str().into(),
                created_at: t(created),
                enabled: true,
                removing: false,
                mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:19903").unwrap()),
            })
            .unwrap();
    }

    fn test_event(id: &str, subject: &str, occurred: &str, is_me: bool) -> Event {
        serde_json::from_value(json!({
            "id": id,
            "kind": "message.channel",
            "occurred_at": format!("2026-12-15T{occurred}:00Z"),
            "subject": subject,
            "scope": "main",
            "actor": {
                "id": if is_me { "me" } else { "peer" },
                "name": if is_me { "Me" } else { "Peer" },
                "is_me": is_me
            },
            "text": format!("body {id}")
        }))
        .unwrap()
    }

    let mut store = Store::open_in_memory().unwrap();
    let alpha: BridgeId = "alpha".parse().unwrap();
    reg_bridge(&mut store, &alpha, "08:00");
    let cursor = store.begin_intake().unwrap();

    let e1 = test_event("alpha:msg:1", "alpha:thread:1", "09:00", false);
    let e2 = test_event("alpha:msg:2", "alpha:thread:2", "09:01", false);
    let receipt = store
        .ingest_events_with_changes(
            &alpha,
            &[PerItem::Valid(e1), PerItem::Valid(e2)],
            j("09:01"),
        )
        .unwrap();
    assert!(receipt.through.is_some());

    // Record an action_results row linking e1 as sent by Armageddon.
    let e1_rowid: i64 = store
        .connection()
        .query_row(
            "SELECT rowid FROM events WHERE bridge_id = 'alpha' AND id = 'alpha:msg:1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    store
        .connection()
        .execute("PRAGMA defer_foreign_keys = ON", [])
        .unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    tx.execute(
        "INSERT INTO proposals
           (id, created_at, bridge_id, kind, revision, state, state_name, state_at, needs_you)
         VALUES ('prop_01JFT000000000000000000001', ?1, 'alpha', 'message.reply', 1,
                 '{\"state\":\"sent\"}', 'sent', ?1, 0)",
        [to_ns(t("09:00")).unwrap()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO revisions
           (proposal_id, n, payload, preconditions, payload_hash, packet, context, author, created_at)
         VALUES ('prop_01JFT000000000000000000001', 1, '{}', '{}',
                 'sha256:0000000000000000000000000000000000000000000000000000000000000000',
                 '{}', '{}', '{\"by\":\"you\"}', ?1)",
        [to_ns(t("09:00")).unwrap()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
         VALUES ('act_01JFT000000000000000000001', 'prop_01JFT000000000000000000001', 1, 'you', ?1, ?2)",
        params![to_ns(t("09:00")).unwrap(), to_ns(t("09:10")).unwrap()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO actions (idempotency_key, proposal_id, revision, bridge_id, body, state, reserved_at)
         VALUES ('act_01JFT000000000000000000001', 'prop_01JFT000000000000000000001', 1, 'alpha', X'7B7D', 'reserved', ?1)",
        [to_ns(t("09:00")).unwrap()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO action_results (idempotency_key, event)
         VALUES ('act_01JFT000000000000000000001', ?1)",
        [e1_rowid],
    )
    .unwrap();
    tx.commit().unwrap();

    let intake = store.events_after(cursor, 10).unwrap();
    assert_eq!(intake.len(), 2);
    assert!(intake[0].sent_by_armageddon);
    assert!(!intake[1].sent_by_armageddon);
    assert!(!intake[1].answered);

    let seqs = [intake[0].seq, intake[1].seq];
    assert_eq!(
        store.event_current_flags(&seqs).unwrap(),
        vec![
            (seqs[0], false, false, true),
            (seqs[1], false, false, false)
        ]
    );

    // After the person replies in e2's subject, event_current_flags flips `answered` to true.
    let reply = test_event("alpha:msg:3", "alpha:thread:2", "09:02", true);
    store
        .ingest_events(&alpha, &[PerItem::Valid(reply)], j("09:02"))
        .unwrap();
    assert_eq!(
        store.event_current_flags(&[seqs[1]]).unwrap(),
        vec![(seqs[1], true, false, false)]
    );
}

#[test]
fn events_for_replay_by_events_and_range() {
    use armageddon_proto::local_api::ApiErrorCode;
    use armageddon_proto::local_api::triage::{
        EventRef, ReplaySelection, TriageOutcome, WorkstreamDecision,
    };

    use crate::store::{CallError, NewEventDecision};

    fn reg_bridge(store: &mut Store, id: &BridgeId, created: &str) {
        store
            .insert_bridge(&Registration {
                id: id.clone(),
                name: id.as_str().into(),
                created_at: t(created),
                enabled: true,
                removing: false,
                mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:19904").unwrap()),
            })
            .unwrap();
    }

    fn test_event(id: &str, subject: &str, occurred: &str) -> Event {
        serde_json::from_value(json!({
            "id": id,
            "kind": "message.channel",
            "occurred_at": format!("2026-12-15T{occurred}:00Z"),
            "subject": subject,
            "scope": "main",
            "text": format!("body {id}")
        }))
        .unwrap()
    }

    let mut store = Store::open_in_memory().unwrap();
    let alpha: BridgeId = "alpha".parse().unwrap();
    let beta: BridgeId = "beta".parse().unwrap();
    reg_bridge(&mut store, &alpha, "08:00");
    reg_bridge(&mut store, &beta, "08:00");
    store.begin_intake().unwrap();

    let a1 = test_event("alpha:msg:1", "alpha:t:1", "09:00");
    let a2 = test_event("alpha:msg:2", "alpha:t:2", "09:05");
    let a_del = test_event("alpha:msg:del", "alpha:t:3", "09:06");
    let b1 = test_event("beta:msg:1", "beta:t:1", "09:10");
    let r1 = store
        .ingest_events_with_changes(
            &alpha,
            &[
                PerItem::Valid(a1),
                PerItem::Valid(a2),
                PerItem::Valid(a_del),
            ],
            j("09:06"),
        )
        .unwrap();
    let r2 = store
        .ingest_events_with_changes(&beta, &[PerItem::Valid(b1)], j("09:10"))
        .unwrap();

    // Tombstone alpha:msg:del so replay excludes it.
    let mut tomb = test_event("alpha:msg:del", "alpha:t:3", "09:06");
    tomb.deleted = true;
    store
        .ingest_events(&alpha, &[PerItem::Valid(tomb)], j("09:07"))
        .unwrap();

    // Record two triage decisions for alpha:msg:1 (older then newer).
    store
        .record_triage(&TriageWrite {
            at: t("09:11"),
            through: r1.through.unwrap(),
            events: vec![],
            record: "{}".into(),
            decisions: vec![NewEventDecision {
                bridge: alpha.clone(),
                event_id: "alpha:msg:1".parse().unwrap(),
                event_revision: 1,
                outcome: TriageOutcome::Skipped {
                    reason: "old".into(),
                },
                playbook: None,
                workstream: WorkstreamDecision::None,
                needs_you: false,
                reason: "first pass".into(),
                runs: vec![],
            }],
        })
        .unwrap();
    store
        .record_triage(&TriageWrite {
            at: t("09:12"),
            through: r2.through.unwrap(),
            events: vec![],
            record: "{}".into(),
            decisions: vec![NewEventDecision {
                bridge: alpha.clone(),
                event_id: "alpha:msg:1".parse().unwrap(),
                event_revision: 1,
                outcome: TriageOutcome::Decided,
                playbook: Some("reply".into()),
                workstream: WorkstreamDecision::None,
                needs_you: true,
                reason: "second pass".into(),
                runs: vec![],
            }],
        })
        .unwrap();

    // Selection::Events skips missing & deleted and attaches the newest decision.
    let by_events = store
        .events_for_replay(&ReplaySelection::Events {
            events: vec![
                EventRef {
                    bridge: alpha.clone(),
                    id: "alpha:msg:1".parse().unwrap(),
                },
                EventRef {
                    bridge: alpha.clone(),
                    id: "alpha:msg:del".parse().unwrap(),
                },
                EventRef {
                    bridge: beta.clone(),
                    id: "beta:msg:1".parse().unwrap(),
                },
                EventRef {
                    bridge: beta.clone(),
                    id: "beta:msg:missing".parse().unwrap(),
                },
            ],
        })
        .unwrap();
    assert_eq!(by_events.len(), 2);
    assert_eq!(by_events[0].0.event.id.as_str(), "alpha:msg:1");
    assert_eq!(
        by_events[0].1.as_ref().map(|d| d.reason.as_str()),
        Some("second pass")
    );
    assert_eq!(by_events[1].0.event.id.as_str(), "beta:msg:1");
    assert_eq!(by_events[1].1, None);

    // Selection::Range: half-open [from, to), newest first, bridge filter, limit.
    let by_range = store
        .events_for_replay(&ReplaySelection::Range {
            from: t("09:00"),
            to: t("09:10"),
            bridge: None,
            limit: Some(10),
        })
        .unwrap();
    let range_ids: Vec<_> = by_range.iter().map(|(e, _)| e.event.id.as_str()).collect();
    // beta:msg:1 is at 09:10 (excluded by < to); alpha:msg:del is deleted.
    assert_eq!(range_ids, vec!["alpha:msg:2", "alpha:msg:1"]);
    assert_eq!(
        by_range[1].1.as_ref().map(|d| d.reason.as_str()),
        Some("second pass")
    );

    let beta_only = store
        .events_for_replay(&ReplaySelection::Range {
            from: t("09:00"),
            to: t("09:15"),
            bridge: Some(beta.clone()),
            limit: Some(1),
        })
        .unwrap();
    assert_eq!(beta_only.len(), 1);
    assert_eq!(beta_only[0].0.event.id.as_str(), "beta:msg:1");

    // Validation errors.
    assert!(matches!(
        store
            .events_for_replay(&ReplaySelection::Events { events: vec![] })
            .unwrap_err(),
        CallError::Refused(e) if e.code == ApiErrorCode::InvalidParams
    ));
    assert!(matches!(
        store
            .events_for_replay(&ReplaySelection::Range {
                from: t("09:10"),
                to: t("09:10"),
                bridge: None,
                limit: None,
            })
            .unwrap_err(),
        CallError::Refused(e) if e.code == ApiErrorCode::InvalidParams
    ));
}

#[test]
fn record_replay_decisions_writes_null_record_seq_and_leaves_cursor_unchanged() {
    use armageddon_proto::local_api::triage::{GetEventTriage, TriageOutcome, WorkstreamDecision};

    use crate::store::NewEventDecision;

    let mut store = Store::open_in_memory().unwrap();
    let alpha: BridgeId = "alpha".parse().unwrap();
    store
        .insert_bridge(&Registration {
            id: alpha.clone(),
            name: "Alpha".into(),
            created_at: t("08:00"),
            enabled: true,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:19955").unwrap()),
        })
        .unwrap();
    let cursor_before = store.begin_intake().unwrap();
    let ev: Event = serde_json::from_value(json!({
        "id": "alpha:msg:replay1",
        "kind": "message.channel",
        "occurred_at": "2026-12-15T09:00:00Z",
        "subject": "alpha:msg:replay1",
        "scope": "main",
        "text": "hello replay"
    }))
    .unwrap();
    store
        .ingest_events(&alpha, &[PerItem::Valid(ev)], j("09:00"))
        .unwrap();

    let run_id = sid(7);
    store
        .record_replay_decisions(
            t("09:30"),
            &[NewEventDecision {
                bridge: alpha.clone(),
                event_id: "alpha:msg:replay1".parse().unwrap(),
                event_revision: 1,
                outcome: TriageOutcome::Decided,
                playbook: Some("reply".into()),
                workstream: WorkstreamDecision::None,
                needs_you: true,
                reason: "replayed decision".into(),
                runs: vec![run_id.clone()],
            }],
        )
        .unwrap();

    // Intake cursor and triage_records are untouched.
    assert_eq!(store.intake_cursor().unwrap(), Some(cursor_before));
    assert_eq!(records(&store), 0);

    // Decision and run link are persisted with record_seq = None.
    let detail = store
        .event_triage(&GetEventTriage {
            bridge: alpha,
            id: "alpha:msg:replay1".parse().unwrap(),
        })
        .unwrap();
    assert_eq!(detail.decisions.len(), 1);
    assert_eq!(detail.decisions[0].record_seq, None);
    assert_eq!(detail.decisions[0].reason, "replayed decision");
    assert_eq!(detail.decisions[0].runs, vec![run_id]);
}
