//! A start that fails after the daemon's locks: it fails at once, and leaves no socket file and
//! no store waiting on a part that still holds it.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use armageddond::daemon::{Config, Daemon, StartError};
use common::api::{Harness, Options, log, url};

/// The whole test's bound.
const WITHIN: Duration = Duration::from_secs(30);

/// Starts `config`, which must fail: the error, and what the daemon logged meanwhile.
async fn refused(config: Config) -> (StartError, Duration, String) {
    let before = log().len();
    let started = Instant::now();
    let got = tokio::time::timeout(WITHIN, Daemon::start(config))
        .await
        .expect("the start didn't end");
    let took = started.elapsed();
    let logged = log().get(before..).unwrap_or_default().to_owned();
    match got {
        Ok(running) => {
            running.stop().await;
            panic!("the daemon started");
        }
        Err(e) => (e, took, logged),
    }
}

/// Nothing is left behind, and the locks are free: a start with the harness's own config
/// runs.
async fn nothing_left(h: &Harness, took: Duration, logged: &str) {
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert!(!logged.contains("didn't close in time"), "{logged}");
    assert!(
        std::fs::symlink_metadata(&h.socket).is_err(),
        "a socket file is left at {}",
        h.socket.display()
    );
    let running = tokio::time::timeout(WITHIN, Daemon::start(h.config()))
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("{e:?}"));
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_taken_fails_at_once_and_leaves_nothing() {
    let h = Harness::prepare(Options::default());
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut config = h.config();
    config.listen = taken.local_addr().unwrap();
    let (e, took, logged) = refused(config).await;
    assert!(matches!(e, StartError::PortTaken(_)), "{e:?}");
    nothing_left(&h, took, &logged).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_can_t_be_opened_fails_at_once_and_leaves_nothing() {
    let h = Harness::prepare(Options::default());
    std::fs::create_dir_all(h.data.join("armageddon.db")).unwrap();
    std::fs::set_permissions(&h.data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (e, took, logged) = refused(h.config()).await;
    assert!(
        matches!(&e, StartError::Other(m) if m.contains("the database")),
        "{e:?}"
    );
    std::fs::remove_dir(h.data.join("armageddon.db")).unwrap();
    nothing_left(&h, took, &logged).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bridges_that_can_t_be_read_fail_at_once_and_leave_nothing() {
    let mut h = Harness::start(Options::default()).await;
    h.app()
        .await
        .ok(
            "bridges.register",
            url("wiki", "Wiki", "http://127.0.0.1:9"),
        )
        .await;
    h.stop().await;
    // A row the store can't read back: an id that isn't one.
    let db = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    db.execute("UPDATE bridges SET bridge_id = 'Not An Id!'", [])
        .unwrap();
    drop(db);
    let (e, took, logged) = refused(h.config()).await;
    assert!(
        matches!(&e, StartError::Other(m) if m.contains("the bridges")),
        "{e:?}"
    );
    let db = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    db.execute("DELETE FROM bridges", []).unwrap();
    drop(db);
    nothing_left(&h, took, &logged).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_database_and_its_wal_and_shm_are_the_person_s_alone() {
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let files = |h: &Harness| {
        ["armageddon.db", "armageddon.db-wal", "armageddon.db-shm"].map(|f| h.data.join(f))
    };
    // A new one.
    let mut h = Harness::start(Options::default()).await;
    for file in files(&h) {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
    // One an earlier build left open to others is narrowed at start.
    h.stop().await;
    for file in files(&h) {
        if file.exists() {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    h.restart().await;
    for file in files(&h) {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
    h.stop_now().await;
}
