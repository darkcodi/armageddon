//! Settings → Autonomy writes are bound to the exact snapshot the person saw.
use super::autonomy::{declare_scopes, kind, scope, set};
use super::wire_migration::UNDO_V22;
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::effects::Executed;
use crate::store::schema::MIGRATIONS;
use armageddon_proto::local_api::autonomy::{
    ApplyAutonomy, Autonomy, AutonomyChange, AutonomyRevision, Level, RemoveOverride,
};
use rusqlite::Connection;

fn version(store: &Store) -> AutonomyRevision {
    store.autonomy().unwrap().revision.unwrap()
}

fn change(store: &Store, within: Option<&str>, level: Level) -> ApplyAutonomy {
    ApplyAutonomy {
        revision: version(store),
        change: AutonomyChange::Set {
            bridge: bridge("slack"),
            kind: kind("message.reply"),
            scope: within.map(scope),
            level,
            confirmed: level == Level::Auto,
        },
    }
}

fn remove(store: &Store, confirmed: bool) -> ApplyAutonomy {
    ApplyAutonomy {
        revision: version(store),
        change: AutonomyChange::Remove {
            bridge: bridge("slack"),
            kind: kind("message.reply"),
            scope: scope("mentions"),
            confirmed,
        },
    }
}

fn apply(store: &mut Store, request: &ApplyAutonomy) -> Executed {
    let (applied, out) = store.apply_autonomy(request, t("11:19")).unwrap();
    assert_ne!(applied.revision, request.revision);
    assert_eq!(Autonomy::from(applied), store.autonomy().unwrap());
    out
}

#[track_caller]
fn denied(store: &mut Store, request: &ApplyAutonomy, code: ApiErrorCode, path: Option<&str>) {
    let before = (dump(store), store.autonomy().unwrap());
    let error = refused(store.apply_autonomy(request, t("11:19")));
    assert_eq!(error.code, code, "{request:?}");
    assert_eq!(error.details.path.as_deref(), path);
    assert_eq!(before, (dump(store), store.autonomy().unwrap()));
}

#[test]
fn two_writers_racing_the_same_snapshot_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let mut left = Store::open(&path).unwrap();
    populate(&mut left);
    let mut right = Store::open(&path).unwrap();
    let a = change(&left, None, Level::Auto);
    let b = change(&right, None, Level::Never);
    assert_eq!(a.revision, b.revision);
    let start = std::sync::Barrier::new(2);
    let (x, y) = std::thread::scope(|threads| {
        let other = threads.spawn(|| {
            start.wait();
            left.apply_autonomy(&a, t("11:19"))
        });
        start.wait();
        let result = right.apply_autonomy(&b, t("11:19"));
        (other.join().unwrap(), result)
    });
    let (winner, loser) = if x.is_ok() { (x, y) } else { (y, x) };
    assert_eq!(refused(loser).code, ApiErrorCode::Conflict);
    let (snapshot, out) = winner.unwrap();
    assert_eq!(out, Executed::default());
    assert_eq!(Autonomy::from(snapshot), left.autonomy().unwrap());
    assert_eq!(left.autonomy().unwrap(), right.autonomy().unwrap());
    assert_eq!(count(&left, "autonomy_levels"), 1);
}

#[test]
fn changing_the_rule_withdraws_only_its_policy_countdown_and_conflict_writes_nothing() {
    let mut store = world();
    declare_scopes(&mut store);
    let mine = reply(&mut store, "mine");
    let rule = change(&store, Some("mentions"), Level::Countdown { seconds: 60 });
    assert_eq!(apply(&mut store, &rule), Executed::default());
    let id = reply(&mut store, "policy");
    store
        .approve(&approve_params(&store, &mine), t("11:18"))
        .unwrap();
    let kept = get(&store, &mine);
    assert_eq!(count(&store, "countdowns"), 2);
    denied(&mut store, &rule, ApiErrorCode::Conflict, None);
    let request = remove(&store, false);
    let out = apply(&mut store, &request);
    assert!(out.effects.is_empty());
    assert_eq!(out.changed.len(), 1);
    assert_eq!(out.changed[0].proposal, id);
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(get(&store, &mine), kept);
    assert_eq!(count(&store, "countdowns"), 1);
    assert_eq!(count(&store, "actions"), 0);
    denied(&mut store, &request, ApiErrorCode::Conflict, None);
}

#[test]
fn removal_checks_the_whole_snapshot_for_auto_and_never_replays_consent() {
    for other in [None, Some("dms")] {
        let mut store = world();
        declare_scopes(&mut store);
        set(
            &mut store,
            "slack",
            "message.reply",
            Some("mentions"),
            Level::Never,
        )
        .unwrap();
        let stale = remove(&store, false);
        set(&mut store, "slack", "message.reply", other, Level::Auto).unwrap();
        denied(&mut store, &stale, ApiErrorCode::Conflict, None);
        let missing = remove(&store, false);
        denied(
            &mut store,
            &missing,
            ApiErrorCode::InvalidParams,
            Some("change.confirmed"),
        );
        let confirmed = remove(&store, true);
        set(&mut store, "slack", "message.reply", other, Level::Ask).unwrap();
        set(&mut store, "slack", "message.reply", other, Level::Auto).unwrap();
        denied(&mut store, &confirmed, ApiErrorCode::Conflict, None);
        let current = remove(&store, true);
        apply(&mut store, &current);
        assert_eq!(
            count(&store, "autonomy_overrides WHERE scope='mentions'"),
            0
        );
    }
}

#[test]
fn an_identical_registration_at_the_same_time_invalidates_old_consent() {
    let mut store = world();
    let old = change(&store, None, Level::Auto);
    let slack = bridge("slack");
    let original = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == slack)
        .unwrap();
    store.forget_bridge(&slack, t("08:00")).unwrap();
    store.insert_bridge(&original).unwrap();
    store
        .set_hello(&slack, &hello("slack", world_kinds("slack")), t("08:00"))
        .unwrap();
    denied(&mut store, &old, ApiErrorCode::Conflict, None);
    let fresh = change(&store, None, Level::Auto);
    apply(&mut store, &fresh);
}

#[test]
fn v21_gains_a_stable_revision_without_changing_rules_or_countdowns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v21.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.reply", None, Level::Never).unwrap();
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("mentions"),
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    let pending = reply(&mut store, "policy");
    let original = get(&store, &pending);
    let mut snapshot = store.autonomy().unwrap();
    store.connection().execute_batch(UNDO_V22).unwrap();
    let old = Connection::open_in_memory().unwrap();
    for sql in &MIGRATIONS[..21] {
        old.execute_batch(sql).unwrap();
    }
    assert_eq!(schema(&old), schema(store.connection()));
    let history = |s: &Store| {
        tables(&old)
            .iter()
            .map(|name| rows(s.connection(), name, &columns(&old, name, "main")))
            .collect::<Vec<_>>()
    };
    let before = history(&store);
    drop(store);

    let store = Store::open(&path).unwrap();
    assert_eq!(before, history(&store));
    assert_eq!(get(&store, &pending), original);
    let current = version(&store);
    assert_ne!(Some(&current), snapshot.revision.as_ref());
    snapshot.revision = Some(current);
    assert_eq!(snapshot, store.autonomy().unwrap());
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(snapshot, store.autonomy().unwrap());
    let old = change(&store, None, Level::Auto);
    store
        .remove_override(
            &RemoveOverride {
                bridge: bridge("slack"),
                kind: kind("message.reply"),
                scope: scope("mentions"),
            },
            t("11:19"),
        )
        .unwrap();
    denied(&mut store, &old, ApiErrorCode::Conflict, None);
}
