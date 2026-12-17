use super::wire_migration::UNDO_V18;
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;
use armageddon_proto::local_api::{Attention, BreakThrough};
use jiff::tz::TimeZone;
use rusqlite::Connection;

#[test]
fn v17_keeps_all_records_and_backfills_the_last_packet_after_a_manual_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v17.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let p = dev(&previews()[3], "cross");
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:20"))
        .unwrap()
        .0
        .proposal;
    let mut payload = p.payload;
    payload["text"] = json!("Updated");
    store
        .edit_and_approve(&edit_params(&store, &id, payload), &Accept, t("11:21"))
        .unwrap();
    drop(store);
    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(UNDO_V18).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..17] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            let data = rows(&conn, &table, &cols);
            kept.push((table, cols, data));
        }
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(
        schema(store.connection()),
        schema(Store::open_in_memory().unwrap().connection())
    );
    assert!(
        !store
            .connection()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    for (table, cols, data) in kept {
        assert_eq!(rows(store.connection(), &table, &cols), data, "{table}");
    }
    assert_eq!(store.attention().unwrap(), Attention::default());
    assert_eq!(store.first_run_done_at().unwrap(), None);
    let inbox = store.inbox_in(t("11:22"), &TimeZone::UTC).unwrap();
    assert!(inbox.summary.focus.is_none());
    assert!(matches!(
        inbox.rows[0].breaks_through,
        Some(BreakThrough::Alert { .. })
    ));
}
