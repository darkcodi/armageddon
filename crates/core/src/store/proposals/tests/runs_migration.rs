//! V12 (M6-core-runs) on a V11 database made by real calls.

/// What V12 adds, undone: a database as V11 left it.
pub(super) const UNDO_V12: &str = "DROP TABLE agent_fetched;
     DROP TABLE agent_entries;
     DROP TABLE agent_runs;
     DROP TABLE agent_sessions;
     DROP TABLE agent_ledger;
     DROP TABLE triage_records;
     DROP TABLE agent_intake;
     PRAGMA user_version = 11;";

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::dev::Target;
use armageddon_proto::local_api::ids::{ModelName, WorkstreamId};
use armageddon_proto::local_api::proposals::AgentRole;
use rusqlite::Connection;

use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;
use crate::store::{MayPropose, SessionRecord};

/// A V11 database with the world, a proposal in a new workstream and a suggestion: V12 keeps
/// every row, its schema is a fresh V12's, and the agents' tables work over what was there (a
/// session in the old workstream, the intake beginning at the newest old event).
#[test]
fn a_version_11_database_gains_the_agents_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v11.db");
    let (workstream, newest) = {
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        let mut params = dev(&previews()[0], "k1");
        params.workstream = Target::New {
            title: "Checkout latency after v2.31.0".into(),
            links: vec![],
        };
        store
            .propose(&params, &Author::Dev, &Accept, t("11:18"))
            .unwrap();
        suggestion(&mut store, 1);
        let conn = store.connection();
        let workstream: String = conn
            .query_row("SELECT id FROM workstreams", [], |r| r.get(0))
            .unwrap();
        let newest: i64 = conn
            .query_row("SELECT max(rowid) FROM events", [], |r| r.get(0))
            .unwrap();
        (WorkstreamId::try_from(workstream.as_str()).unwrap(), newest)
    };

    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::wire_migration::UNDO_V16).unwrap();
        conn.execute_batch(super::lapse_watch::UNDO_V15).unwrap();
        conn.execute_batch(super::propose_migration::UNDO_V14)
            .unwrap();
        conn.execute_batch(super::asks_migration::UNDO_V13).unwrap();
        conn.execute_batch(UNDO_V12).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..11] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            kept.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
    }
    assert!(
        kept.iter()
            .any(|(t, _, r)| t == "proposals" && r.len() == 2)
    );

    super::wire_migration::through_v24(&path);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    for (table, cols, before) in &kept {
        assert_eq!(&rows(store.connection(), table, cols), before, "{table}");
    }
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(schema(store.connection()), schema(fresh.connection()));

    let session = SessionRecord {
        id: crate::ids::session_id(t("12:00")).unwrap(),
        role: AgentRole::Investigator,
        workstream: Some(workstream.clone()),
        thread: None,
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
    let brief = store
        .save_session(&session, t("12:00").into())
        .unwrap()
        .brief;
    assert_eq!(brief.workstream.unwrap().id, workstream);
    assert_eq!(store.intake_cursor().unwrap(), None);
    assert_eq!(store.begin_intake().unwrap(), newest);
}
