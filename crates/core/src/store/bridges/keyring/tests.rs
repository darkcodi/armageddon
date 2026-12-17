use super::*;
use crate::secrets::{MemorySecrets, Secrets};
use crate::store::{CommandSpec, EnvVar, tests::blank};
use rusqlite::OpenFlags;

fn now() -> jiff::Timestamp {
    "2026-12-15T08:00:00Z".parse().unwrap()
}

fn bridge(id: &str) -> Registration {
    Registration {
        id: BridgeId::try_from(id).unwrap(),
        name: id.into(),
        enabled: true,
        removing: false,
        created_at: now().into(),
        mode: Mode::Command(CommandSpec {
            program: "demo".into(),
            path: "/demo".into(),
            args: vec![],
            cwd: None,
            env: vec![EnvVar {
                name: "LOCKED".into(),
                value: EnvValue::Secret,
            }],
        }),
    }
}

fn register(store: &mut Store, r: &Registration) -> KeyringApplied {
    let before = store.keyring_basis(&r.id).unwrap();
    assert_eq!(before.user(), None);
    let stage = store.stage_keyring(&before).unwrap().unwrap();
    let done = store
        .activate_keyring(&before, Some(&stage), KeyringChange::Register(r.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(done.user, stage.user());
    assert_eq!(done.registration, *r);
    assert_ne!(done.revision, *before.revision());
    assert!(!store.abandon_keyring(&stage).unwrap());
    done
}

fn edit(basis: &KeyringBasis) -> KeyringChange {
    KeyringChange::Edit {
        name: "edited".into(),
        mode: basis.registration().unwrap().mode.clone(),
        revision: basis.revision().clone(),
    }
}

#[test]
fn a_guarded_edit_checks_before_access_and_again_at_activation() {
    let mut store = blank();
    let a = bridge("a");
    let applied = register(&mut store, &a);
    let guarded = store
        .guarded_keyring_basis(&a.id, &applied.revision)
        .unwrap()
        .unwrap();
    let stage = store.stage_keyring(&guarded).unwrap().unwrap();
    let b = bridge("b");
    register(&mut store, &b);
    assert!(
        store
            .guarded_keyring_basis(&a.id, &applied.revision)
            .unwrap()
            .is_none()
    );
    assert!(store.stage_keyring(&guarded).unwrap().is_none());
    assert!(
        store
            .activate_keyring(&guarded, Some(&stage), edit(&guarded))
            .unwrap()
            .is_none()
    );
    let active = store.keyring_basis(&a.id).unwrap();
    assert_eq!(active.user(), Some(applied.user));
    assert!(
        store
            .activate_keyring(&active, None, edit(&active))
            .unwrap()
            .is_none()
    );
    assert!(store.abandon_keyring(&stage).unwrap());
    let guard = store
        .guarded_keyring_basis(&a.id, active.revision())
        .unwrap()
        .unwrap();
    let stage = store.stage_keyring(&guard).unwrap().unwrap();
    assert!(
        store
            .activate_keyring(&guard, Some(&stage), edit(&guarded))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .activate_keyring(&guard, Some(&stage), KeyringChange::Rotate)
            .unwrap()
            .is_none()
    );
    let done = store
        .activate_keyring(&guard, Some(&stage), edit(&guard))
        .unwrap()
        .unwrap();
    assert_eq!(done.registration.name, "edited");
    assert_eq!(done.user, stage.user());
    assert_eq!(store.autonomy().unwrap().revision, Some(done.revision));
}

#[test]
fn unrelated_changes_during_each_ordinary_prompt_are_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slots.db");
    let mut left = Store::open(&path).unwrap();
    let mut right = Store::open(&path).unwrap();
    let observer = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let a = bridge("a");
    let b = bridge("b");
    let mut old = None;
    for (i, change) in [
        KeyringChange::Register(a.clone()),
        KeyringChange::Update {
            name: "new name".into(),
            mode: a.mode.clone(),
        },
        KeyringChange::Rotate,
    ]
    .into_iter()
    .enumerate()
    {
        let basis = left.keyring_basis(&a.id).unwrap();
        let stage = left.stage_keyring(&basis).unwrap().unwrap();
        if i == 0 {
            register(&mut right, &b);
        } else {
            right.update_bridge(&b.id, "unrelated", &b.mode).unwrap();
        }
        assert_eq!(keyring_user(&observer, &a.id).unwrap(), old);
        let token = right.autonomy().unwrap().revision.unwrap();
        let applied = left
            .activate_keyring(&basis, Some(&stage), change.clone())
            .unwrap()
            .unwrap();
        assert_ne!(applied.revision, token);
        assert_eq!(applied.user, stage.user());
        assert_eq!(
            keyring_user(&observer, &a.id).unwrap().unwrap(),
            applied.user
        );
        assert_eq!(
            right.keyring_basis(&a.id).unwrap().registration(),
            Some(&applied.registration)
        );
        assert!(
            left.activate_keyring(&basis, Some(&stage), change)
                .unwrap()
                .is_none()
        );
        old = Some(applied.user);
    }
}

#[test]
fn a_late_set_cannot_write_the_replacement_or_cross_an_identical_legacy_readd() {
    let mut store = blank();
    let r = bridge("same");
    let keys = MemorySecrets::new();
    store.insert_bridge(&r).unwrap();
    let basis = store.keyring_basis(&r.id).unwrap();
    assert_eq!(basis.user().as_deref(), Some("bridge/same"));
    let late = store.stage_keyring(&basis).unwrap().unwrap();
    store.mark_bridge_removing(&r.id).unwrap();
    let removing = store.keyring_basis(&r.id).unwrap();
    assert_eq!(removing.user(), basis.user());
    assert!(store.stage_keyring(&removing).unwrap().is_none());
    assert!(
        store
            .guarded_keyring_basis(&r.id, removing.revision())
            .unwrap()
            .is_none()
    );
    store.forget_bridge(&r.id, now()).unwrap();
    store.insert_bridge(&r).unwrap();
    assert!(store.stage_keyring(&basis).unwrap().is_none());
    assert!(
        store
            .activate_keyring(&basis, Some(&late), KeyringChange::Rotate)
            .unwrap()
            .is_none()
    );
    store.forget_bridge(&r.id, now()).unwrap();
    let current = register(&mut store, &r);
    keys.set(&current.user, "current").unwrap();
    keys.set(&late.user(), "late").unwrap();
    assert!(store.abandon_keyring(&late).unwrap());
    let garbage = store.retired_keyring(0).unwrap();
    assert_eq!(garbage.len(), 1);
    assert_eq!(garbage[0].user(), late.user());
    keys.delete(&garbage[0].user()).unwrap();
    assert!(store.finish_keyring_cleanup(&garbage[0]).unwrap());
    assert_eq!(keys.get(&current.user).unwrap().as_deref(), Some("current"));
}

#[test]
fn a_failed_update_rolls_back_the_registration_pointer_and_journal_together() {
    let mut store = blank();
    let keys = MemorySecrets::new();
    let r = bridge("a");
    store.insert_bridge(&r).unwrap();
    let basis = store.keyring_basis(&r.id).unwrap();
    keys.set(&basis.user().unwrap(), "original").unwrap();
    let stage = store.stage_keyring(&basis).unwrap().unwrap();
    keys.set(&stage.user(), "new").unwrap();
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_switch AFTER UPDATE OF keyring_generation ON bridges
         BEGIN SELECT RAISE(ABORT, 'switch'); END;",
        )
        .unwrap();
    let mut changed = r.mode.clone();
    let Mode::Command(c) = &mut changed else {
        panic!()
    };
    c.env[0].name = "REPLACED".into();
    let change = KeyringChange::Update {
        name: "changed".into(),
        mode: changed,
    };
    assert!(
        store
            .activate_keyring(&basis, None, change.clone())
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .activate_keyring(&basis, Some(&stage), change)
            .is_err()
    );
    let active = store.keyring_basis(&r.id).unwrap();
    assert_eq!(active, basis);
    assert_eq!(
        keys.get(&active.user().unwrap()).unwrap().as_deref(),
        Some("original")
    );
    assert!(store.retired_keyring(0).unwrap().is_empty());
    assert!(store.abandon_keyring(&stage).unwrap());
    assert_eq!(store.retired_keyring(0).unwrap()[0].user(), stage.user());
}

#[test]
fn the_registration_race_cannot_be_replayed_even_after_the_winner_is_removed() {
    let mut store = blank();
    let a = bridge("a");
    let b = bridge("b");
    let empty = store.keyring_basis(&a.id).unwrap();
    let first = store.stage_keyring(&empty).unwrap().unwrap();
    let second = store.stage_keyring(&empty).unwrap().unwrap();
    let other = store.keyring_basis(&b.id).unwrap();
    let add = KeyringChange::Register(a.clone());
    assert!(
        store
            .activate_keyring(&empty, None, add.clone())
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .activate_keyring(&empty, Some(&first), KeyringChange::Register(b.clone()))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .activate_keyring(&other, Some(&first), KeyringChange::Register(b))
            .unwrap()
            .is_none()
    );
    let mut removing = a.clone();
    removing.removing = true;
    assert!(
        store
            .activate_keyring(&empty, Some(&first), KeyringChange::Register(removing))
            .unwrap()
            .is_none()
    );
    store
        .activate_keyring(&empty, Some(&first), add.clone())
        .unwrap()
        .unwrap();
    store.forget_bridge(&a.id, now()).unwrap();
    for old in [&first, &second] {
        assert!(
            store
                .activate_keyring(&empty, Some(old), add.clone())
                .unwrap()
                .is_none()
        );
    }
    assert!(!store.abandon_keyring(&first).unwrap());
    assert!(store.retired_keyring(0).unwrap().is_empty());
    assert!(store.abandon_keyring(&second).unwrap());
    assert!(!store.abandon_keyring(&second).unwrap());
    assert_eq!(store.retired_keyring(0).unwrap()[0].user(), second.user());
}

#[test]
fn only_the_current_slot_and_exact_registration_can_switch() {
    let mut store = blank();
    let a = bridge("a");
    let initial = register(&mut store, &a);
    let before = store.keyring_basis(&a.id).unwrap();
    let stage = store.stage_keyring(&before).unwrap().unwrap();
    store.update_bridge(&a.id, "changed", &a.mode).unwrap();
    store.update_bridge(&a.id, &a.name, &a.mode).unwrap();
    let same = store.keyring_basis(&a.id).unwrap();
    assert_eq!(before.registration(), same.registration());
    assert_eq!(before.user(), same.user());
    for review in [&before, &same] {
        assert!(
            store
                .activate_keyring(review, Some(&stage), KeyringChange::Rotate)
                .unwrap()
                .is_none()
        );
    }
    assert!(store.abandon_keyring(&stage).unwrap());
    let active = store
        .activate_keyring(
            &same,
            None,
            KeyringChange::Update {
                name: "label".into(),
                mode: a.mode.clone(),
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(active.user, initial.user);
    let token = store.keyring_basis(&a.id).unwrap();
    assert!(
        store
            .activate_keyring(&token, None, KeyringChange::Rotate)
            .unwrap()
            .is_none()
    );
    let older = store.stage_keyring(&token).unwrap().unwrap();
    let newer = store.stage_keyring(&token).unwrap().unwrap();
    store
        .activate_keyring(&token, Some(&newer), KeyringChange::Rotate)
        .unwrap()
        .unwrap();
    assert!(
        store
            .activate_keyring(&token, Some(&older), KeyringChange::Rotate)
            .unwrap()
            .is_none()
    );
    assert!(store.abandon_keyring(&older).unwrap());
    let garbage = store.retired_keyring(0).unwrap();
    assert_eq!(
        garbage.iter().map(RetiredKeyring::user).collect::<Vec<_>>(),
        [stage.user(), older.user(), initial.user]
    );
    let current = store.keyring_basis(&a.id).unwrap();
    assert_eq!(current.user().unwrap(), newer.user());
    assert_eq!(current.registration().unwrap().name, "label");
}

#[test]
fn recovery_cannot_publish_an_unfinished_write_or_delete_the_active_item() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restart.db");
    let fake = MemorySecrets::new();
    let r = bridge("a");
    let mut store = Store::open(&path).unwrap();
    store.insert_bridge(&r).unwrap();
    let old = store.keyring_basis(&r.id).unwrap();
    let legacy = old.user().unwrap();
    fake.set(&legacy, "old-marker-5892").unwrap();
    let unfinished = store.stage_keyring(&old).unwrap().unwrap();
    fake.set(&unfinished.user(), "failed-marker-9234").unwrap();
    drop(store);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.recover_keyring().unwrap(), 1);
    assert_eq!(store.recover_keyring().unwrap(), 0);
    assert_eq!(old, store.keyring_basis(&r.id).unwrap());
    assert!(
        store
            .activate_keyring(&old, Some(&unfinished), KeyringChange::Rotate)
            .unwrap()
            .is_none()
    );
    let stage = store.stage_keyring(&old).unwrap().unwrap();
    fake.set(&stage.user(), "new-marker-4173").unwrap();
    let applied = store
        .activate_keyring(&old, Some(&stage), KeyringChange::Rotate)
        .unwrap()
        .unwrap();
    drop(store);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.recover_keyring().unwrap(), 0);
    assert!(!store.abandon_keyring(&stage).unwrap());
    let current = store.keyring_basis(&r.id).unwrap();
    assert_eq!(current.user().unwrap(), applied.user);
    assert_eq!(*current.revision(), applied.revision);
    let queue = store.retired_keyring(0).unwrap();
    assert_eq!(
        queue.iter().map(RetiredKeyring::user).collect::<Vec<_>>(),
        [unfinished.user(), legacy]
    );
    fake.delete(&queue[0].user()).unwrap();
    drop(store);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.retired_keyring(0).unwrap(), queue);
    for entry in &queue {
        fake.delete(&entry.user()).unwrap();
        assert!(store.finish_keyring_cleanup(entry).unwrap());
        assert!(!store.finish_keyring_cleanup(entry).unwrap());
    }
    assert!(store.retired_keyring(0).unwrap().is_empty());
    assert_eq!(fake.users(), [stage.user()]);
    assert_eq!(
        fake.get(&stage.user()).unwrap().as_deref(),
        Some("new-marker-4173")
    );
    let next = store.stage_keyring(&current).unwrap().unwrap();
    assert!(next.seq > stage.seq);
    assert_ne!(next.user(), stage.user());
    assert_eq!(
        store
            .connection()
            .query_row("SELECT value FROM bridge_env WHERE secret=1", [], |r| {
                r.get::<_, Option<String>>(0)
            })
            .unwrap(),
        None
    );
    drop(store);
    let bytes = std::fs::read(&path).unwrap();
    for marker in ["old-marker-5892", "failed-marker-9234", "new-marker-4173"] {
        assert!(!bytes.windows(marker.len()).any(|s| s == marker.as_bytes()));
    }
}

#[test]
fn the_journal_pages_past_locked_items_and_reserves_room_for_activation() {
    let mut store = blank();
    let r = bridge("full");
    let initial = register(&mut store, &r);
    let basis = store.keyring_basis(&r.id).unwrap();
    let last = store.stage_keyring(&basis).unwrap().unwrap();
    for _ in 1..1024 {
        let stage = store.stage_keyring(&basis).unwrap().unwrap();
        assert!(store.abandon_keyring(&stage).unwrap());
    }
    assert!(matches!(
        store.stage_keyring(&basis),
        Err(StoreError::KeyringFull)
    ));
    store
        .activate_keyring(&basis, Some(&last), KeyringChange::Rotate)
        .unwrap()
        .unwrap();
    let page = store.retired_keyring(0).unwrap();
    assert_eq!(page.len(), 32);
    assert_eq!(page[0].user(), initial.user);
    let mut cursor = 0;
    for _ in 0..32 {
        let page = store.retired_keyring(cursor).unwrap();
        assert_eq!(page.len(), 32);
        for item in page {
            assert!(item.cursor() > cursor);
            cursor = item.cursor();
        }
    }
    assert!(store.retired_keyring(cursor).unwrap().is_empty());
    assert!(store.finish_keyring_cleanup(&page[1]).unwrap());
    let current = store.keyring_basis(&r.id).unwrap();
    let stage = store.stage_keyring(&current).unwrap().unwrap();
    assert!(stage.seq > cursor);
    assert_eq!(store.retired_keyring(0).unwrap()[0], page[0]);
}

#[test]
fn keyring_lookups_and_cleanup_pages_use_indexes() {
    let store = blank();
    let registration = snapshot_sql();
    for sql in [SLOT, &registration, RETIRED, ALLOCATE] {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let args = vec!["1"; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("SEARCH") && !plan.contains("SCAN") && !plan.contains("TEMP B-TREE"),
            "{sql}: {plan}"
        );
    }
}

#[test]
fn legacy_cleanup_cannot_target_the_next_registration() {
    let mut store = blank();
    let r = bridge("replace");
    store.insert_bridge(&r).unwrap();
    let legacy = store.keyring_basis(&r.id).unwrap();
    let stage = store.stage_keyring(&legacy).unwrap().unwrap();
    store
        .activate_keyring(&legacy, Some(&stage), KeyringChange::Rotate)
        .unwrap()
        .unwrap();
    store.mark_bridge_removing(&r.id).unwrap();
    assert_eq!(
        store.keyring_basis(&r.id).unwrap().user().unwrap(),
        stage.user()
    );
    store.forget_bridge(&r.id, now()).unwrap();
    let retiring = store.retired_keyring(0).unwrap().pop().unwrap();
    assert_eq!(retiring.user(), legacy.user().unwrap());
    assert!(store.insert_bridge(&r).is_err());
    let fresh = register(&mut store, &r);
    assert_ne!(retiring.user(), fresh.user);
    assert!(store.finish_keyring_cleanup(&retiring).unwrap());
    assert_eq!(
        store.keyring_basis(&r.id).unwrap().user().unwrap(),
        fresh.user
    );
}
