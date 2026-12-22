//! The old workspace comes over once, but only if it really did.
use super::*;
use crate::backend::store::ARM3;

/// What a build from before the import makes of a workspace that it changes. It drops the fields
/// that it doesn't know, and leaves rows of other kinds alone.
pub(crate) fn save_with_an_earlier_build(dir: &Path) {
    let db = rusqlite::Connection::open(dir.join("armageddon.db")).unwrap();
    let saved = db.execute(
        "UPDATE records SET data=CAST(json_remove(CAST(data AS TEXT), '$.imported', '$.moved',
             '$.wire.edited', '$.wire.v03', '$.wire.replaced') AS BLOB)
         WHERE kind IN ('metadata','connections')",
        [],
    );
    assert!(saved.unwrap() > 1);
}

#[test]
fn an_earlier_build_in_between_doesnt_bring_the_import_back() {
    // Where v0.3.0 kept the state of each bridge, and of those that were connected already.
    let folders = |s: &State| -> Vec<_> {
        let wires = s.connections.iter().map(|c| c.wire.clone().unwrap());
        wires.map(|w| (w.v03, w.replaced)).collect()
    };
    for late in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        if late {
            used(dir.path());
        }
        let old = if late { BACKUP } else { "armageddon.db" };
        v03(&dir.path().join(old), "");
        let (backend, mut s) = open(dir.path());
        if late {
            assert!(s.old == Old::Found && !s.imported);
            send(&backend, Command::Import);
            s = wait(&backend, |s| s.imported);
        }
        // Whatever is saved later keeps the mark.
        send(&backend, Command::ClearNotice);
        wait(&backend, |s| s.notice.is_empty());
        drop(backend);
        let known = folders(&s);
        let old = known.iter().filter(|(v03, _)| v03.is_some()).count();
        let replaced = known.iter().filter(|(_, r)| r.is_some()).count();
        assert_eq!((old, replaced), if late { (5, 2) } else { (7, 0) });
        for _ in 0..2 {
            save_with_an_earlier_build(dir.path());
            let (backend, again) = open(dir.path());
            assert!(again.imported && again.old == Old::None, "late {late}");
            assert_eq!(again.events, s.events);
            assert_eq!(again.proposals, s.proposals);
            assert_eq!(again.streams, s.streams);
            assert_eq!(folders(&again), known);
            drop(backend);
        }
    }
}

/// Nothing in it can be read. Then it isn't done, and stays offered.
#[test]
fn an_import_that_read_nothing_is_not_done() {
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("armageddon.db")).unwrap();
    db.pragma_update(None, "application_id", ARM3).unwrap();
    db.execute_batch("CREATE TABLE odd(id INTEGER);").unwrap();
    drop(db);
    for _ in 0..2 {
        let (backend, s) = open(dir.path());
        assert!(s.notice.contains("could not be read"), "{}", s.notice);
        assert!(!s.imported && s.old == Old::Found && s.next == 0);
        drop(backend);
    }
}

/// A copy from while v0.3.0 ran has its last changes only there.
#[test]
fn a_backup_is_read_with_its_journal() {
    let (from, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = from.path().join(BACKUP);
    v03(&path, "");
    let db = rusqlite::Connection::open(&path).unwrap();
    let change = "PRAGMA wal_autocheckpoint=0; UPDATE workstreams SET title='Only in the journal';";
    db.execute_batch(change).unwrap();
    for name in [BACKUP.into(), format!("{BACKUP}-wal")] {
        fs::copy(from.path().join(&name), dir.path().join(&name)).unwrap();
    }
    let (backend, s) = open(dir.path());
    let names: Vec<_> = s.streams.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["Only in the journal"; 5], "{}", s.notice);
    drop(backend);
}
