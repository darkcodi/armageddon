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
