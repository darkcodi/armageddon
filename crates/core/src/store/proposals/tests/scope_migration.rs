//! A V20 scope could belong to an earlier registration, even if the event itself was refreshed.

use super::super::autonomy::level_of;
use super::autonomy::{dana_under, declare_scopes, kind, set};
use super::results::{DANA, approved, outcome};
use super::wire_migration::UNDO_V21;
use super::workstreams_migration::{columns, rows, schema};
use super::*;
use crate::effects::Effect;
use crate::store::schema::MIGRATIONS;
use armageddon_proto::local_api::Approver;
use armageddon_proto::local_api::autonomy::Level;
use rusqlite::Connection;

fn rule(store: &mut Store, scope: Option<&str>, level: Level) {
    set(store, "slack", "message.reply", scope, level).unwrap();
}

fn decision(store: &Store) -> Level {
    level_of(
        store.connection(),
        &bridge("slack"),
        &kind("message.reply"),
        &json!({"in":DANA}),
    )
    .unwrap()
    .level
}

fn upgrade(mut store: Store) -> Store {
    store.connection().execute_batch(UNDO_V21).unwrap();
    crate::store::migrate(&mut store.conn, 24).unwrap();
    Store::init(store.conn).unwrap()
}

#[test]
fn v20_legacy_matches_can_only_restrict_even_with_a_fresh_duplicate() {
    let mut store = world();
    declare_scopes(&mut store);
    dana_under(&mut store, "channel:C0123");
    rule(&mut store, None, Level::Never);
    rule(&mut store, Some("mentions"), Level::Auto);
    assert_eq!(decision(&store), Level::Auto);
    let mut store = upgrade(store);
    assert_eq!(decision(&store), Level::Never);
    rule(&mut store, None, Level::Ask);
    assert_eq!(decision(&store), Level::Ask);
    rule(&mut store, Some("channel:C0123"), Level::Never);
    assert_eq!(decision(&store), Level::Never);
    assert_eq!(count(&store, "target_scopes WHERE proven=1"), 0);
    dana_under(&mut store, "mentions");
    assert_eq!(
        count(&store, "target_scopes WHERE proven=1 AND scope='mentions'"),
        3
    );
    assert_eq!(count(&store, "target_scopes WHERE proven=1"), 3);
    assert_eq!(decision(&store), Level::Never);
    rule(&mut store, Some("channel:C0123"), Level::Auto);
    assert_eq!(decision(&store), Level::Ask);
    dana_under(&mut store, "channel:C0123");
    assert_eq!(decision(&store), Level::Auto);
    let card = reply(&mut store, "current");
    assert!(matches!(
        get(&store, &card).brief.state,
        ProposalState::Sending { .. }
    ));
    assert_eq!(count(&store, "actions"), 1);
}

#[test]
fn v20_legacy_membership_cannot_bypass_an_unmatched_exception() {
    let mut store = world();
    declare_scopes(&mut store);
    rule(&mut store, None, Level::Auto);
    rule(&mut store, Some("dms"), Level::Never);
    assert_eq!(decision(&store), Level::Auto);
    let mut store = upgrade(store);
    assert_eq!(decision(&store), Level::Ask);
    let id = reply(&mut store, "unknown");
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(count(&store, "actions"), 0);
    dana_under(&mut store, "mentions");
    assert_eq!(decision(&store), Level::Auto);
}

#[test]
fn v20_reconciles_only_unproven_policy_deadlines_before_first_wake() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v20.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    declare_scopes(&mut store);
    let (failed, key, _) = approved(&mut store, "earlier");
    let failure = outcome(&key, armageddon_proto::ActionStatus::Failed, t("11:25"));
    store
        .outcome_pushed(&bridge("slack"), failure, t("11:26"))
        .unwrap();
    let actual = get(&store, &failed);
    let explicit = reply(&mut store, "explicit");
    rule(
        &mut store,
        Some("mentions"),
        Level::Countdown { seconds: 60 },
    );
    store
        .approve(&approve_params(&store, &explicit), t("11:18"))
        .unwrap();
    let mine = get(&store, &explicit);
    let ProposalState::CountingDown { approval, .. } = &mine.brief.state else {
        panic!()
    };
    assert_eq!(approval.by, Approver::You);
    let policy = reply(&mut store, "policy");
    assert_eq!(count(&store, "countdowns"), 2);
    let old = Connection::open_in_memory().unwrap();
    for sql in &MIGRATIONS[..20] {
        old.execute_batch(sql).unwrap();
    }
    // Compare every column V20 held. The V27 receipt source doesn't
    // exist before the migration and gets its own baseline on upgrade.
    let snapshot = |s: &Store| {
        let c = s.connection();
        [
            "actions",
            "activity",
            "events",
            "event_revisions",
            "revisions",
        ]
        .map(|table| rows(c, table, &columns(&old, table, "main")))
    };
    let history = snapshot(&store);
    store.connection().execute_batch(UNDO_V21).unwrap();
    assert_eq!(schema(&old), schema(store.connection()));
    drop(store);

    super::wire_migration::through_v24(&path);
    let store = Store::open(&path).unwrap();
    assert_eq!(snapshot(&store), history);
    assert_eq!(get(&store, &failed), actual);
    assert_eq!(get(&store, &explicit), mine);
    assert_eq!(get(&store, &policy).brief.state, ProposalState::Pending);
    assert_eq!(count(&store, "countdowns"), 1);
    assert_eq!(
        count(
            &store,
            "approvals WHERE withdrawn_at IS NOT NULL AND by='countdown'"
        ),
        1
    );
    assert!(
        !store
            .connection()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    let migrated = dump(&store);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(dump(&store), migrated);
    dana_under(&mut store, "mentions");
    let out = store.wake(t("11:30")).unwrap();
    let posts: Vec<_> = out
        .effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Post { key, .. } => Some(key),
            _ => None,
        })
        .collect();
    assert_eq!(posts, [&approval.idempotency_key]);
    assert_eq!(count(&store, "actions"), 2);
    assert_eq!(get(&store, &policy).brief.state, ProposalState::Pending);
}

#[test]
fn v20_an_unscoped_countdown_keeps_its_authority() {
    let mut store = world();
    rule(&mut store, None, Level::Countdown { seconds: 60 });
    let id = reply(&mut store, "base");
    let before = get(&store, &id);
    let mut store = upgrade(store);
    assert_eq!(get(&store, &id), before);
    assert!(
        store
            .wake(t("11:20"))
            .unwrap()
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Post { .. }))
    );
}
