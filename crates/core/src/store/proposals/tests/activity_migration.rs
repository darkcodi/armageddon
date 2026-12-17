//! V9 on a database version 8 left: every row kept, and each proposal's target backfilled as
//! `basis::target` reads it, for every standard kind, NULL for the rest.

use armageddon_proto::local_api::proposals::DeferProposal;
use armageddon_proto::{ActionKind, StandardActionKind};
use rusqlite::Connection;

use super::results::{approved, my_reply, push, succeed};
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::basis;
use crate::store::schema::MIGRATIONS;

/// What V9 added, taken away again: a store's database as version 8 left it.
pub(super) const UNDO_V9: &str = "DROP TABLE action_results;
     DROP INDEX proposals_by_target; ALTER TABLE proposals DROP COLUMN target;
     DROP INDEX actions_by_bridge;
     PRAGMA user_version = 8;";

/// The targets as stored, each with its proposal's kind and current payload.
fn targets(conn: &Connection) -> Vec<(String, String, Value, Option<String>)> {
    conn.prepare(
        "SELECT p.id, p.kind, r.payload, p.target FROM proposals p
         JOIN revisions r ON r.proposal_id = p.id AND r.n = p.revision ORDER BY p.seq",
    )
    .unwrap()
    .query_map([], |row| {
        let payload: String = row.get(2)?;
        Ok((
            row.get(0)?,
            row.get(1)?,
            serde_json::from_str(&payload).unwrap(),
            row.get(3)?,
        ))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

#[track_caller]
fn assert_targets_as_basis_reads_them(conn: &Connection) -> usize {
    let all = targets(conn);
    for (id, kind, payload, target) in &all {
        let kind = ActionKind::try_from(kind.as_str()).unwrap();
        let want = basis::target(&kind, payload).map(|r| r.as_str().to_owned());
        assert_eq!(target, &want, "{id} {kind} {payload}");
    }
    all.len()
}

#[test]
fn a_version_8_database_keeps_every_row_and_gains_its_targets() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("source.db");
    {
        let mut source = Store::open(&source_path).unwrap();
        populate(&mut source);
        let (_, key, call) = approved(&mut source, "sent");
        succeed(&mut source, &key, call);
        push(&mut source, "slack", vec![my_reply()], t("11:30"));
        let deferred = reply(&mut source, "deferred");
        let params: DeferProposal = serde_json::from_value(
            json!({"id": deferred, "until": {"on": "time", "at": "2026-12-16T09:00:00Z"}}),
        )
        .unwrap();
        source.defer(&params, t("11:31")).unwrap();
        for (n, card) in previews().iter().enumerate() {
            if card.action.is_some() {
                source
                    .propose(
                        &dev(card, &format!("card-{n}")),
                        &Author::Dev,
                        &Accept,
                        t("11:32"),
                    )
                    .unwrap();
            }
        }
    }

    let path = dir.path().join("v8.db");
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
        conn.execute_batch(UNDO_V9).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..8] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            want.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
    }
    for table in ["events", "proposals", "revisions", "approvals", "actions"] {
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
    assert!(assert_targets_as_basis_reads_them(conn) >= 6);
    assert_eq!(count(&store, "action_results"), 0, "matched from now on");
}

/// Every standard kind, its cards, a vendor kind, and payloads whose field isn't a ref: the
/// backfill reads the target as `basis::target` does. Each payload names a different ref in
/// every field a kind may read, so the backfill must read the right one.
#[test]
fn the_backfill_reads_each_target_as_basis_does() {
    let conn = Connection::open_in_memory().unwrap();
    for step in &MIGRATIONS[..8] {
        conn.execute_batch(step).unwrap();
    }
    let every_field = json!({"in": "a:b:in", "to": "a:b:to", "on": "a:b:on",
        "ticket": "a:b:ticket", "change": "a:b:change", "project": "a:b:project"});
    let mut payloads: Vec<(String, Value)> = Vec::new();
    for kind in StandardActionKind::ALL {
        payloads.push((kind.as_str().to_owned(), every_field.clone()));
        payloads.push((
            kind.as_str().to_owned(),
            json!({"in": 5, "to": null, "on": ["a:b:c"],
            "ticket": {"ref": "a:b:c"}, "change": true}),
        ));
        payloads.push((kind.as_str().to_owned(), json!({})));
    }
    payloads.push(("acme.do_thing".to_owned(), every_field.clone()));
    let cards = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/cards");
    let mut files: Vec<_> = std::fs::read_dir(&cards)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    assert!(files.len() >= 9);
    for file in files {
        let card: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        payloads.push((
            card["kind"].as_str().unwrap().to_owned(),
            card["payload"].clone(),
        ));
    }
    conn.execute_batch("BEGIN").unwrap();
    for (n, (kind, payload)) in payloads.iter().enumerate() {
        let id = format!("prop_{n:04}");
        conn.execute(
            "INSERT INTO proposals (id, created_at, bridge_id, kind, revision, state, state_name,
               state_at, needs_you)
             VALUES (?1, 0, 'b', ?2, 1, '{\"state\":\"pending\"}', 'pending', 0, 1)",
            rusqlite::params![id, kind],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, packet,
               context, author, created_at)
             VALUES (?1, 1, ?2, '{}', 'h', '{}', '{}', '{\"by\":\"dev\"}', 0)",
            rusqlite::params![id, payload.to_string()],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    conn.execute_batch(MIGRATIONS[8]).unwrap();
    assert_eq!(assert_targets_as_basis_reads_them(&conn), payloads.len());
    let set: i64 = conn
        .query_row(
            "SELECT count(*) FROM proposals WHERE target IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    // Each standard kind but test.echo reads its field from the payload with every field, and
    // each card's kind has a target.
    let standard = i64::try_from(StandardActionKind::ALL.len()).unwrap() - 1;
    assert!(set > standard, "{set}");
}
