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

    super::wire_migration::through_v24(&path);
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

#[test]
fn only_authority_changes_in_a_hello_invalidate_a_dialog() {
    let mut store = world();
    let id = bridge("slack");
    let mut h = hello_with("slack", world_kinds("slack"), &[("mentions", "Mentions")]);
    store.set_hello(&id, &h, t("11:19")).unwrap();
    let snapshot = version(&store);
    store.set_heard(&id, t("11:20").into()).unwrap();
    store.set_hello(&id, &h, t("11:20")).unwrap();
    h.message = Some("caught up".into());
    store.set_hello(&id, &h, t("11:20")).unwrap();
    super::autonomy::dana_under(&mut store, "mentions");
    assert_eq!(version(&store), snapshot);

    let base = serde_json::to_value(&h).unwrap();
    for path in [
        "/account",
        "/bridge/version",
        "/base_url",
        "/action_kinds/0/label",
        "/action_kinds/0/preconditions",
        "/scopes/0/label",
        "/scopes/0/id",
    ] {
        let old = change(&store, Some("mentions"), Level::Auto);
        let mut altered = base.clone();
        altered["account"] = Value::Null;
        *altered.pointer_mut(path).unwrap() = match path {
            "/account" => json!({"id":"different"}),
            "/base_url" => json!("http://127.0.0.1:47901"),
            "/action_kinds/0/preconditions" => json!(["exists"]),
            _ => json!("different"),
        };
        let next: Hello = serde_json::from_value(altered).unwrap();
        store.set_hello(&id, &next, t("11:18")).unwrap();
        assert_ne!(version(&store), old.revision, "{path}");
        store.set_hello(&id, &h, t("11:18")).unwrap();
        denied(&mut store, &old, ApiErrorCode::Conflict, None);
    }
}

#[test]
fn registration_edits_cover_the_environment_without_exposing_it() {
    use crate::store::{CommandSpec, EnvValue, EnvVar};
    let mut store = world();
    let id = bridge("slack");
    let mut cmd = CommandSpec {
        program: "test".into(),
        path: "/test".into(),
        args: vec![],
        cwd: None,
        env: vec![EnvVar {
            name: "TEST_ENVIRONMENT".into(),
            value: EnvValue::Plain("fixture-only".into()),
        }],
    };
    for value in ["fixture-only", "changed-value"] {
        let prior = change(&store, None, Level::Ask);
        cmd.env[0].value = EnvValue::Plain(value.into());
        store
            .update_bridge(&id, "slack", &Mode::Command(cmd.clone()))
            .unwrap();
        denied(&mut store, &prior, ApiErrorCode::Conflict, None);
        let wire = serde_json::to_string(&store.autonomy().unwrap()).unwrap();
        assert!(!wire.contains("TEST_ENVIRONMENT") && !wire.contains(value));
    }
    let old = change(&store, None, Level::Auto);
    store.set_bridge_enabled(&id, false, t("11:20")).unwrap();
    store.set_bridge_enabled(&id, true, t("11:20")).unwrap();
    denied(&mut store, &old, ApiErrorCode::Conflict, None);
    let old = change(&store, None, Level::Auto);
    store.mark_bridge_removing(&id).unwrap();
    denied(&mut store, &old, ApiErrorCode::Conflict, None);
    let current = change(&store, None, Level::Auto);
    denied(&mut store, &current, ApiErrorCode::NotFound, None);
}

#[test]
fn invalid_changes_leave_the_revision_and_rules_intact() {
    let mut store = world();
    declare_scopes(&mut store);
    for (target, within, level, confirmed, path) in [
        (
            "message.reply",
            None,
            Level::Countdown { seconds: 0 },
            false,
            "change.seconds",
        ),
        (
            "message.reply",
            None,
            Level::Countdown { seconds: 3601 },
            false,
            "change.seconds",
        ),
        (
            "message.reply",
            None,
            Level::Auto,
            false,
            "change.confirmed",
        ),
        (
            "message.reply",
            None,
            Level::Never,
            true,
            "change.confirmed",
        ),
        (
            "message.reply",
            Some("project:PAY"),
            Level::Ask,
            false,
            "change.scope",
        ),
        (
            "ticket.transition",
            None,
            Level::Never,
            false,
            "change.kind",
        ),
        ("test.echo", None, Level::Never, false, "change.kind"),
    ] {
        let mut request = change(&store, within, level);
        let AutonomyChange::Set {
            kind: k,
            confirmed: c,
            ..
        } = &mut request.change
        else {
            panic!()
        };
        *k = kind(target);
        *c = confirmed;
        denied(
            &mut store,
            &request,
            ApiErrorCode::InvalidParams,
            Some(path),
        );
    }
    let missing = remove(&store, false);
    denied(&mut store, &missing, ApiErrorCode::NotFound, None);
}

#[test]
fn removal_requires_a_listed_kind_even_when_the_scope_has_gone() {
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
    let old = remove(&store, false);
    store
        .set_hello(
            &bridge("slack"),
            &hello("slack", world_kinds("splunk")),
            t("11:18"),
        )
        .unwrap();
    denied(&mut store, &old, ApiErrorCode::Conflict, None);
    let hidden = remove(&store, false);
    denied(
        &mut store,
        &hidden,
        ApiErrorCode::InvalidParams,
        Some("change.kind"),
    );
    store
        .set_hello(
            &bridge("slack"),
            &hello("slack", world_kinds("slack")),
            t("11:18"),
        )
        .unwrap();
    let reset = change(&store, Some("mentions"), Level::Ask);
    denied(
        &mut store,
        &reset,
        ApiErrorCode::InvalidParams,
        Some("change.scope"),
    );
    let remove = remove(&store, false);
    apply(&mut store, &remove);
    assert!(store.autonomy().unwrap().overrides.is_empty());
}

#[test]
fn a_vendor_kind_has_a_base_level_but_legacy_overrides_can_only_be_removed() {
    let mut store = world();
    let vendor = kind("acme.do_thing");
    let h = hello_with(
        "slack",
        json!([decl("test.echo",&[]),{"kind":vendor,"label":"Do it","payload_schema":{"type":"object"}}]),
        &[("mentions", "Mentions")],
    );
    store.set_hello(&bridge("slack"), &h, t("11:10")).unwrap();
    let mut request = change(&store, None, Level::Ask);
    let AutonomyChange::Set { kind: k, .. } = &mut request.change else {
        panic!()
    };
    *k = vendor.clone();
    apply(&mut store, &request);
    request.revision = version(&store);
    let AutonomyChange::Set { scope: s, .. } = &mut request.change else {
        panic!()
    };
    *s = Some(scope("mentions"));
    denied(
        &mut store,
        &request,
        ApiErrorCode::InvalidParams,
        Some("change.scope"),
    );
    store.connection().execute("INSERT INTO autonomy_overrides (bridge_id,kind,scope,level,confirmed,set_at) VALUES ('slack','acme.do_thing','mentions','ask',0,0)",[]).unwrap();
    request.revision = version(&store);
    request.change = AutonomyChange::Remove {
        bridge: bridge("slack"),
        kind: vendor,
        scope: scope("mentions"),
        confirmed: false,
    };
    apply(&mut store, &request);
    assert!(store.autonomy().unwrap().overrides.is_empty());
}

#[test]
fn a_failure_after_writing_rolls_back_the_rule_version_and_deadline() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    reply(&mut store, "pending");
    let old = (store.autonomy().unwrap(), dump(&store));
    let request = change(&store, None, Level::Never);
    store.connection().execute_batch("CREATE TEMP TRIGGER blocked BEFORE DELETE ON countdowns BEGIN SELECT RAISE(ABORT,'test rollback'); END;").unwrap();
    assert!(matches!(
        store.apply_autonomy(&request, t("11:20")),
        Err(CallError::Store(_))
    ));
    assert_eq!((store.autonomy().unwrap(), dump(&store)), old);
    store
        .connection()
        .execute_batch("DROP TRIGGER blocked")
        .unwrap();
    let out = apply(&mut store, &request);
    assert_eq!(out.changed.len(), 1);
}

#[test]
fn exhaustion_rotates_the_prefix_without_blocking_removal() {
    let mut store = world();
    store
        .connection()
        .execute(
            "UPDATE autonomy_revision SET counter=9223372036854775806",
            [],
        )
        .unwrap();
    let old = change(&store, None, Level::Auto);
    store.forget_bridge(&bridge("slack"), t("11:18")).unwrap();
    let new = version(&store);
    assert_ne!(
        old.revision.as_str().split('-').next(),
        new.as_str().split('-').next()
    );
    denied(&mut store, &old, ApiErrorCode::Conflict, None);
}

#[test]
fn equal_writes_via_either_writer_invalidate_an_older_revision() {
    let mut store = world();
    for within in [None, Some("mentions")] {
        declare_scopes(&mut store);
        let request = change(&store, within, Level::Ask);
        apply(&mut store, &request);
        let again = change(&store, within, Level::Ask);
        apply(&mut store, &again);
        let old = change(&store, within, Level::Auto);
        set(&mut store, "slack", "message.reply", within, Level::Ask).unwrap();
        denied(&mut store, &old, ApiErrorCode::Conflict, None);
    }
}

#[test]
fn request_autonomy_defaults_to_auto_rotates_revision_and_cleans_up_on_removal() {
    use armageddon_proto::local_api::autonomy::RequestLevel;

    let mut store = world();
    let mut h = hello(
        "slack",
        serde_json::json!([{"kind":"message.reply","label":"Reply"}]),
    );
    h.request_kinds = serde_json::from_value(serde_json::json!([
        {"kind": "test.ping"},
        {"kind": "scan"},
        {"kind": "thread", "label": "Read a thread"},
        {"kind": "search", "label": "Search", "sensitive": true}
    ]))
    .unwrap();
    store.set_hello(&bridge("slack"), &h, t("11:05")).unwrap();

    // Only non-scan, non-test.ping requests are listed, all defaulting to Auto.
    let initial = store.autonomy().unwrap();
    assert_eq!(initial.requests.len(), 2);
    assert_eq!(initial.requests[0].kind.as_str(), "thread");
    assert_eq!(initial.requests[0].level, RequestLevel::Auto);
    assert_eq!(initial.requests[1].kind.as_str(), "search");
    assert_eq!(initial.requests[1].level, RequestLevel::Auto);
    assert!(store.request_autonomy().unwrap().is_empty());

    // Setting a request rotates revision and persists.
    let rev = initial.revision.unwrap();
    let (applied, _) = store
        .apply_autonomy(
            &ApplyAutonomy {
                revision: rev.clone(),
                change: AutonomyChange::SetRequest {
                    bridge: bridge("slack"),
                    kind: "search".parse().unwrap(),
                    level: RequestLevel::Ask,
                },
            },
            t("11:06"),
        )
        .unwrap();
    assert_ne!(applied.revision, rev);
    assert_eq!(applied.requests[1].level, RequestLevel::Ask);
    assert_eq!(
        store
            .request_autonomy()
            .unwrap()
            .get(&(bridge("slack"), "search".parse().unwrap())),
        Some(&RequestLevel::Ask)
    );

    // test.ping, scan, and undeclared request kinds are refused.
    for bad in ["test.ping", "scan", "object"] {
        let req = ApplyAutonomy {
            revision: version(&store),
            change: AutonomyChange::SetRequest {
                bridge: bridge("slack"),
                kind: bad.parse().unwrap(),
                level: RequestLevel::Never,
            },
        };
        denied(
            &mut store,
            &req,
            ApiErrorCode::InvalidParams,
            Some("change.kind"),
        );
    }

    // Forgetting the bridge cleans up its request autonomy rows.
    store.forget_bridge(&bridge("slack"), t("11:10")).unwrap();
    assert!(store.request_autonomy().unwrap().is_empty());
}
