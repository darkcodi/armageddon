//! Links on the way to the data folder, as for a home folder on another disk.
use super::*;
use std::os::unix::fs::symlink;

// `home` leads to `disk`. Both the data folder and the older ones are below it.
fn linked_home() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("disk/me/.local/share");
    fs::create_dir_all(&root).unwrap();
    symlink(dir.path().join("disk"), dir.path().join("home")).unwrap();
    let root = dir.path().join("home/me/.local/share");
    (dir, root)
}

fn save(dir: &Path, draft: &str) {
    let (mut store, state) = Store::open(dir).unwrap();
    let mut next = state.clone();
    next.drafts.insert(0, draft.into());
    store.commit(&state, &next).unwrap();
}

#[test]
fn a_link_in_the_path_works_at_the_first_and_every_later_start() {
    let (_tmp, root) = linked_home();
    let dir = default_profile(&root).unwrap();
    for start in 0..3 {
        let (backend, state) = Backend::open(Context::default(), &dir)
            .unwrap_or_else(|e| panic!("start {}: {e}", start + 1));
        assert_eq!(state.drafts.contains_key(&0), start != 0);
        drop(backend);
        save(&dir, "Unsent");
        assert_eq!(default_profile(&root).unwrap(), dir);
    }
}

#[test]
fn older_workspaces_move_through_a_link_in_the_path() {
    let (_tmp, root) = linked_home();
    // The first v0.4 builds kept a folder of their own beside v0.3.0's.
    let old = root.join("armageddon-new");
    save(&old, "Before the move");
    fs::rename(old.join(DATABASE), old.join(PREVIOUS)).unwrap();
    let dir = root.join(PROFILE);
    fs::create_dir(&dir).unwrap();
    Database::open(dir.join(DATABASE))
        .unwrap()
        .execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA application_id=0x41524D33; PRAGMA user_version=1;
             CREATE TABLE workstreams(id TEXT);",
        )
        .unwrap();
    assert_eq!(default_profile(&root).unwrap(), dir);
    assert_eq!(Store::open(&dir).unwrap().1.drafts[&0], "Before the move");
    assert!(is_v03(&dir.join(V03_BACKUP)).unwrap());
    assert_eq!(Store::open(&dir).unwrap().1.drafts[&0], "Before the move");
}

#[test]
fn a_linked_data_folder_or_database_is_refused_and_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("private-place");
    save(&real, "Elsewhere");
    let before = fs::read(real.join(DATABASE)).unwrap();
    let refused = |dir: &Path| {
        let e = Store::open(dir).err().expect("a link opened");
        assert!(e.contains("is a link"), "{e}");
        assert!(!e.contains("private-place"), "{e}");
    };

    let folder = tmp.path().join("linked");
    symlink(&real, &folder).unwrap();
    refused(&folder);
    refused(&folder.join(""));
    let missing = tmp.path().join("dangling");
    symlink(tmp.path().join("private-place-2"), &missing).unwrap();
    refused(&missing);
    assert!(!tmp.path().join("private-place-2").exists());

    let dir = tmp.path().join("profile");
    fs::create_dir(&dir).unwrap();
    symlink(real.join(DATABASE), dir.join(DATABASE)).unwrap();
    refused(&dir);
    fs::remove_file(dir.join(DATABASE)).unwrap();
    symlink(real.join("missing"), dir.join(DATABASE)).unwrap();
    refused(&dir);
    assert!(!real.join("missing").exists());
    fs::remove_file(dir.join(DATABASE)).unwrap();
    symlink(real.join(DATABASE), dir.join(PREVIOUS)).unwrap();
    refused(&dir);
    assert!(dir.join(PREVIOUS).is_symlink());
    assert_eq!(fs::read(real.join(DATABASE)).unwrap(), before);
}
