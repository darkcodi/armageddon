//! The store tests that need its connection: an injected failure, the SQLite build, and a
//! newer schema.

use armageddon_proto::{BridgeId, Event, PerItem};
use serde_json::json;

use super::*;

fn t(time: &str) -> jiff::Timestamp {
    format!("2026-12-15T{time}:00Z").parse().unwrap()
}

fn message(n: u32, text: &str) -> PerItem<Event> {
    serde_json::from_value(json!({
        "id": format!("slack:msg:C1:{n}"),
        "kind": "message.channel",
        "occurred_at": "2026-12-15T10:00:00Z",
        "scope": "c",
        "subject": format!("slack:msg:C1:{n}"),
        "text": text
    }))
    .unwrap()
}

fn count(store: &Store, table: &str) -> i64 {
    store
        .connection()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// What a failed batch must leave exactly as it was: every table, by content.
fn snapshot(store: &Store) -> Vec<String> {
    let mut out = Vec::new();
    for query in [
        "SELECT id || '|' || revision || '|' || seen_at || '|' || event FROM events ORDER BY rowid",
        "SELECT event || '|' || revision || '|' || coalesce(text, '') FROM event_revisions",
        "SELECT rowid FROM events_fts WHERE events_fts MATCH 'old' ORDER BY rowid",
        "SELECT rowid FROM events_fts WHERE events_fts MATCH 'new' ORDER BY rowid",
    ] {
        let conn = store.connection();
        let mut stmt = conn.prepare(query).unwrap();
        let rows = stmt
            .query_map([], |row| row.get::<_, rusqlite::types::Value>(0))
            .unwrap();
        out.extend(rows.map(|r| format!("{:?}", r.unwrap())));
        out.push("--".into());
    }
    out
}

#[test]
fn a_failed_statement_leaves_nothing_of_its_batch() {
    let bridge = BridgeId::try_from("slack").unwrap();
    let mut store = Store::open_in_memory().unwrap();
    let first: Vec<_> = (0..100).map(|n| message(n, "old")).collect();
    store.ingest_events(&bridge, &first, t("10:01")).unwrap();
    let before = snapshot(&store);
    assert_eq!(count(&store, "events"), 100);

    // Edits of the 100 stored events, then 400 new ones; the 250th item's insert fails.
    let batch: Vec<_> = (0..500).map(|n| message(n, "new")).collect();
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE INSERT ON main.events
             WHEN NEW.id = 'slack:msg:C1:250'
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let failed = store.ingest_events(&bridge, &batch, t("10:02"));
    assert!(
        matches!(&failed, Err(StoreError::Sqlite(e)) if e.to_string().contains("injected")),
        "{failed:?}"
    );
    assert_eq!(snapshot(&store), before);
    assert_eq!(count(&store, "event_revisions"), 0);

    // Without the fault, the same batch goes in whole.
    store
        .connection()
        .execute_batch("DROP TRIGGER fail")
        .unwrap();
    let got = store.ingest_events(&bridge, &batch, t("10:03")).unwrap();
    assert_eq!((got.accepted, got.updated, got.duplicates), (400, 100, 0));
}

#[test]
fn the_bundled_sqlite_has_fts5_and_contentless_delete() {
    let store = Store::open_in_memory().unwrap();
    let fts5: bool = store
        .connection()
        .query_row(
            "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let version = rusqlite::version_number();
    assert!(fts5);
    // contentless_delete arrived in 3.43.0.
    assert!(version >= 3_043_000, "{version}");
}

#[test]
fn a_database_from_a_newer_build_refuses_to_open_and_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    drop(Store::open(&path).unwrap());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    match Store::open(&path) {
        Err(StoreError::TooNew { found, known }) => {
            assert_eq!((found, known), (99, Store::known_version()));
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
    let conn = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 99);
}

#[test]
fn migrations_run_once_and_in_order() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    let tables: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'
             AND name IN ('hellos', 'scopes', 'events', 'event_revisions', 'scan_reports',
                          'events_fts')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 6);
}

#[test]
fn the_store_can_move_to_another_thread() {
    fn send<T: Send>() {}
    send::<Store>();
}

#[test]
fn fts_queries_are_quoted_words() {
    use super::search::fts_query;
    assert_eq!(
        fts_query("checkout latency").as_deref(),
        Some("\"checkout\" \"latency\"")
    );
    assert_eq!(fts_query("a\"b").as_deref(), Some("\"a\"\"b\""));
    assert_eq!(
        fts_query("NEAR( * \" OR").as_deref(),
        Some("\"NEAR(\" \"OR\"")
    );
    assert_eq!(fts_query("  * \" "), None);
    assert_eq!(fts_query(""), None);
}
