//! V8 on a database version 7 left, with data in every table the decision loop writes.

use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{DeferProposal, RejectProposal};
use rusqlite::Connection;

use super::autonomy::set;
use super::*;
use crate::store::schema::MIGRATIONS;

/// The tables that hold rows.
pub(super) fn tables(conn: &Connection) -> Vec<String> {
    conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
           AND name NOT LIKE 'events_fts%' ORDER BY rowid",
    )
    .unwrap()
    .query_map([], |r| r.get(0))
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

pub(super) fn columns(conn: &Connection, table: &str, schema: &str) -> Vec<String> {
    conn.prepare(&format!(
        "SELECT name FROM pragma_table_info('{table}', '{schema}')"
    ))
    .unwrap()
    .query_map([], |r| r.get(0))
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

/// Every table, index and trigger of ours, each as its SQL with its spaces collapsed.
/// SQLite's own tables, such as `sqlite_sequence`, are left out: AUTOINCREMENT leaves it
/// behind in a database undone to an older version, where a fresh one has none.
pub(super) fn schema(conn: &Connection) -> Vec<String> {
    let mut all: Vec<String> = conn
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_master
             WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'",
        )
        .unwrap()
        .query_map([], |r| {
            let sql: String = r.get(3)?;
            let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            Ok(format!(
                "{} {} {} {sql}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    all.sort();
    all
}

/// Every row of `table`, as its version-7 `columns`, in their order.
pub(super) fn rows(conn: &Connection, table: &str, columns: &[String]) -> Vec<String> {
    let list = columns.join(", ");
    let order: Vec<String> = (1..=columns.len()).map(|n| n.to_string()).collect();
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {list} FROM {table} ORDER BY {}",
            order.join(", ")
        ))
        .unwrap();
    stmt.query_map([], |row| {
        (0..columns.len())
            .map(|i| row.get::<_, rusqlite::types::Value>(i))
            .collect::<Result<Vec<_>, _>>()
    })
    .unwrap()
    .map(|r| format!("{:?}", r.unwrap()))
    .collect()
}

#[test]
fn a_version_7_database_keeps_every_row() {
    let dir = tempfile::tempdir().unwrap();
    // The data, made by today's calls: proposals in several states, a countdown, a deferral
    // until a time, autonomy and events.
    let source_path = dir.path().join("source.db");
    {
        let mut source = Store::open(&source_path).unwrap();
        populate(&mut source);
        let deferred = reply(&mut source, "deferred");
        let params: DeferProposal = serde_json::from_value(
            json!({"id": deferred, "until": {"on": "time", "at": "2026-12-16T09:00:00.5Z"}}),
        )
        .unwrap();
        source.defer(&params, t("11:20")).unwrap();
        let rejected = reply(&mut source, "rejected");
        source
            .reject(
                &RejectProposal {
                    id: rejected,
                    reason: Some("No".into()),
                },
                t("11:21"),
            )
            .unwrap();
        let sending = reply(&mut source, "sending");
        source
            .approve(&approve_params(&source, &sending), t("11:22"))
            .unwrap();
        set(
            &mut source,
            "slack",
            "message.reply",
            None,
            Level::Countdown { seconds: 60 },
        )
        .unwrap();
        // Made at a countdown level, it counts down.
        reply(&mut source, "counting");
    }

    // A version-7 database with those rows: the store, with V9 and V8 undone. Its schema is exactly a
    // fresh version 7's, so the rows are as real calls left them, every trigger passed.
    let path = dir.path().join("v7.db");
    std::fs::copy(&source_path, &path).unwrap();
    let mut want = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::wire_migration::UNDO_V16).unwrap();
        conn.execute_batch(super::lapse_watch::UNDO_V15).unwrap();
        conn.execute_batch(super::propose_migration::UNDO_V14)
            .unwrap();
        conn.execute_batch(super::asks_migration::UNDO_V13).unwrap();
        conn.execute_batch(super::runs_migration::UNDO_V12).unwrap();
        conn.execute_batch(super::sources_migration::UNDO_V11)
            .unwrap();
        conn.execute_batch(&super::suggest_migration::undo_v10())
            .unwrap();
        conn.execute_batch(super::activity_migration::UNDO_V9)
            .unwrap();
        conn.execute_batch(
            "DROP TABLE workstream_links; DROP TABLE workstream_events; DROP TABLE event_refs;
             DROP TABLE notes; DROP TABLE commitments; DROP TABLE watches;
             DROP INDEX proposals_deferred_until; DROP INDEX proposals_decided_by_workstream;
             ALTER TABLE proposals DROP COLUMN deferred_until;
             ALTER TABLE workstreams DROP COLUMN looked_at;
             DROP INDEX events_by_subject;
             CREATE INDEX events_by_subject ON events (subject);
             PRAGMA user_version = 7;",
        )
        .unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..7] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let columns = columns(&conn, &table, "main");
            let kept = rows(&conn, &table, &columns);
            want.push((table, columns, kept));
        }
        for table in ["events", "proposals", "approvals", "actions", "countdowns"] {
            assert!(
                want.iter()
                    .any(|(t, _, rows)| t == table && !rows.is_empty()),
                "{table} has rows"
            );
        }
    }

    super::wire_migration::through_v24(&path);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    let conn = store.connection();
    for (table, columns, kept) in &want {
        assert_eq!(&rows(conn, table, columns), kept, "{table}");
    }
    // What V8 fills in from them: every event's refs, and the deferral's time, never early.
    let refs = |conn: &Connection| -> Vec<String> {
        rows(conn, "event_refs", &["ref".to_owned(), "event".to_owned()])
    };
    let source = Store::open(&source_path).unwrap();
    assert_eq!(refs(conn), refs(source.connection()));
    assert!(!refs(conn).is_empty());
    let until: i64 = conn
        .query_row(
            "SELECT deferred_until FROM proposals WHERE deferred_until IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let at = crate::store::time::to_ns("2026-12-16T09:00:01Z".parse().unwrap()).unwrap();
    assert_eq!(until, at, "rounded up to the second");
    let plan: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'events_by_subject'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(plan.contains("(subject, occurred_at)"), "{plan}");
}
