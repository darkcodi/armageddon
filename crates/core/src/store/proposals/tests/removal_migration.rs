//! What can be recovered about registrations from V16.
use armageddon_proto::IdempotencyKey;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::AnswerUnknown;
use rusqlite::Connection;

use super::autonomy::set;
use super::wire_migration::UNDO_V17;
use super::workstreams_migration::{columns, rows, schema};
use super::*;
use crate::effects::{Effect, Executed};
use crate::store::schema::MIGRATIONS;

fn card(store: &mut Store, index: usize, key: &str, at: &str) -> ProposalId {
    store
        .propose(&dev(&previews()[index], key), &Author::Dev, &Accept, t(at))
        .unwrap()
        .0
        .proposal
}

fn send(store: &mut Store, id: &ProposalId) -> IdempotencyKey {
    let done = store
        .approve(&approve_params(store, id), t("11:21"))
        .unwrap();
    let ProposalState::Sending { approval, .. } = done.answer.state else {
        panic!()
    };
    approval.idempotency_key
}

fn marked(store: &Store, id: &ProposalId) -> bool {
    store
        .connection()
        .query_row(
            "SELECT orphaned FROM proposals WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn v16_requires_a_strictly_older_registration_and_no_orphaned_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v16.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let older = card(&mut store, 0, "older", "11:17");
    let tied = reply(&mut store, "tie");
    let fresh = card(&mut store, 0, "fresh", "11:19");
    let missing = card(&mut store, 1, "missing", "11:19");
    let removing = card(&mut store, 2, "removing", "11:19");
    let prior = card(&mut store, 0, "earlier-attempt", "11:20");
    let prior_key = send(&mut store, &prior);
    let in_flight = reply(&mut store, "in-flight");
    let key = send(&mut store, &in_flight);
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let countdown = reply(&mut store, "countdown");
    drop(store);

    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(UNDO_V17).unwrap();
        let old = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..16] {
            old.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&old));
        conn.execute(
            "UPDATE bridges SET created_at = (SELECT created_at FROM proposals WHERE id = ?1)
             WHERE bridge_id = 'slack'",
            [tied.as_str()],
        )
        .unwrap();
        conn.execute(
            "UPDATE actions SET orphaned_at = 5 WHERE idempotency_key = ?1",
            [prior_key.as_str()],
        )
        .unwrap();
        conn.execute_batch(
            "DELETE FROM bridges WHERE bridge_id = 'jira';
            UPDATE bridges SET removing = 1 WHERE bridge_id = 'gitlab';",
        )
        .unwrap();
        for table in [
            "proposals",
            "revisions",
            "approvals",
            "actions",
            "action_calls",
            "activity",
        ] {
            let mut cols = columns(&conn, table, "main");
            cols.retain(|c| c != "orphaned_at");
            kept.push((table, rows(&conn, table, &cols), cols));
        }
    }
    super::wire_migration::through_v24(&path);
    let mut store = Store::open(&path).unwrap();
    let conn = store.connection();
    assert_eq!(
        schema(conn),
        schema(Store::open_in_memory().unwrap().connection())
    );
    assert!(
        !conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    for (table, before, cols) in kept {
        assert_eq!(rows(conn, table, &cols), before, "{table}");
    }
    for id in [
        &older, &tied, &missing, &removing, &prior, &in_flight, &countdown,
    ] {
        assert!(marked(&store, id), "{id:?}");
    }
    assert!(!marked(&store, &fresh));
    assert_eq!(
        conn.query_row(
            "SELECT orphaned_at FROM actions WHERE idempotency_key = ?1",
            [prior_key.as_str()],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        5
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM actions WHERE orphaned_at IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );

    // Finish the interrupted removal, then retire only the old registration's cards.
    store.forget_bridge(&bridge("gitlab"), t("11:22")).unwrap();
    let out = store.withdraw_orphans(t("11:22")).unwrap();
    assert!(out.effects.is_empty());
    for id in [&older, &tied, &missing, &removing, &countdown] {
        assert!(matches!(
            get(&store, id).brief.state,
            ProposalState::Withdrawn { .. }
        ));
    }
    assert_eq!(count(&store, "countdowns"), 0);
    assert_eq!(get(&store, &fresh).brief.state, ProposalState::Pending);
    let before = dump(&store);
    assert_eq!(
        store.withdraw_orphans(t("11:23")).unwrap(),
        Executed::default()
    );
    assert_eq!(dump(&store), before);
    let resumed = store.resume(t("11:24")).unwrap();
    assert!(
        matches!(
            resumed.effects.as_slice(),
            [Effect::WakeAt { .. }, Effect::WakeAt { .. }]
        ),
        "{resumed:?}"
    );
    assert!(store.wake(t("11:45")).unwrap().effects.is_empty());
    assert_eq!(count(&store, "action_calls"), 2);
    for (id, original) in [(&prior, &prior_key), (&in_flight, &key)] {
        let state = get(&store, id).brief.state;
        assert!(matches!(state, ProposalState::Unknown { .. }));
        assert_eq!(store.action_state(original).unwrap(), Some(state));
    }
    let (_, out) = store
        .answer_unknown(
            &AnswerUnknown {
                id: in_flight.clone(),
                posted: false,
            },
            t("11:46"),
        )
        .unwrap();
    assert!(out.effects.is_empty());
    assert_eq!(
        refused(store.approve(&approve_params(&store, &in_flight), t("11:47"))).code,
        ApiErrorCode::Conflict
    );
    let outcome = super::results::outcome(
        &prior_key,
        armageddon_proto::ActionStatus::Succeeded,
        t("11:22"),
    );
    let (_, out) = store
        .outcome_pushed(&bridge("slack"), outcome, t("11:48"))
        .unwrap();
    assert!(out.effects.is_empty());
    assert!(matches!(
        get(&store, &prior).brief.state,
        ProposalState::Sent { .. }
    ));
    assert_eq!(count(&store, "actions"), 2);
    let approved = store
        .approve(&approve_params(&store, &fresh), t("11:49"))
        .unwrap();
    assert!(matches!(
        approved.answer.state,
        ProposalState::CountingDown { .. }
    ));
    let out = store.wake(t("11:51")).unwrap();
    assert!(
        matches!(out.effects.as_slice(),[Effect::Post{key: next,..}] if *next!=key && *next!=prior_key)
    );
}

#[test]
fn the_database_refuses_rebinding_approval_and_reservation() {
    let mut store = Store::open_in_memory().unwrap();
    populate(&mut store);
    let id = reply(&mut store, "before");
    let conn = store.connection();
    let approve = "INSERT INTO approvals(idempotency_key,proposal_id,revision,by,at,deadline) VALUES ('key',?1,1,'you',1,2)";
    conn.execute(approve, [id.as_str()]).unwrap();
    conn.execute("UPDATE proposals SET orphaned=1 WHERE id=?1", [id.as_str()])
        .unwrap();
    for (sql, why) in [
        (
            "UPDATE proposals SET orphaned=0 WHERE id=?1",
            "original registration",
        ),
        (
            "INSERT INTO approvals(idempotency_key,proposal_id,revision,by,at,deadline) VALUES ('new',?1,1,'you',1,2)",
            "cannot be approved",
        ),
        (
            "INSERT INTO actions(idempotency_key,proposal_id,revision,bridge_id,body,state,reserved_at) VALUES ('key',?1,1,'slack',x'00','reserved',1)",
            "cannot be sent",
        ),
    ] {
        let err = conn.execute(sql, [id.as_str()]).unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
    }
}
