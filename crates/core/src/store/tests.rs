//! Store tests and in-memory database fixtures shared by the domain tests.

use armageddon_proto::{BridgeId, Event, PerItem};
use serde_json::json;

use super::*;

mod arrivals;

/// Copy all pages onto a new connection. The caller still runs the store's
/// normal connection setup, including the current schema version check.
pub(super) fn copy_database(source: &Store) -> rusqlite::Connection {
    use rusqlite::backup::{Backup, StepResult};

    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    {
        let backup = Backup::new(source.connection(), &mut conn).unwrap();
        assert!(matches!(backup.step(-1).unwrap(), StepResult::Done));
    }
    conn
}

/// Migrate the empty database once. Only the backup reads it under the lock.
/// Every test writes and populates its own database, including fresh keys.
pub(super) fn blank() -> Store {
    use std::sync::{LazyLock, Mutex};

    static EMPTY: LazyLock<Mutex<Store>> =
        LazyLock::new(|| Mutex::new(Store::open_in_memory().unwrap()));
    let conn = copy_database(&EMPTY.lock().unwrap());
    // A new test store has its own revision namespace, just like an independent migration.
    conn.execute_batch("UPDATE autonomy_revision SET prefix=randomblob(16);")
        .unwrap();
    Store::init(conn).unwrap()
}

fn t(time: &str) -> jiff::Timestamp {
    format!("2026-12-15T{time}:00Z").parse().unwrap()
}

fn message(n: u32, text: &str) -> PerItem<Event> {
    serde_json::from_value(json!({
        "id": format!("slack:msg:C1:{n}"),
        "kind": "message.channel",
        "occurred_at": "2026-12-15T10:00:00Z",
        "scope": "c",
        "subject": format!("slack:msg:C1:{n}"),
        "text": text
    }))
    .unwrap()
}

fn count(store: &Store, table: &str) -> i64 {
    store
        .connection()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// What a failed batch must leave exactly as it was: every table, by content.
fn snapshot(store: &Store) -> Vec<String> {
    let mut out = Vec::new();
    for query in [
        "SELECT id || '|' || revision || '|' || seen_at || '|' || event FROM events ORDER BY rowid",
        "SELECT event || '|' || revision || '|' || coalesce(text, '') FROM event_revisions",
        "SELECT rowid FROM events_fts WHERE events_fts MATCH 'old' ORDER BY rowid",
        "SELECT rowid FROM events_fts WHERE events_fts MATCH 'new' ORDER BY rowid",
    ] {
        let conn = store.connection();
        let mut stmt = conn.prepare(query).unwrap();
        let rows = stmt
            .query_map([], |row| row.get::<_, rusqlite::types::Value>(0))
            .unwrap();
        out.extend(rows.map(|r| format!("{:?}", r.unwrap())));
        out.push("--".into());
    }
    out
}

#[test]
fn a_failed_statement_leaves_nothing_of_its_batch() {
    let bridge = BridgeId::try_from("slack").unwrap();
    let mut store = Store::open_in_memory().unwrap();
    let first: Vec<_> = (0..100).map(|n| message(n, "old")).collect();
    store.ingest_events(&bridge, &first, t("10:01")).unwrap();
    let before = snapshot(&store);
    assert_eq!(count(&store, "events"), 100);

    // Edits of the 100 stored events, then 400 new ones; the 250th item's insert fails.
    let batch: Vec<_> = (0..500).map(|n| message(n, "new")).collect();
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE INSERT ON main.events
             WHEN NEW.id = 'slack:msg:C1:250'
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let failed = store.ingest_events(&bridge, &batch, t("10:02"));
    assert!(
        matches!(&failed, Err(StoreError::Sqlite(e)) if e.to_string().contains("injected")),
        "{failed:?}"
    );
    assert_eq!(snapshot(&store), before);
    assert_eq!(count(&store, "event_revisions"), 0);

    // Without the fault, the same batch goes in whole.
    store
        .connection()
        .execute_batch("DROP TRIGGER fail")
        .unwrap();
    let got = store.ingest_events(&bridge, &batch, t("10:03")).unwrap().0;
    assert_eq!((got.accepted, got.updated, got.duplicates), (400, 100, 0));
}

#[test]
fn the_bundled_sqlite_has_fts5_and_contentless_delete() {
    let store = Store::open_in_memory().unwrap();
    let fts5: bool = store
        .connection()
        .query_row(
            "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let version = rusqlite::version_number();
    assert!(fts5);
    // contentless_delete arrived in 3.43.0.
    assert!(version >= 3_043_000, "{version}");
}

#[test]
fn a_database_from_a_newer_build_refuses_to_open_and_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    drop(Store::open(&path).unwrap());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    match Store::open(&path) {
        Err(StoreError::TooNew { found, known }) => {
            assert_eq!((found, known), (99, Store::known_version()));
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
    let conn = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 99);
}

#[test]
fn migrations_run_once_and_in_order() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    let tables: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'
             AND name IN ('hellos', 'scopes', 'events', 'event_revisions', 'scan_reports',
                          'events_fts')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 6);
}

#[test]
fn the_store_can_move_to_another_thread() {
    fn send<T: Send>() {}
    send::<Store>();
}

#[test]
fn fts_queries_are_quoted_words() {
    use super::search::fts_query;
    assert_eq!(
        fts_query("checkout latency").as_deref(),
        Some("\"checkout\" \"latency\"")
    );
    assert_eq!(fts_query("a\"b").as_deref(), Some("\"a\"\"b\""));
    assert_eq!(
        fts_query("NEAR( * \" OR").as_deref(),
        Some("\"NEAR(\" \"OR\"")
    );
    assert_eq!(fts_query("  * \" "), None);
    assert_eq!(fts_query(""), None);
}

mod bridges {
    use armageddon_proto::{BridgeId, LoopbackUrl, ScanReport};

    use super::super::bridges::{CommandSpec, EnvValue, EnvVar, Mode, Registration};
    use super::*;

    fn command(id: &str) -> Registration {
        Registration {
            id: BridgeId::try_from(id).unwrap(),
            name: "Confluence".into(),
            created_at: t("09:00").into(),
            enabled: true,
            removing: false,
            mode: Mode::Command(CommandSpec {
                program: "~/bin/confluence-bridge".into(),
                path: "/home/zed/bin/confluence-bridge".into(),
                args: vec!["--site".into(), "acme.atlassian.net".into()],
                cwd: None,
                env: vec![
                    EnvVar {
                        name: "CONFLUENCE_USER".into(),
                        value: EnvValue::Plain("zed@acme.dev".into()),
                    },
                    EnvVar {
                        name: "CONFLUENCE_TOKEN".into(),
                        value: EnvValue::Secret,
                    },
                ],
            }),
        }
    }

    #[test]
    fn registrations_round_trip_in_both_modes() {
        let mut store = Store::open_in_memory().unwrap();
        let url = Registration {
            id: BridgeId::try_from("gitlab").unwrap(),
            name: "GitLab".into(),
            created_at: t("09:01").into(),
            enabled: false,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
        };
        store.insert_bridge(&command("confluence")).unwrap();
        store.insert_bridge(&url).unwrap();
        assert_eq!(
            store.bridges().unwrap(),
            [command("confluence"), url.clone()]
        );
        assert!(
            store.insert_bridge(&url).is_err(),
            "an id is registered once"
        );

        let gitlab = BridgeId::try_from("gitlab").unwrap();
        assert!(
            store
                .set_bridge_enabled(&gitlab, true, jiff::Timestamp::UNIX_EPOCH)
                .unwrap()
                .is_some()
        );
        assert!(store.mark_bridge_removing(&gitlab).unwrap());
        let got = store.bridges().unwrap();
        assert!(got[1].enabled && got[1].removing);
        let nobody = BridgeId::try_from("nobody").unwrap();
        assert!(
            store
                .set_bridge_enabled(&nobody, true, jiff::Timestamp::UNIX_EPOCH)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn the_schema_refuses_a_mixed_mode_and_a_secret_with_a_value() {
        let store = Store::open_in_memory().unwrap();
        let conn = store.connection();
        let refused = [
            // A URL on a command bridge.
            "'command', 'x', '/bin/x', '[]', 'http://127.0.0.1:1'",
            // A command bridge with no resolved path.
            "'command', 'x', NULL, '[]', NULL",
            // A resolved path on a URL bridge.
            "'url', NULL, '/bin/x', NULL, 'http://127.0.0.1:1'",
        ];
        for values in refused {
            let sql = format!(
                "INSERT INTO bridges (bridge_id, name, created_at, enabled, mode, program, path,
                                      args, url)
                 VALUES ('x', 'X', 0, 1, {values})"
            );
            assert!(conn.execute(&sql, []).is_err(), "{values}");
        }
        conn.execute(
            "INSERT INTO bridges (bridge_id, name, created_at, enabled, mode, program, path, args)
             VALUES ('x', 'X', 0, 1, 'command', 'x', '/bin/x', '[]')",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO bridge_env (bridge_id, position, name, secret, value)
                 VALUES ('x', 0, 'TOKEN', 1, 'hunter2')",
                [],
            )
            .is_err()
        );
    }

    #[test]
    fn forgetting_a_bridge_keeps_its_events_and_reports() {
        let id = BridgeId::try_from("confluence").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.insert_bridge(&command("confluence")).unwrap();
        let hello: armageddon_proto::Hello = serde_json::from_value(json!({
            "protocol": "1.0", "bridge": {"name": "C", "version": "1"},
            "base_url": "http://127.0.0.1:47900", "system": "confluence", "state": "ok",
            "scopes": [{"id": "c", "label": "c", "kind": "space", "interval_seconds": 300}],
            "event_kinds": [], "action_kinds": [{"kind": "test.echo", "label": "T", "preconditions": []}],
            "request_kinds": [{"kind": "test.ping"}]
        }))
        .unwrap();
        assert!(!store.has_hello(&id).unwrap());
        store.set_hello(&id, &hello, t("09:00")).unwrap();
        assert!(store.has_hello(&id).unwrap());
        assert!(
            !store
                .has_hello(&BridgeId::try_from("other").unwrap())
                .unwrap()
        );
        store
            .ingest_events(&id, &[message(1, "hello")], t("10:01"))
            .unwrap();
        let report: PerItem<ScanReport> = serde_json::from_value(json!({
            "scan_id": "s1", "scope": "c",
            "window": {"from": "2026-12-15T09:00:00Z", "to": "2026-12-15T10:00:00Z"},
            "status": "complete", "events": 1,
            "started_at": "2026-12-15T10:00:00Z", "finished_at": "2026-12-15T10:00:00Z"
        }))
        .unwrap();
        store.ingest_scans(&id, &[report], t("10:02")).unwrap();

        store.forget_bridge(&id, t("10:03")).unwrap();
        assert!(store.bridges().unwrap().is_empty());
        assert_eq!(count(&store, "bridge_env"), 0);
        assert_eq!(count(&store, "hellos"), 0);
        assert!(!store.has_hello(&id).unwrap());
        assert_eq!(count(&store, "scopes"), 0);
        assert_eq!(count(&store, "events"), 1);
        assert_eq!(count(&store, "scan_reports"), 1);
        assert!(store.coverage_all(&id, t("12:00")).unwrap().is_empty());
    }

    #[test]
    fn a_version_1_database_migrates_and_keeps_its_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("armageddon.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(super::super::schema::MIGRATIONS[0])
                .unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
        }
        {
            let mut store = Store::open(&path).unwrap();
            let id = BridgeId::try_from("slack").unwrap();
            store
                .ingest_events(&id, &[message(1, "hi")], t("10:00"))
                .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Store::known_version());
        assert_eq!(count(&store, "events"), 1);
        store.insert_bridge(&command("confluence")).unwrap();
    }

    #[test]
    fn v54_to_v55_preserves_bridges_triggers_and_supports_builtin_mode() {
        use armageddon_proto::local_api::BuiltinBridge;
        use std::collections::BTreeSet;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("armageddon.db");
        let objects_before: BTreeSet<(String, String)>;
        {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            conn.pragma_update(None, "synchronous", "OFF").unwrap();
            conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
            let tx = conn.transaction().unwrap();
            for sql in &super::super::schema::MIGRATIONS[..54] {
                tx.execute_batch(sql).unwrap();
            }
            tx.pragma_update(None, "user_version", 54).unwrap();
            tx.execute(
                "INSERT INTO bridges
                   (bridge_id, name, created_at, enabled, removing, mode, program, path, args,
                    watched_since)
                 VALUES ('cmd', 'Cmd', 100, 1, 0, 'command', 'c', '/bin/c', '[]', 100)",
                [],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO bridges
                   (bridge_id, name, created_at, enabled, removing, mode, url, watched_since)
                 VALUES ('url', 'Url', 200, 0, 0, 'url', 'http://127.0.0.1:47900', 200)",
                [],
            )
            .unwrap();
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT type, name FROM sqlite_master WHERE type IN ('trigger', 'view')",
                    )
                    .unwrap();
                objects_before = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .unwrap()
                    .map(|r| r.unwrap())
                    .collect();
            }
            tx.commit().unwrap();
        }

        let objects_after_v55: BTreeSet<(String, String)> = {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            crate::store::migrate(&mut conn, 55).unwrap();
            let mut stmt = conn
                .prepare("SELECT type, name FROM sqlite_master WHERE type IN ('trigger', 'view')")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(objects_before, objects_after_v55);

        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Store::known_version());

        // Existing rows survive; new builtin rows round-trip and update cleanly.
        let builtin = Registration {
            id: BridgeId::try_from("gitlab").unwrap(),
            name: "GitLab".into(),
            created_at: t("09:02").into(),
            enabled: true,
            removing: false,
            mode: Mode::Builtin(BuiltinBridge::Gitlab),
        };
        store.insert_bridge(&builtin).unwrap();
        let all = store.bridges().unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.contains(&builtin));

        let rev_before: i64 = store
            .connection()
            .query_row("SELECT counter FROM autonomy_revision", [], |r| r.get(0))
            .unwrap();
        assert!(
            store
                .update_bridge(
                    &builtin.id,
                    "Work GitLab",
                    &Mode::Builtin(BuiltinBridge::Jira)
                )
                .unwrap()
        );
        let rev_after: i64 = store
            .connection()
            .query_row("SELECT counter FROM autonomy_revision", [], |r| r.get(0))
            .unwrap();
        assert!(rev_after > rev_before);

        // Mixed builtin columns or unknown builtin kinds are refused by CHECK.
        assert!(
            store
                .connection()
                .execute(
                    "INSERT INTO bridges (bridge_id, name, created_at, enabled, mode, builtin)
                     VALUES ('bad', 'Bad', 0, 1, 'builtin', 'unknown')",
                    [],
                )
                .is_err()
        );
        assert!(
            store
                .connection()
                .execute(
                    "INSERT INTO bridges (bridge_id, name, created_at, enabled, mode, program, path, args, builtin)
                     VALUES ('bad2', 'Bad2', 0, 1, 'builtin', 'x', '/bin/x', '[]', 'gitlab')",
                    [],
                )
                .is_err()
        );
    }

    fn heard_at(hm: &str, s: i64) -> armageddon_proto::Timestamp {
        t(hm)
            .checked_add(jiff::SignedDuration::from_secs(s))
            .unwrap()
            .into()
    }

    #[test]
    fn last_heard_only_moves_forward() {
        let mut store = Store::open_in_memory().unwrap();
        let id = BridgeId::try_from("confluence").unwrap();
        store.insert_bridge(&command("confluence")).unwrap();
        assert!(store.heard().unwrap().is_empty(), "never heard from");
        store.set_heard(&id, heard_at("12:40", 37)).unwrap();
        // QA's case: a time a minute earlier, after a restart.
        store.set_heard(&id, heard_at("12:39", 37)).unwrap();
        assert_eq!(
            store.heard().unwrap(),
            [(id.clone(), heard_at("12:40", 37))]
        );
        store.set_heard(&id, heard_at("12:41", 0)).unwrap();
        assert_eq!(store.heard().unwrap(), [(id, heard_at("12:41", 0))]);
    }

    #[test]
    fn last_heard_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("armageddon.db");
        let id = BridgeId::try_from("confluence").unwrap();
        {
            let mut store = Store::open(&path).unwrap();
            store.insert_bridge(&command("confluence")).unwrap();
            store.set_heard(&id, heard_at("12:40", 37)).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.heard().unwrap(), [(id, heard_at("12:40", 37))]);
    }

    #[test]
    fn hearing_from_an_unknown_bridge_changes_nothing() {
        let mut store = Store::open_in_memory().unwrap();
        store.insert_bridge(&command("confluence")).unwrap();
        let before = snapshot(&store);
        let ghost = BridgeId::try_from("ghost").unwrap();
        store.set_heard(&ghost, heard_at("12:40", 37)).unwrap();
        assert_eq!(snapshot(&store), before);
        assert!(store.heard().unwrap().is_empty());
        assert_eq!(count(&store, "bridges"), 1);
    }

    /// Every column of each bridge, quoted: byte for byte.
    const BRIDGE_ROWS: &str = "SELECT quote(bridge_id) || quote(name) || quote(created_at) ||
        quote(enabled) || quote(removing) || quote(mode) || quote(program) || quote(path) ||
        quote(args) || quote(cwd) || quote(url) FROM bridges ORDER BY bridge_id";

    fn rows(conn: &rusqlite::Connection) -> Vec<String> {
        let mut stmt = conn.prepare(BRIDGE_ROWS).unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn a_version_5_database_gains_last_heard_and_keeps_its_bridges() {
        for with_bridges in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("armageddon.db");
            let before = {
                let conn = rusqlite::Connection::open(&path).unwrap();
                for step in &super::super::schema::MIGRATIONS[..5] {
                    conn.execute_batch(step).unwrap();
                }
                conn.pragma_update(None, "user_version", 5).unwrap();
                if with_bridges {
                    // A command bridge with every column its mode allows set, and a URL one.
                    conn.execute_batch(
                        "INSERT INTO bridges (bridge_id, name, created_at, enabled, removing, mode,
                           program, path, args, cwd, url)
                         VALUES ('confluence', 'Confluence ✓', 1734254400123456789, 1, 1,
                           'command', '~/bin/confluence-bridge',
                           '/home/zed/bin/confluence-bridge', '[\"--site\",\"acme\"]',
                           '/home/zed/work', NULL);
                         INSERT INTO bridges (bridge_id, name, created_at, enabled, removing, mode,
                           program, path, args, cwd, url)
                         VALUES ('gitlab', 'GitLab', 1734254460000000000, 0, 0, 'url', NULL, NULL,
                           NULL, NULL, 'http://127.0.0.1:47900');",
                    )
                    .unwrap();
                }
                rows(&conn)
            };
            let store = Store::open(&path).unwrap();
            assert_eq!(store.schema_version().unwrap(), Store::known_version());
            assert!(Store::known_version() >= 6);
            assert_eq!(rows(store.connection()), before, "every column kept");
            assert_eq!(before.len(), if with_bridges { 2 } else { 0 });
            let nulls: i64 = store
                .connection()
                .query_row(
                    "SELECT count(*) FROM bridges WHERE last_heard_at IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(nulls as usize, before.len(), "NULL for each");
            assert!(store.heard().unwrap().is_empty());
            assert_eq!(store.bridges().unwrap().len(), before.len());
        }
    }

    #[test]
    fn a_version_2_database_gains_the_requests_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("armageddon.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            for step in &super::super::schema::MIGRATIONS[..2] {
                conn.execute_batch(step).unwrap();
            }
            conn.pragma_update(None, "user_version", 2).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Store::known_version());
        assert_eq!(count(&store, "requests"), 0);
        assert_eq!(store.next_deadline().unwrap(), None);
    }
}

#[test]
fn an_invalid_result_is_kept_raw_and_marked() {
    use armageddon_proto::RequestId;
    let mut store = Store::open_in_memory().unwrap();
    let id = RequestId::try_from("req_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    let bridge = BridgeId::try_from("jira").unwrap();
    store
        .new_request(
            &NewRequest {
                id: id.clone(),
                bridge: bridge.clone(),
                kind: armageddon_proto::vocab::RequestKind::try_from("object").unwrap(),
                params: serde_json::Map::new(),
                deadline: t("10:15").into(),
            },
            t("10:00"),
        )
        .unwrap();
    let outcome = serde_json::from_value(json!({"request_id": id, "status": "completed",
        "at": "2026-12-15T10:05:00Z", "result": {"title": 3}}))
    .unwrap();
    let check = ResultCheck::Invalid("result.ref: missing".into());
    store
        .record_outcome(&bridge, &outcome, &check, t("10:06"))
        .unwrap();
    let raw: (String, i64, String) = store
        .connection()
        .query_row(
            "SELECT result, result_valid, result_problem FROM requests",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        raw,
        (
            r#"{"title":3}"#.to_owned(),
            0,
            "result.ref: missing".to_owned()
        )
    );
}
