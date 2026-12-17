//! V13 (M6-core-asks) on a V12 database made by real calls.

/// What V13 adds, undone: a database as V12 left it.
pub(super) const UNDO_V13: &str = "DROP TABLE agent_rules;
     DROP TABLE agent_asks;
     DROP INDEX agent_sessions_workstream;
     PRAGMA user_version = 12;";

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{Answer, AskBrief, AskWhat, PermissionChoice};
use armageddon_proto::local_api::agents::transcript::EntryWhat;
use armageddon_proto::local_api::dev::Target;
use armageddon_proto::local_api::ids::{ModelName, WorkstreamId};
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::workstreams::GetWorkstream;
use rusqlite::Connection;

use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;
use crate::store::{Fetched, LedgerReservation, MayPropose, NewAsk, SessionRecord};

/// A V12 database with the world, a proposal in a new workstream, and an investigator in it
/// that worked: its run, an entry, a reservation and what it fetched. V13 keeps every row, its
/// schema is a fresh V13's, and the session asks over what was there: in the Inbox beside the
/// proposals, counted on its workstream, and "Always allow" makes its rule there.
#[test]
fn a_version_12_database_gains_the_asks_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v12.db");
    let (workstream, session) = {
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
        let workstream: String = store
            .connection()
            .query_row("SELECT id FROM workstreams", [], |r| r.get(0))
            .unwrap();
        let workstream = WorkstreamId::try_from(workstream.as_str()).unwrap();
        let mut session = SessionRecord {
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
        store.save_session(&session, t("12:00").into()).unwrap();
        session.state = SessionState::Working { doing: None };
        session.running_since = Some(t("12:01").into());
        store.save_session(&session, t("12:01").into()).unwrap();
        store
            .start_run(&session.id, "run-1", t("12:01").into())
            .unwrap();
        store
            .append_entry(
                &session.id,
                t("12:02").into(),
                &EntryWhat::Words {
                    text: "Looking at checkout's p95.".into(),
                },
            )
            .unwrap();
        store
            .ledger_reserve(&LedgerReservation {
                run: "gov-1".into(),
                role: AgentRole::Investigator,
                most: Some(500_000),
                at: t("12:01").into(),
                session: Some(session.claude.clone()),
            })
            .unwrap();
        store
            .record_fetched(
                "run-1",
                "splunk:search:1",
                &Fetched::Object("{\"rows\":[]}".into()),
                t("12:03").into(),
            )
            .unwrap();
        store.begin_intake().unwrap();
        (workstream, session)
    };

    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::wire_migration::UNDO_V16).unwrap();
        conn.execute_batch(super::lapse_watch::UNDO_V15).unwrap();
        conn.execute_batch(super::propose_migration::UNDO_V14)
            .unwrap();
        conn.execute_batch(UNDO_V13).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..12] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            kept.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
    }
    for table in [
        "agent_sessions",
        "agent_runs",
        "agent_entries",
        "agent_ledger",
        "agent_fetched",
        "agent_intake",
    ] {
        assert!(
            kept.iter().any(|(t, _, r)| t == table && r.len() == 1),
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

    let proposals: u32 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM proposals WHERE needs_you = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let head = |store: &Store| {
        store
            .workstream(&GetWorkstream {
                id: workstream.clone(),
            })
            .unwrap()
            .head
            .needs_you
    };
    let before = head(&store);
    let what: AskWhat = serde_json::from_value(serde_json::json!({
        "ask": "permission", "tool": {"text": "mcp__armageddon__bridge_request", "chars": 31},
        "call": {"call": "bridge", "bridge": "splunk", "kind": "search", "params": "{}",
                 "why": {"text": "p95 by endpoint", "chars": 15}},
        "always_allow": {"rule": "bridge_request", "bridge": "splunk", "kind": "search"}
    }))
    .unwrap();
    let ask = NewAsk {
        id: crate::ids::ask_id(t("12:04")).unwrap(),
        session: session.id.clone(),
        key: "toolu_1".into(),
        what: what.clone(),
        rule: Some(r#"{"bridge_request":["splunk","search"]}"#.into()),
        asked_at: t("12:04").into(),
        by_rule: false,
    };
    let mut needing = session.clone();
    needing.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief {
            id: ask.id.clone(),
            what,
        }),
    };
    store.ask(&ask, Some(&needing)).unwrap();
    let inbox = store.inbox(t("12:05"), t("00:00").into()).unwrap();
    assert_eq!(inbox.asks.len(), 1);
    assert_eq!(inbox.asks[0].workstream.as_ref().unwrap().id, workstream);
    assert_eq!(inbox.summary.needs_you, proposals + 1);
    assert_eq!(head(&store), before + 1);

    store
        .answer_ask(
            &ask.id,
            &Answer::Permission(PermissionChoice::AlwaysAllow),
            t("12:05").into(),
            &session,
        )
        .unwrap();
    assert_eq!(
        store
            .agent_rules(&workstream, AgentRole::Investigator)
            .unwrap(),
        vec![ask.rule.clone().unwrap()]
    );
    assert_eq!(head(&store), before);
    assert_eq!(
        store
            .inbox(t("12:05"), t("00:00").into())
            .unwrap()
            .summary
            .needs_you,
        proposals
    );
}
