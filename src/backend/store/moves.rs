//! Databases of earlier versions that can't be moved now. They stay where they are, and the
//! message names them.
use super::*;

/// What the app does with its default folder at every start.
fn start(root: &Path) -> Result<PathBuf, String> {
    let dir = default_profile(root)?;
    Store::open(&dir).map(|_| dir)
}

#[test]
fn a_database_that_another_program_has_open_moves_once_it_is_closed() {
    let dir = Path::new(PROFILE);
    for (old, new, id) in [
        (dir.join(DATABASE), V03_BACKUP, ARM3),
        (dir.join(PREVIOUS), DATABASE, 0),
        (Path::new("armageddon-new").join(PREVIOUS), DATABASE, 0),
    ] {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(old);
        for dir in [&root.path().join(PROFILE), old.parent().unwrap()] {
            fs::create_dir_all(dir).unwrap();
        }
        let other = Database::open(&old).unwrap();
        other
            .execute_batch(&format!(
                "PRAGMA journal_mode=WAL; PRAGMA application_id={id};
                 CREATE TABLE records(kind TEXT, id INTEGER, data BLOB, PRIMARY KEY(kind,id));
                 INSERT INTO records VALUES('drafts',1,'kept');"
            ))
            .unwrap();
        let path = import::shown(&old);
        let busy = format!("Another program has {path} open. Close it, then try again.");
        for _ in 0..2 {
            assert_eq!(start(root.path()), Err(busy.clone()));
            assert!(old.exists() && !root.path().join(PROFILE).join(V03_BACKUP).exists());
        }
        drop(other);
        for _ in 0..2 {
            let dir = start(root.path()).unwrap();
            let moved = Database::open(dir.join(new)).unwrap();
            let kept = moved.query_row("SELECT data FROM records WHERE kind='drafts'", [], |r| {
                r.get::<_, String>(0)
            });
            assert_eq!(kept.unwrap(), "kept", "{}", old.display());
        }
    }
}

#[test]
fn a_damaged_database_is_named_and_left_alone() {
    let schema = "PRAGMA application_id=0x41524D33; CREATE TABLE events(id INTEGER);
        PRAGMA writable_schema=ON; UPDATE sqlite_schema SET sql='CREATE TABLE events(';";
    for damaged in [None, Some(schema)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE);
        if let Some(schema) = damaged {
            Database::open(&path)
                .unwrap()
                .execute_batch(schema)
                .unwrap();
        } else {
            fs::write(&path, "Something else. ".repeat(100)).unwrap();
        }
        let before = fs::read(&path).unwrap();
        let e = Store::open(dir.path()).err().expect("it opened");
        assert!(
            e.starts_with(&format!("Cannot open {}: ", path.display())),
            "{e}"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!dir.path().join(V03_BACKUP).exists());
    }
}
