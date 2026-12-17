//! A sender change ends consent, including a manual countdown and unconnected retries.
use super::*;
use crate::effects::PostAnswer;
use armageddon_proto::local_api::autonomy::{ApplyAutonomy, AutonomyChange};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Identity {
    A,
    B,
    Renamed,
    Absent,
    OtherSystem,
}

fn declaration(who: Identity) -> Hello {
    let mut h = hello("slack", world_kinds("slack"));
    if who != Identity::Absent {
        h.account = Some(
            serde_json::from_value(json!({
                "id": if who == Identity::B { "UB" } else { "UA" },
                "name": "same",
                "display_name": if who == Identity::Renamed { "New label" } else { "Old label" },
            }))
            .unwrap(),
        );
    }
    if who == Identity::OtherSystem {
        h.system = "chat".try_into().unwrap();
    }
    assert!(h.check().is_empty(), "{:?}", h.check());
    h
}

fn announce(store: &mut Store, who: Identity, now: jiff::Timestamp) -> Hello {
    let h = declaration(who);
    let changes = store.set_hello(&bridge("slack"), &h, now).unwrap();
    assert!(changes.effects.is_empty());
    h
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    Auto,
    ScopedAuto,
    Countdown,
    You,
    CountdownReopen,
    YouReopen,
    RetryHello,
    RetryResume,
}

fn policy(store: &mut Store, path: Path) {
    let level = match path {
        Path::Countdown | Path::You | Path::CountdownReopen | Path::YouReopen => {
            Level::Countdown { seconds: 120 }
        }
        _ => Level::Auto,
    };
    let request = ApplyAutonomy {
        revision: store.autonomy().unwrap().revision.unwrap(),
        change: AutonomyChange::Set {
            bridge: bridge("slack"),
            kind: "message.reply".parse().unwrap(),
            scope: (path == Path::ScopedAuto).then(|| "c".parse().unwrap()),
            level,
            confirmed: level == Level::Auto,
        },
    };
    store.apply_autonomy(&request, t("11:18")).unwrap();
}

fn posts(from: Identity, via: Option<Identity>, to: Identity, path: Path) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("isolated.db");
    let reopen = matches!(
        path,
        Path::CountdownReopen | Path::YouReopen | Path::RetryResume
    );
    let mut store = if reopen {
        let mut store = Store::open(&db).unwrap();
        populate(&mut store);
        store
    } else {
        world()
    };
    let id = bridge("slack");
    let first = announce(&mut store, from, t("11:00"));
    dana_under(&mut store, "c");
    let manual = matches!(path, Path::You | Path::YouReopen);
    let retry = matches!(path, Path::RetryHello | Path::RetryResume);
    let fresh = matches!(path, Path::Auto | Path::ScopedAuto);
    let pending = manual.then(|| reply(&mut store, "manual"));
    policy(&mut store, path);
    let reviewed = store.autonomy().unwrap().revision;
    let mut original = None;
    let mut prior = None;
    if let Some(card) = pending {
        let approval = store
            .approve(&approve_params(&store, &card), t("11:18"))
            .unwrap();
        assert!(matches!(
            approval.effects.as_slice(),
            [Effect::WakeAt { .. }]
        ));
        original = Some(counting(&store, &card).0);
    } else if !fresh {
        let (card, out) = propose_reply(&mut store, "under-first-account");
        if retry {
            let [
                Effect::Post {
                    key, call, body, ..
                },
            ] = out.effects.as_slice()
            else {
                panic!("no first reservation")
            };
            prior = Some((key.clone(), *call, body.clone()));
        } else {
            original = Some(counting(&store, &card).0);
        }
    }
    if let Some(approval) = &original {
        assert_eq!(
            approval.by,
            if manual {
                Approver::You
            } else {
                Approver::Countdown
            }
        );
    }
    if let Some(mid) = via {
        announce(&mut store, mid, t("11:18"));
        assert!(
            !store
                .bridge_hello(&id, t("11:18"))
                .unwrap()
                .effects
                .iter()
                .any(|e| matches!(e, Effect::Post { .. }))
        );
    }
    let at = ts("11:18:01");
    if let Some((key, call, _)) = &prior {
        store
            .post_answered(key, *call, PostAnswer::NotDelivered("offline".into()), at)
            .unwrap();
    }
    let last = announce(&mut store, to, if fresh { t("11:18") } else { at });
    let changed = store.autonomy().unwrap().revision != reviewed;
    assert_eq!(changed, first != last || via.is_some());
    let mut effects = Vec::new();
    if path != Path::RetryResume {
        effects.extend(store.bridge_hello(&id, at).unwrap().effects);
    }
    if reopen {
        // RetryResume models shutdown after the committed hello and before bridge_hello.
        drop(store);
        store = Store::open(&db).unwrap();
        effects.extend(store.resume(at).unwrap().effects);
    }
    let stored = store
        .hellos()
        .unwrap()
        .into_iter()
        .find(|s| s.bridge == id)
        .unwrap();
    assert_eq!(stored.hello, last);
    if fresh {
        let (_, out) = store
            .propose(&dev(&previews()[0], "new"), &Author::Dev, &Accept, at)
            .unwrap();
        effects.extend(out.effects);
    } else if !retry {
        effects.extend(store.wake(t("11:20")).unwrap().effects);
    }
    let posted = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Post { .. }))
        .count();
    assert!(posted <= 1);
    if posted == 1 {
        let Effect::Post {
            bridge,
            key,
            call,
            body,
        } = effects
            .iter()
            .find(|e| matches!(e, Effect::Post { .. }))
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(bridge, &id);
        let saved: Vec<u8> = store
            .connection()
            .query_row(
                "SELECT body FROM actions WHERE idempotency_key=?1",
                [key.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(body, &saved);
        let Some(ProposalState::Sending { approval, .. }) = store.action_state(key).unwrap() else {
            panic!("no stored send")
        };
        assert_eq!(&approval.idempotency_key, key);
        if let Some(counted) = original {
            assert_eq!(approval, counted);
        } else {
            assert_eq!(approval.by, Approver::Auto);
        }
        if let Some((old_key, old_call, old_body)) = prior {
            assert_eq!(key, &old_key);
            assert_eq!(*call, old_call + 1);
            assert_eq!(body, &old_body);
        }
    }
    assert_eq!(count(&store, "actions"), i64::from(retry || posted > 0));
    posted == 1
}

fn compare(from: Identity, via: Option<Identity>, to: Identity, allowed: bool) {
    use Path::*;
    let paths = [
        Auto,
        ScopedAuto,
        Countdown,
        You,
        CountdownReopen,
        YouReopen,
        RetryHello,
        RetryResume,
    ];
    let sent = paths
        .into_iter()
        .filter(|&p| posts(from, via, to, p))
        .collect::<Vec<_>>();
    assert_eq!(
        sent,
        if allowed { paths.as_slice() } else { &[] },
        "paths producing Post under {to:?}"
    );
}

use Identity::*;

#[test]
fn changed_account_id() {
    compare(A, None, B, false);
}
#[test]
fn account_disappears() {
    compare(A, None, Absent, false);
}
#[test]
fn account_appears() {
    compare(Absent, None, B, false);
}
#[test]
fn account_changed_through_absence() {
    compare(A, Some(Absent), B, false);
}
#[test]
fn switch_and_back() {
    compare(A, Some(B), A, false);
}
#[test]
fn changed_system_same_id() {
    compare(A, None, OtherSystem, false);
}
#[test]
fn unchanged_identity() {
    compare(A, None, A, true);
}
#[test]
fn display_label_only() {
    compare(A, None, Renamed, true);
}
#[test]
fn no_account_on_either_hello() {
    compare(Absent, None, Absent, true);
}

#[test]
fn sender_change_requires_both_new_consent_and_new_scope_evidence() {
    let mut store = world();
    announce(&mut store, A, t("11:00"));
    dana_under(&mut store, "c");
    policy(&mut store, Path::ScopedAuto);
    set(&mut store, "jira", "ticket.transition", None, Level::Auto).unwrap();
    set(&mut store, "slack", "message.react", None, Level::Never).unwrap();
    set(
        &mut store,
        "slack",
        "message.react",
        Some("c"),
        Level::Countdown { seconds: 10 },
    )
    .unwrap();
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    set(&mut store, "slack", "message.send", Some("c"), Level::Never).unwrap();
    let targets = count(&store, "target_scopes");
    announce(&mut store, B, t("11:01"));
    assert_eq!(targets, count(&store, "target_scopes"));
    let rules = store.autonomy().unwrap();
    let level = |kind: &str| {
        rules
            .kinds
            .iter()
            .find(|k| k.kind.as_str() == kind)
            .unwrap()
            .level
    };
    let within = |kind: &str| {
        rules
            .overrides
            .iter()
            .find(|k| k.kind.as_str() == kind)
            .unwrap()
            .level
    };
    assert_eq!(level("ticket.transition"), Level::Auto);
    assert_eq!(level("message.react"), Level::Never);
    assert_eq!(level("message.send"), Level::Ask);
    assert_eq!(within("message.react"), Level::Never);
    assert_eq!(within("message.send"), Level::Never);
    assert_eq!(within("message.reply"), Level::Ask);
    policy(&mut store, Path::ScopedAuto);
    let (id, out) = propose_reply(&mut store, "uncertain");
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert!(out.effects.is_empty());
    dana_under(&mut store, "c");
    let (_, out) = propose_reply(&mut store, "confirmed");
    assert!(matches!(&out.effects[..], [Effect::Post { .. }]));
}

#[test]
fn a_rejected_hello_rolls_back_retirement_and_consent() {
    let mut store = world();
    announce(&mut store, A, t("11:00"));
    dana_under(&mut store, "c");
    policy(&mut store, Path::Countdown);
    let id = reply(&mut store, "armed");
    let old = counting(&store, &id).0;
    let before = dump(&store);
    let rules = store.autonomy().unwrap();
    let hellos = store.hellos().unwrap();
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_hello AFTER UPDATE ON scopes
         BEGIN SELECT RAISE(ABORT, 'failed scope'); END;",
        )
        .unwrap();
    assert!(
        store
            .set_hello(&bridge("slack"), &declaration(B), t("11:17"))
            .is_err()
    );
    assert_eq!(store.hellos().unwrap(), hellos);
    assert_eq!(store.autonomy().unwrap(), rules);
    assert_eq!(dump(&store), before);
    store
        .connection()
        .execute_batch("DROP TRIGGER fail_hello")
        .unwrap();
    announce(&mut store, B, t("11:17"));
    assert!(withdrawn(&store, &old.idempotency_key).is_some());
}

#[test]
fn restore_explains_the_original_sender_even_after_reopen_and_switch_back() {
    use armageddon_proto::local_api::proposals::{DismissProposal, RestoreProposal};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("restore.db");
    let mut store = Store::open(&db).unwrap();
    populate(&mut store);
    announce(&mut store, A, t("11:00"));
    let id = reply(&mut store, "old");
    store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(
                    json!({"in":"slack:msg:C0123:1734259200.000100", "text":"Unfinished"}),
                ),
            },
            t("11:18"),
        )
        .unwrap();
    store
        .dismiss(&DismissProposal { id: id.clone() }, t("11:19"))
        .unwrap();
    let before = get(&store, &id);
    assert!(before.action.as_ref().unwrap().draft.is_some());
    announce(&mut store, B, t("11:19"));
    announce(&mut store, A, t("11:18"));
    drop(store);
    let mut store = Store::open(&db).unwrap();
    let after = serde_json::to_value(get(&store, &id)).unwrap();
    let mut expected = serde_json::to_value(before).unwrap();
    expected["action"]["bridge_change"] = json!("sender_changed");
    assert_eq!(after, expected);
    let history = dump(&store);
    let err = refused(store.restore(&RestoreProposal { id: id.clone() }, t("11:22")));
    assert_eq!(err.code, ApiErrorCode::Conflict);
    assert!(err.message.contains("changed senders"));
    assert_eq!(
        err.bridge_change(),
        Some(&armageddon_proto::local_api::wire::BridgeChange::SenderChanged)
    );
    assert_eq!(
        err.details.conflicts,
        [ProposalConflict {
            id,
            revision: Some(1),
            state: StateName::Dismissed
        }]
    );
    assert_eq!(dump(&store), history);
    assert!(
        store
            .connection()
            .execute("UPDATE proposals SET sender_changed=0", [])
            .is_err()
    );
}

fn waiting_for_hello(store: &Store) {
    let id = bridge("slack");
    assert!(!store.has_hello(&id).unwrap());
    assert!(store.hellos().unwrap().iter().all(|h| h.bridge != id));
    let rules = store.autonomy().unwrap();
    assert!(rules.kinds.iter().all(|k| k.bridge != id));
    assert!(rules.overrides.iter().all(|k| k.bridge != id));
    assert!(store.has_hello(&bridge("jira")).unwrap());
}

#[test]
fn edits_and_rotation_hold_the_first_sender_across_restart() {
    use crate::store::{KeyringChange, Mode};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("changed.db");
    let mut store = Store::open(&db).unwrap();
    populate(&mut store);
    let id = bridge("slack");
    announce(&mut store, A, t("11:10"));
    let card = reply(&mut store, "reviewed");
    let item = approve_params(&store, &card);
    let other = reply(&mut store, "other");
    let group = ApproveGroup {
        items: vec![item.clone(), approve_params(&store, &other)],
    };
    let edit = edit_params(&store, &card, get(&store, &card).action.unwrap().payload);
    policy(&mut store, Path::Countdown);
    let timer = reply(&mut store, "timer");
    let old = counting(&store, &timer).0;
    let mode = store
        .keyring_basis(&id)
        .unwrap()
        .registration()
        .unwrap()
        .mode
        .clone();
    store.update_bridge(&id, "renamed", &mode).unwrap();
    drop(store);
    let mut store = Store::open(&db).unwrap();
    assert!(store.has_hello(&id).unwrap());
    assert_eq!(counting(&store, &timer).0, old);
    let new_url = Mode::Url("http://127.0.0.1:47901".try_into().unwrap());
    store.update_bridge(&id, "renamed", &new_url).unwrap();
    waiting_for_hello(&store);
    // Edit back, then rotate. Neither can erase the first sender or
    // restore its URL facts, even when the daemon dies before hello.
    store.update_bridge(&id, "renamed", &mode).unwrap();
    let basis = store.keyring_basis(&id).unwrap();
    let stage = store.stage_keyring(&basis).unwrap().unwrap();
    store
        .activate_keyring(&basis, Some(&stage), KeyringChange::Rotate)
        .unwrap()
        .unwrap();
    drop(store);
    let mut store = Store::open(&db).unwrap();
    waiting_for_hello(&store);
    let before = dump(&store);
    let now = t("11:19");
    let unavailable = refused(store.approve(&item, now));
    assert_eq!(unavailable.code, ApiErrorCode::Unavailable);
    assert_eq!(unavailable.bridge_change(), None);
    assert_eq!(
        refused(store.approve_group(&group, now)).code,
        ApiErrorCode::Unavailable
    );
    assert_eq!(
        refused(store.edit_and_approve(&edit, &Accept, now)).code,
        ApiErrorCode::Unavailable
    );
    assert!(
        store
            .propose(&dev(&previews()[0], "new"), &Author::Dev, &Accept, now)
            .is_err()
    );
    assert_eq!(dump(&store), before);
    let out = store.wake(t("11:20")).unwrap();
    assert!(out.effects.is_empty());
    assert_eq!(get(&store, &timer).brief.state, ProposalState::Pending);
    assert!(withdrawn(&store, &old.idempotency_key).is_some());
    assert_eq!(count(&store, "actions"), 0);

    // Roll back the entire comparison, including the marker deletion.
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_fresh AFTER UPDATE ON scopes
        BEGIN SELECT RAISE(ABORT, 'reject'); END;",
        )
        .unwrap();
    assert!(store.set_hello(&id, &declaration(B), now).is_err());
    waiting_for_hello(&store);
    assert_eq!(get(&store, &card).brief.state, ProposalState::Pending);
    store
        .connection()
        .execute_batch("DROP TRIGGER fail_fresh")
        .unwrap();
    announce(&mut store, B, now);
    assert!(store.has_hello(&id).unwrap());
    assert!(matches!(
        get(&store, &card).brief.state,
        ProposalState::Withdrawn { .. }
    ));
    assert_eq!(
        refused(store.approve(&item, now)).code,
        ApiErrorCode::Conflict
    );
    let (fresh, out) = propose_reply(&mut store, "fresh");
    assert!(out.effects.is_empty());
    assert_eq!(get(&store, &fresh).brief.state, ProposalState::Pending);
}

#[test]
fn credential_changes_and_command_environment_need_a_fresh_hello() {
    use crate::store::{CommandSpec, EnvValue, EnvVar, KeyringChange, Mode};
    let mut store = world();
    let id = bridge("slack");
    announce(&mut store, A, t("11:00"));
    policy(&mut store, Path::Auto);
    let (_, out) = propose_reply(&mut store, "held");
    let [Effect::Post { key, call, .. }] = out.effects.as_slice() else {
        panic!()
    };
    assert!(store.action_call_current(&id, key, *call, true).unwrap());
    let basis = store.keyring_basis(&id).unwrap();
    let stage = store.stage_keyring(&basis).unwrap().unwrap();
    store
        .activate_keyring(&basis, Some(&stage), KeyringChange::Rotate)
        .unwrap()
        .unwrap();
    waiting_for_hello(&store);
    assert!(!store.action_call_current(&id, key, *call, true).unwrap());
    let no_call = |out: Executed| {
        assert!(
            out.effects
                .iter()
                .all(|e| matches!(e, Effect::WakeAt { .. }))
        )
    };
    no_call(
        store
            .post_answered(
                key,
                *call,
                PostAnswer::NotDelivered("held".into()),
                t("11:18"),
            )
            .unwrap(),
    );
    no_call(store.resume(t("11:19")).unwrap());
    no_call(store.bridge_hello(&id, t("11:19")).unwrap());
    announce(&mut store, Renamed, t("11:19"));
    let resumed = store.bridge_hello(&id, t("11:19")).unwrap();
    assert!(matches!(&resumed.effects[..], [Effect::Post { key: same, .. }] if same == key));

    let mut cmd = CommandSpec {
        program: "fake".into(),
        path: "/fake".into(),
        args: vec![],
        cwd: None,
        env: vec![EnvVar {
            name: "FIXTURE".into(),
            value: EnvValue::Plain("one".into()),
        }],
    };
    for value in ["one", "two"] {
        cmd.env[0].value = EnvValue::Plain(value.into());
        store
            .update_bridge(&id, "slack", &Mode::Command(cmd.clone()))
            .unwrap();
        waiting_for_hello(&store);
        announce(&mut store, A, t("11:20"));
    }
    let basis = store.keyring_basis(&id).unwrap();
    let stage = store.stage_keyring(&basis).unwrap().unwrap();
    let update = KeyringChange::Update {
        name: "slack".into(),
        mode: Mode::Command(cmd),
    };
    store
        .activate_keyring(&basis, Some(&stage), update)
        .unwrap()
        .unwrap();
    waiting_for_hello(&store);
    no_call(store.resume(t("11:21")).unwrap());
    announce(&mut store, B, t("11:22"));
    no_call(store.resume(t("11:23")).unwrap());
    let (new, out) = propose_reply(&mut store, "next");
    assert!(out.effects.is_empty());
    assert_eq!(get(&store, &new).brief.state, ProposalState::Pending);
}
