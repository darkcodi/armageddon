//! V10 on a database version 9 left: `proposals` rebuilt for `withdrawn` with every row kept,
//! every row that refers to it still finding it, its indexes and triggers as they were, and
//! foreign keys on again after.

use armageddon_proto::local_api::proposals::{
    DeferProposal, DismissProposal, SaveDraft, SendFeedback,
};
use rusqlite::Connection;

use super::table::countdown_level;
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;

/// What V10 did, undone: `proposals` as V9 left it, made from V4's own text and V8's and V9's
/// columns, with the indexes and triggers V10 made again, which must be the originals for the
/// schema to equal a fresh V9's. Foreign keys are off around it, as SQLite's steps want.
pub(super) fn undo_v10() -> String {
    let (_, rest) = MIGRATIONS[3]
        .split_once("CREATE TABLE proposals (")
        .unwrap();
    let (columns, _) = rest.split_once(") STRICT;").unwrap();
    let table = format!("CREATE TABLE proposals ({columns}) STRICT;");
    let (_, rest) = MIGRATIONS[9]
        .split_once("ALTER TABLE proposals_v10 RENAME TO proposals;")
        .unwrap();
    let (again, _) = rest
        .split_once("CREATE UNIQUE INDEX proposals_by_suggestion_key")
        .unwrap();
    format!(
        "PRAGMA foreign_keys = OFF;
         CREATE TEMP TABLE proposals_v9 AS
           SELECT seq, id, workstream_id, created_at, about, place, cause, why_now, bridge_id,
             kind, suggestion, revision, state, state_name, state_at, needs_you, dev_key,
             deferred_until, target
           FROM proposals;
         DROP TRIGGER actions_go_to_their_proposals_bridge;
         DROP TABLE proposals;
         {table}
         ALTER TABLE proposals ADD COLUMN deferred_until INTEGER;
         ALTER TABLE proposals ADD COLUMN target TEXT;
         INSERT INTO proposals SELECT * FROM proposals_v9;
         DROP TABLE proposals_v9;
         {again}
         PRAGMA user_version = 9;
         PRAGMA foreign_keys = ON;"
    )
}

/// A store with rows in every table that refers to `proposals`: revisions, a draft, Activity,
/// feedback, a live countdown and a deferral's watch, and a suggestion.
fn every_kind_of_row(path: &std::path::Path) {
    let mut store = Store::open(path).unwrap();
    populate(&mut store);
    let drafted = reply(&mut store, "drafted");
    store
        .save_draft(
            &SaveDraft {
                id: drafted.clone(),
                base_revision: 1,
                payload: Some(json!({"in": "slack:msg:C0123:1734259200.000100", "text": "x"})),
            },
            t("11:19"),
        )
        .unwrap();
    store
        .feedback(
            &SendFeedback {
                id: drafted,
                not_like_this: true,
                text: Some("Too chatty".into()),
            },
            t("11:19"),
        )
        .unwrap();
    let dismissed = reply(&mut store, "dismissed");
    store
        .dismiss(&DismissProposal { id: dismissed }, t("11:20"))
        .unwrap();
    let deferred = reply(&mut store, "deferred");
    let params: DeferProposal = serde_json::from_value(json!({"id": deferred, "until":
        {"on": "event", "subject": "slack:msg:C0123:1734259000.000050"}}))
    .unwrap();
    store.defer(&params, t("11:21")).unwrap();
    let sending = reply(&mut store, "sending");
    store
        .approve(&approve_params(&store, &sending), t("11:22"))
        .unwrap();
    countdown_level(&mut store, 120);
    reply(&mut store, "counting");
    suggestion(&mut store, 1);
}

#[test]
fn a_version_9_database_keeps_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    every_kind_of_row(&source);
    let path = dir.path().join("v9.db");
    std::fs::copy(&source, &path).unwrap();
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
        conn.execute_batch(&undo_v10()).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..9] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(
            schema(&conn),
            schema(&fresh),
            "V10 made each again as it was"
        );
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            want.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
    }
    for table in [
        "proposals",
        "revisions",
        "drafts",
        "activity",
        "feedback",
        "countdowns",
        "watches",
        "approvals",
        "actions",
    ] {
        assert!(
            want.iter()
                .any(|(t, _, rows)| t == table && !rows.is_empty()),
            "{table} has rows"
        );
    }

    super::wire_migration::through_v24(&path);
    let store = Store::open(&path).unwrap();
    let conn = store.connection();
    for (table, cols, rows_before) in &want {
        assert_eq!(&rows(conn, table, cols), rows_before, "{table}");
    }
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(schema(conn), schema(fresh.connection()));
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    let on: i64 = conn
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .unwrap();
    assert_eq!(on, 1, "foreign keys on again after the rebuild");
    let ok: String = conn
        .pragma_query_value(None, "integrity_check", |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    assert_eq!(
        store.schema_version().unwrap(),
        i64::try_from(MIGRATIONS.len()).unwrap()
    );
}

/// A row that refers to nothing is found before the rebuild commits: the database stays as it
/// was, at version 9.
#[test]
fn a_rebuild_that_leaves_a_row_referring_to_nothing_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    every_kind_of_row(&source);
    let path = dir.path().join("v9.db");
    std::fs::copy(&source, &path).unwrap();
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
        conn.execute_batch(&undo_v10()).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO feedback (proposal_id, at, not_like_this) VALUES ('prop_gone', 0, 1);",
        )
        .unwrap();
    }
    let error = Store::open(&path).err().expect("refused");
    assert!(error.to_string().contains("refer to nothing"), "{error}");
    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 9);
    assert!(
        !schema(&conn).iter().any(|s| s.contains("suggestion_key")),
        "nothing of V10 kept"
    );
}
