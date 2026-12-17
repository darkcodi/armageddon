//! V11 on a database version 10 left: `lapses` and `scopes.stale_at`, each watched scope with
//! an interval given its time as `coverage::stale_at` has it, and the first wake opening the
//! lapses that stand.

/// What V11 did, undone: `lapses` with its indexes and triggers, and `scopes.stale_at` with its
/// index.
pub(super) const UNDO_V11: &str = "DROP TABLE lapses;
     DROP INDEX scopes_by_stale_at;
     ALTER TABLE scopes DROP COLUMN stale_at;
     PRAGMA user_version = 10;";

use armageddon_proto::local_api::activity::{ActivityFilter, Happened, Lag, ListActivity};
use rusqlite::Connection;

use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;

fn stale_times(conn: &Connection) -> Vec<(String, String, Option<i64>)> {
    conn.prepare("SELECT bridge_id, scope, stale_at FROM scopes ORDER BY bridge_id, scope")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// A V10 database made by real calls: slack's scope fresh with a complete scan to 08:20,
/// jira's with none (stale since 08:15), gitlab's on a bridge turned off, and splunk's scanned
/// every `u32::MAX` seconds, which saturates. V11 gives each the time this build would, and the
/// first wake opens the lapse that stands: jira's alone.
#[test]
fn a_version_10_database_gains_each_scopes_time_to_go_stale() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v10.db");
    let want = {
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        for (id, interval) in [
            ("slack", Some(300)),
            ("jira", Some(300)),
            ("gitlab", Some(300)),
            ("splunk", Some(u32::MAX)),
        ] {
            store
                .set_hello(
                    &bridge(id),
                    &hello_every(id, world_kinds(id), &[("c", "c")], interval),
                    t("08:00"),
                )
                .unwrap();
        }
        let complete: PerItem<armageddon_proto::ScanReport> = serde_json::from_value(json!({
            "scan_id": "s1", "scope": "c",
            "window": {"from": "2026-12-15T08:00:00Z", "to": "2026-12-15T08:20:00Z"},
            "status": "complete", "events": 0,
            "started_at": "2026-12-15T08:20:00Z", "finished_at": "2026-12-15T08:20:00Z"
        }))
        .unwrap();
        store
            .ingest_scans(&bridge("slack"), &[complete], t("08:20"))
            .unwrap();
        store
            .set_bridge_enabled(&bridge("gitlab"), false, t("08:21"))
            .unwrap();
        let lapses: i64 = store
            .connection()
            .query_row("SELECT count(*) FROM lapses", [], |r| r.get(0))
            .unwrap();
        assert_eq!(lapses, 0, "nothing for the undo to lose");
        stale_times(store.connection())
    };
    let at = |time: &str| Some(crate::store::time::to_ns(t(time).into()).unwrap() + 1);
    assert_eq!(
        want,
        vec![
            ("gitlab".into(), "c".into(), None),
            ("jira".into(), "c".into(), at("08:15")),
            ("slack".into(), "c".into(), at("08:35")),
            ("splunk".into(), "c".into(), Some(i64::MAX)),
        ]
    );

    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::wire_migration::UNDO_V16).unwrap();
        conn.execute_batch(super::lapse_watch::UNDO_V15).unwrap();
        conn.execute_batch(super::propose_migration::UNDO_V14)
            .unwrap();
        conn.execute_batch(super::asks_migration::UNDO_V13).unwrap();
        conn.execute_batch(super::runs_migration::UNDO_V12).unwrap();
        conn.execute_batch(UNDO_V11).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..10] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            kept.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
    }

    let mut store = Store::open(&path).unwrap();
    assert_eq!(stale_times(store.connection()), want);
    for (table, cols, before) in &kept {
        assert_eq!(&rows(store.connection(), table, cols), before, "{table}");
    }
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(schema(store.connection()), schema(fresh.connection()));

    assert_eq!(
        store.next_wake().unwrap(),
        Some(crate::store::time::from_ns(at("08:15").unwrap()))
    );
    store.wake(t("08:30")).unwrap();
    let page = store
        .activity(&ListActivity {
            filter: ActivityFilter::Bridges,
            ..Default::default()
        })
        .unwrap();
    let items: Vec<Happened> = page.items.into_iter().map(|i| i.item).collect();
    assert_eq!(
        items,
        vec![Happened::Source {
            bridge: bridge("jira"),
            scope: Some("c".try_into().unwrap()),
            lag: Lag::Stale,
            from: t("08:15").into(),
            until: None,
            unwatched: false,
        }]
    );
}
