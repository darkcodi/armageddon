use super::results::{DANA, THREAD, approved, outcome, push};
use super::stale::dana;
use super::wire_migration::UNDO_V20;
use super::workstreams_migration::{columns, rows, schema};
use super::*;
use crate::store::schema::MIGRATIONS;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{DismissProposal, RestoreProposal, SaveDraft};
use rusqlite::Connection;

#[test]
fn v19_reconciles_a_due_countdown_before_the_first_wake() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v19.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    autonomy::set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    let id = reply(&mut store, "clock");
    let ProposalState::CountingDown { approval, .. } = get(&store, &id).brief.state else {
        panic!()
    };
    // Let real ingest write the history while hiding the card from the
    // new lookup, to reproduce the V19 countdown that missed the edit.
    store
        .connection()
        .execute(
            "UPDATE proposals SET target=NULL WHERE id=?1",
            [id.as_str()],
        )
        .unwrap();
    push(&mut store, "slack", vec![dana("edited")], t("11:18"));
    store
        .connection()
        .execute(
            "UPDATE proposals SET target=?1 WHERE id=?2",
            [DANA, id.as_str()],
        )
        .unwrap();
    store.connection().execute_batch(UNDO_V20).unwrap();
    let old = Connection::open_in_memory().unwrap();
    for sql in &MIGRATIONS[..19] {
        old.execute_batch(sql).unwrap();
    }
    assert_eq!(schema(&old), schema(store.connection()));
    drop(store);
    super::wire_migration::through_v24(&path);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(
        get(&store, &id).brief.state,
        ProposalState::Stale {
            since: t("11:18").into(),
            changed: DANA.try_into().unwrap()
        }
    );
    assert_eq!(count(&store, "countdowns"), 0);
    assert!(
        store
            .connection()
            .prepare(
                "SELECT 1 FROM approvals WHERE idempotency_key=?1 AND withdrawn_at IS NOT NULL"
            )
            .unwrap()
            .exists([approval.idempotency_key.as_str()])
            .unwrap()
    );
    assert!(store.wake(t("11:19")).unwrap().effects.is_empty());
    assert_eq!(count(&store, "actions"), 0);
    assert_eq!(count(&store, "activity"), 0);
}

#[test]
fn v19_keeps_proven_bases_and_outcomes_and_requires_review_when_unsure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    push(
        &mut store,
        "slack",
        vec![dana("second version")],
        t("11:30"),
    );
    let hidden = reply(&mut store, "hidden");
    let (failed, key, _) = approved(&mut store, "failed");
    let failure = outcome(&key, armageddon_proto::ActionStatus::Failed, t("11:25"));
    store
        .outcome_pushed(&bridge("slack"), failure, t("11:26"))
        .unwrap();
    let actual = get(&store, &failed);
    assert!(matches!(actual.brief.state, ProposalState::Failed { .. }));
    for id in [&hidden, &failed] {
        store
            .dismiss(&DismissProposal { id: id.clone() }, t("11:28"))
            .unwrap();
    }
    push(&mut store, "slack", vec![dana("third version")], t("11:16"));
    push(
        &mut store,
        "slack",
        vec![dana("fourth version")],
        t("11:15"),
    );
    let current = reply(&mut store, "current");
    store
        .save_draft(
            &SaveDraft {
                id: current.clone(),
                base_revision: 1,
                payload: Some(json!({"text":"work in progress"})),
            },
            t("11:19"),
        )
        .unwrap();
    let kept = get(&store, &current);

    // A retargeted manual edit has no context of its own. The prior
    // revision's packet must never certify the edit, even if it cites both.
    let mut root = dana("root changed");
    root["id"] = THREAD.into();
    push(&mut store, "slack", vec![root], t("11:10"));
    let manual = reply(&mut store, "manual");
    autonomy::set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    // Simulate a legacy V19 database where revision 2 had been manually retargeted to THREAD
    // before target immutability was enforced on `edit_and_approve`.
    let params = edit_params(&store, &manual, json!({"in":THREAD,"text":"To the root"}));
    let (preconditions, created_at): (String, i64) = store
        .connection()
        .query_row(
            "SELECT preconditions, created_at FROM revisions WHERE proposal_id = ?1 AND n = 1",
            [manual.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO revisions
               (proposal_id, n, payload, preconditions, payload_hash, author, created_at)
             VALUES (?1, 2, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                manual.as_str(),
                armageddon_proto::jcs::to_string(&params.payload).unwrap(),
                preconditions,
                params.payload_hash.to_string(),
                serde_json::to_string(&Author::You).unwrap(),
                created_at + 1
            ],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE proposals SET revision = 2, target = ?2 WHERE id = ?1",
            rusqlite::params![manual.as_str(), THREAD],
        )
        .unwrap();
    store
        .approve(&approve_params(&store, &manual), t("11:20"))
        .unwrap();
    assert_eq!(count(&store, "countdowns"), 1);

    store.connection().execute_batch(UNDO_V20).unwrap();
    // The columns V19 had: a later migration's new column (V45's `actions.local`) isn't history.
    let tables = [
        "revisions",
        "actions",
        "drafts",
        "activity",
        "event_revisions",
    ]
    .map(|table| (table, columns(store.connection(), table, "main")));
    let snapshot = |store: &Store| {
        tables
            .clone()
            .map(|(table, columns)| rows(store.connection(), table, &columns))
    };
    let history = snapshot(&store);
    drop(store);
    super::wire_migration::through_v24(&path);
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
    assert_eq!(count(&store, "proposal_targets"), 4);
    assert_eq!(snapshot(&store), history);
    assert_eq!(get(&store, &current), kept);
    assert_eq!(
        get(&store, &manual).brief.state,
        ProposalState::Stale {
            since: t("11:10").into(),
            changed: THREAD.try_into().unwrap()
        }
    );
    let first = dump(&store);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(dump(&store), first);
    assert!(store.wake(t("11:21")).unwrap().effects.is_empty());
    let back = store
        .restore(&RestoreProposal { id: hidden }, t("11:40"))
        .unwrap();
    assert_eq!(
        back.state,
        ProposalState::Stale {
            since: t("11:16").into(),
            changed: DANA.try_into().unwrap()
        }
    );
    store
        .restore(&RestoreProposal { id: failed.clone() }, t("11:40"))
        .unwrap();
    assert_eq!(get(&store, &failed), actual);
    assert_eq!(count(&store, "actions"), 1);
    push(&mut store, "slack", vec![dana("fifth version")], t("11:14"));
    assert_eq!(
        get(&store, &current).brief.state,
        ProposalState::Stale {
            since: t("11:14").into(),
            changed: DANA.try_into().unwrap()
        }
    );
}
