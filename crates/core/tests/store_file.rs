//! The store on disk: reopening keeps everything, and a new file gets the schema.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_core::store::{SearchQuery, Store};
use armageddon_proto::{EventId, ScopeId};
use common::*;

#[test]
fn a_reopened_store_has_lost_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    let b = bridge("slack");
    let a = ScopeId::try_from("a").unwrap();
    let before = {
        let mut store = Store::open(&path).unwrap();
        store
            .set_hello(&b, &hello(&[("a", Some(300))]), now("09:00"))
            .unwrap();
        store
            .ingest_events(
                &b,
                &events([message(1, "a", "10:00", "first words")]),
                now("10:01"),
            )
            .unwrap();
        store
            .ingest_events(
                &b,
                &events([message(1, "a", "10:00", "second words")]),
                now("10:02"),
            )
            .unwrap();
        store
            .ingest_scans(
                &b,
                &reports([report("s1", "a", "09:55", "10:05", "complete")]),
                now("10:05"),
            )
            .unwrap();
        store.coverage(&b, &a, None, now("10:06")).unwrap()
    };

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    let id = EventId::try_from("slack:msg:C0123:1").unwrap();
    let event = store.event(&b, &id).unwrap().unwrap();
    assert_eq!(event.event.text.unwrap().as_str(), "second words");
    assert_eq!(event.revision, 2);
    assert_eq!(store.revisions(&b, &id).unwrap().len(), 1);
    assert_eq!(store.coverage(&b, &a, None, now("10:06")).unwrap(), before);
    assert_eq!(store.search(&SearchQuery::new("second")).unwrap().len(), 1);
    assert_eq!(store.search(&SearchQuery::new("first")).unwrap().len(), 0);
    // The hello, which the daemon calls the bridge by until it says hello again.
    let hellos = store.hellos().unwrap();
    assert_eq!(hellos.len(), 1);
    assert_eq!(hellos[0].bridge, b);
    assert_eq!(hellos[0].hello, hello(&[("a", Some(300))]));
    assert_eq!(hellos[0].received_at, now("09:00"));
}

#[test]
fn an_empty_file_is_given_the_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    std::fs::write(&path, b"").unwrap();
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    let got = store
        .ingest_events(
            &bridge("slack"),
            &events([message(1, "a", "10:00", "hi")]),
            now("10:01"),
        )
        .unwrap()
        .0;
    assert_eq!(got.accepted, 1);
}

#[test]
fn a_file_that_is_not_a_database_is_an_error_not_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    std::fs::write(
        &path,
        b"this is not SQLite, and it is long enough to have a header",
    )
    .unwrap();
    assert!(Store::open(&path).is_err());
}

#[cfg(unix)]
#[test]
fn store_open_enforces_0600_on_database_and_sidecars() {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");

    // Newly created database and its WAL/SHM sidecars are restricted to 0600.
    let store = Store::open(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    for suffix in ["-wal", "-shm"] {
        let mut side = OsString::from(path.as_os_str());
        side.push(suffix);
        let side = std::path::Path::new(&side);
        if side.exists() {
            assert_eq!(
                std::fs::metadata(side).unwrap().permissions().mode() & 0o777,
                0o600,
                "{side:?}"
            );
        }
    }
    drop(store);

    // Pre-existing world-readable DB and sidecars are tightened back to 0600 on open.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut wal = OsString::from(path.as_os_str());
    wal.push("-wal");
    let wal = std::path::PathBuf::from(wal);
    if !wal.exists() {
        std::fs::write(&wal, b"").unwrap();
    }
    std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o644)).unwrap();

    let _reopened = Store::open(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&wal).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
