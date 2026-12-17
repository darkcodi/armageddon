//! V14: agents' proposals and the intake's change seq.

pub(super) const UNDO_V14: &str = "DROP TRIGGER actions_orphaned_once;
     ALTER TABLE actions DROP COLUMN orphaned_at;
     DROP INDEX agent_sessions_done_drafters;
     DROP INDEX workstream_events_by_event;
     DROP TABLE event_changes;
     DROP INDEX events_by_change; ALTER TABLE events DROP COLUMN change_seq;
     DROP INDEX revisions_by_agent_key; ALTER TABLE revisions DROP COLUMN agent_key;
     DROP TRIGGER proposals_agent_session_fixed; DROP INDEX proposals_by_agent;
     ALTER TABLE proposals DROP COLUMN agent_session;
     PRAGMA user_version = 13;";

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::ids::ModelName;
use armageddon_proto::local_api::proposals::AgentRole;
use rusqlite::Connection;
use serde_json::json;

use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;
use crate::store::{MayPropose, NewAsk, SessionRecord};

/// A message on slack, `text` its content: a new revision when it changed.
pub(super) fn say(store: &mut Store, id: &str, text: &str, at: &str) {
    let event: Event = serde_json::from_value(json!({
        "id": id, "kind": "message.channel", "occurred_at": "2026-12-15T10:00:00Z",
        "scope": "channel:C0456", "subject": id, "text": text
    }))
    .unwrap();
    let (response, _) = store
        .ingest_events(&bridge("slack"), &[PerItem::Valid(event)], t(at))
        .unwrap();
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
}

fn change_seqs(conn: &Connection) -> Vec<(i64, i64)> {
    conn.prepare("SELECT rowid, change_seq FROM events ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// A V13 database made by real calls: the world's events, one of them edited after the intake
/// began, a proposal, and a drafter that asked. V14 keeps every row; each event's change seq is
/// its rowid, the counter the newest of them; the intake's cursor still reads what comes after
/// it, a new event and an edit of an event it had passed, and nothing before it. The schema is
/// a fresh V14's.
#[test]
fn a_version_13_database_gains_change_seqs_in_rowid_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v13.db");
    let cursor = {
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        say(&mut store, "slack:msg:C0456:1.000100", "first", "11:01");
        say(&mut store, "slack:msg:C0456:2.000100", "second", "11:02");
        let cursor = store.begin_intake().unwrap();
        say(
            &mut store,
            "slack:msg:C0456:1.000100",
            "first, edited",
            "11:03",
        );
        store
            .propose(
                &dev(&previews()[0], "k1"),
                &Author::Dev,
                &Accept,
                t("11:18"),
            )
            .unwrap();
        let mut session = SessionRecord {
            id: crate::ids::session_id(t("12:00")).unwrap(),
            role: AgentRole::Drafter,
            workstream: None,
            thread: Some("slack:msg:C0456:2.000100".into()),
            proposes: MayPropose::Any,
            cwd: "/runs/1".into(),
            claude: "0193f000-0000-7000-8000-000000000001".into(),
            model: ModelName::try_from("sonnet").unwrap(),
            state: SessionState::Queued {
                why: armageddon_proto::local_api::agents::Held::AtOnce,
                since: t("12:00").into(),
            },
            started_at: t("12:00").into(),
            ended_at: None,
            ran_ms: 0,
            running_since: None,
            cost_micros: None,
            host: "{}".into(),
        };
        store.save_session(&session, t("12:00").into()).unwrap();
        session.state = SessionState::Working { doing: None };
        session.running_since = Some(t("12:00").into());
        store.save_session(&session, t("12:00").into()).unwrap();
        store
            .start_run(&session.id, "run-1", t("12:00").into())
            .unwrap();
        let what: armageddon_proto::local_api::agents::asks::AskWhat =
            serde_json::from_value(json!({
                "ask": "question", "question": "Thursday or Friday?",
                "choices": [{"title": "Thursday"}, {"title": "Friday"}]
            }))
            .unwrap();
        let ask = NewAsk {
            id: crate::ids::ask_id(t("12:01")).unwrap(),
            session: session.id.clone(),
            key: "toolu_1".into(),
            what: what.clone(),
            rule: None,
            asked_at: t("12:01").into(),
            by_rule: false,
        };
        session.state = SessionState::NeedsYou {
            ask: Box::new(armageddon_proto::local_api::agents::asks::AskBrief {
                id: ask.id.clone(),
                what,
            }),
        };
        store.ask(&ask, Some(&session)).unwrap();
        cursor
    };

    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::wire_migration::UNDO_V16).unwrap();
        conn.execute_batch(super::lapse_watch::UNDO_V15).unwrap();
        conn.execute_batch(UNDO_V14).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..13] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            kept.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
        // Out of rowid order, as an update in place leaves them in V13.
        conn.execute("UPDATE events SET rowid = rowid", []).unwrap();
    }
    for table in [
        "proposals",
        "revisions",
        "agent_sessions",
        "agent_asks",
        "agent_intake",
    ] {
        assert!(
            kept.iter().any(|(t, _, r)| t == table && !r.is_empty()),
            "{table}"
        );
    }

    super::wire_migration::through_v24(&path);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    for (table, cols, before) in &kept {
        assert_eq!(&rows(store.connection(), table, cols), before, "{table}");
    }
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(schema(store.connection()), schema(fresh.connection()));
    let seqs = change_seqs(store.connection());
    assert!(seqs.len() > 3);
    assert!(seqs.iter().all(|(rowid, seq)| rowid == seq), "{seqs:?}");
    let newest = seqs.last().unwrap().0;
    let last: i64 = store
        .connection()
        .query_row("SELECT last FROM event_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(last, newest);
    assert_eq!(store.intake_cursor().unwrap(), Some(cursor));
    assert!(store.events_after(cursor, 10).unwrap().is_empty());

    say(&mut store, "slack:msg:C0456:3.000100", "third", "12:10");
    say(
        &mut store,
        "slack:msg:C0456:2.000100",
        "second, edited",
        "12:11",
    );
    let read: Vec<(i64, String)> = store
        .events_after(cursor, 10)
        .unwrap()
        .into_iter()
        .map(|e| (e.seq, e.event.event.id.as_str().to_owned()))
        .collect();
    assert_eq!(
        read,
        vec![
            (newest + 1, "slack:msg:C0456:3.000100".to_owned()),
            (newest + 2, "slack:msg:C0456:2.000100".to_owned()),
        ]
    );
}

fn orphaned(conn: &Connection) -> Vec<(String, Option<i64>)> {
    conn.prepare("SELECT bridge_id, orphaned_at FROM actions ORDER BY bridge_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// V14 marks the actions whose bridge registration ended before it: one whose bridge row is
/// gone, and one whose row was added after it was reserved, at the migration's own time. A
/// current one stays unmarked, and every action is kept. Once set, the mark never changes.
#[test]
fn a_version_13_database_marks_its_orphaned_actions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v13.db");
    {
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        for (card, key) in [(0, "slack"), (1, "jira"), (2, "gitlab")] {
            let id = store
                .propose(
                    &dev(&previews()[card], key),
                    &Author::Dev,
                    &Accept,
                    t("11:18"),
                )
                .unwrap()
                .0
                .proposal;
            store
                .approve(&approve_params(&store, &id), t("11:20"))
                .unwrap();
        }
    }
    let kept = {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::wire_migration::UNDO_V16).unwrap();
        conn.execute_batch(super::lapse_watch::UNDO_V15).unwrap();
        conn.execute_batch(UNDO_V14).unwrap();
        // Jira was removed since; GitLab was removed and added back after its action.
        conn.execute_batch(
            "DELETE FROM bridges WHERE bridge_id = 'jira';
             UPDATE bridges SET created_at = created_at + 86400000000000
             WHERE bridge_id = 'gitlab';",
        )
        .unwrap();
        let cols = columns(&conn, "actions", "main");
        assert_eq!(rows(&conn, "actions", &cols).len(), 3);
        (cols.clone(), rows(&conn, "actions", &cols))
    };

    let before = jiff::Timestamp::now().as_nanosecond();
    super::wire_migration::through_v24(&path);
    let store = Store::open(&path).unwrap();
    let after = jiff::Timestamp::now().as_nanosecond();
    let conn = store.connection();
    assert_eq!(rows(conn, "actions", &kept.0), kept.1);
    let marks = orphaned(conn);
    let names: Vec<(&str, bool)> = marks
        .iter()
        .map(|(b, at)| (b.as_str(), at.is_some()))
        .collect();
    assert_eq!(names, [("gitlab", true), ("jira", true), ("slack", false)]);
    for (_, at) in &marks {
        if let Some(at) = at {
            let at = i128::from(*at);
            assert!(before - 1_000_000 <= at && at <= after + 1_000_000, "{at}");
        }
    }

    for sql in [
        "UPDATE actions SET orphaned_at = NULL WHERE bridge_id = 'jira'",
        "UPDATE actions SET orphaned_at = orphaned_at + 1 WHERE bridge_id = 'jira'",
    ] {
        let e = conn.execute(sql, []).unwrap_err().to_string();
        assert!(e.contains("never undone"), "{sql}: {e}");
    }
    conn.execute(
        "UPDATE actions SET orphaned_at = 5 WHERE bridge_id = 'slack'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE actions SET orphaned_at = 5 WHERE bridge_id = 'slack'",
        [],
    )
    .unwrap();
}
