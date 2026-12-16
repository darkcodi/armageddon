//! V4 on a database M2 left, with data in it.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::{RequestId, ScanReport, vocab::RequestKind};
use rusqlite::Connection;

use super::*;
use crate::store::NewRequest;
use crate::store::schema::MIGRATIONS;

/// M2's tables.
const M2_TABLES: [&str; 8] = [
    "hellos",
    "scopes",
    "events",
    "event_revisions",
    "scan_reports",
    "bridges",
    "bridge_env",
    "requests",
];

#[test]
fn the_migration_runs_on_an_m2_database_that_has_data() {
    let dir = tempfile::tempdir().unwrap();
    // The data, made by M2's own calls in a store of today.
    let source_path = dir.path().join("source.db");
    let mut source = Store::open(&source_path).unwrap();
    populate(&mut source);
    let report: PerItem<ScanReport> = serde_json::from_value(json!({
        "scan_id": "s1", "scope": "channel:C0123",
        "window": {"from": "2026-12-15T09:00:00Z", "to": "2026-12-15T10:00:00Z"},
        "status": "complete", "events": 2,
        "started_at": "2026-12-15T10:00:00Z", "finished_at": "2026-12-15T10:00:00Z"
    }))
    .unwrap();
    source
        .ingest_scans(&bridge("slack"), &[report], t("10:01"))
        .unwrap();
    let request = RequestId::try_from("req_01JFQ000000000000000000001").unwrap();
    source
        .new_request(
            &NewRequest {
                id: request.clone(),
                bridge: bridge("jira"),
                kind: RequestKind::try_from("test.ping").unwrap(),
                params: Default::default(),
                deadline: t("12:00").into(),
            },
            t("11:00"),
        )
        .unwrap();
    drop(source);

    // An M2 database: the first three steps, then M2's rows copied in.
    let path = dir.path().join("m2.db");
    {
        let conn = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..3] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute(
            "ATTACH DATABASE ?1 AS source",
            [source_path.to_str().unwrap()],
        )
        .unwrap();
        for table in M2_TABLES {
            // The columns M2's table has: the source is this build's, with later ones added.
            let columns: Vec<String> = conn
                .prepare(&format!(
                    "SELECT name FROM pragma_table_info('{table}', 'main')"
                ))
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let columns = columns.join(", ");
            conn.execute(
                &format!(
                    "INSERT INTO main.{table} ({columns}) SELECT {columns} FROM source.{table}"
                ),
                [],
            )
            .unwrap();
        }
        let events: i64 = conn
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert!(events > 0);
    }

    let source = Store::open(&source_path).unwrap();
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    assert_eq!(store.bridges().unwrap(), source.bridges().unwrap());
    assert_eq!(store.hellos().unwrap(), source.hellos().unwrap());
    let dana = armageddon_proto::EventId::try_from("slack:msg:C0123:1734259200.000100").unwrap();
    assert_eq!(
        store.event(&bridge("slack"), &dana).unwrap(),
        source.event(&bridge("slack"), &dana).unwrap()
    );
    assert!(store.event(&bridge("slack"), &dana).unwrap().is_some());
    assert_eq!(
        store.coverage_all(&bridge("slack"), t("10:05")).unwrap(),
        source.coverage_all(&bridge("slack"), t("10:05")).unwrap()
    );
    assert_eq!(
        store.request(&request).unwrap(),
        source.request(&request).unwrap()
    );

    // And the decision loop goes through on it.
    let id = reply(&mut store, "migrated");
    let params = approve_params(&store, &id);
    let approved = store.approve(&params, t("11:24")).unwrap();
    assert!(matches!(
        approved.answer.state,
        ProposalState::Sending { .. }
    ));
}
