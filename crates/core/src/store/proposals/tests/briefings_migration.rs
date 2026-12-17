use super::wire_migration::UNDO_V19;
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;
use armageddon_proto::local_api::briefings::{BriefingKind, GetBriefing};
use rusqlite::Connection;

#[test]
fn v18_keeps_its_schedule_and_only_known_current_watches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v18.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    store.finish_first_run(t("08:20")).unwrap();
    store
        .set_bridge_enabled(&bridge("slack"), false, t("08:21"))
        .unwrap();
    reply(&mut store, "v18");
    drop(store);
    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(UNDO_V19).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..18] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            let data = rows(&conn, &table, &cols);
            kept.push((table, cols, data));
        }
    }
    super::wire_migration::through_v24(&path);
    let mut store = Store::open(&path).unwrap();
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
    assert_eq!(count(&store, "scope_watches"), 3);
    let b = store
        .briefing(
            &GetBriefing {
                kind: BriefingKind::Morning,
            },
            t("12:00"),
            &jiff::tz::TimeZone::UTC,
        )
        .unwrap();
    assert_eq!(b.at, t("08:45").into());
    assert_eq!(b.needs_you.total(), 1);
}
