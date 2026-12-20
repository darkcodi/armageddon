use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::NewRequest;
use crate::store::schema::MIGRATIONS;
use rusqlite::Connection;

/// Check historical migration invariants at the V24 boundary before
/// opening with V25. Direct upgrades are covered separately in upgrade.rs.
pub(super) fn through_v24(path: &std::path::Path) {
    let mut conn = Connection::open(path).unwrap();
    crate::store::migrate(&mut conn, 24).unwrap();
}

/// Rolls a V60 schema straight back to V30 by undoing only the staying changes from V31..V60
/// (all legacy fixed-playbook tables, triggers, views, and indexes from V31..V50 were already
/// dropped in V57). This keeps `UNDO_V30`..`UNDO_V16` exact against V29..V15.
macro_rules! undo_v31 {
    () => {
        "DROP TABLE autonomy_request_levels;
DROP TABLE proposal_preconditions;
DROP TABLE proposal_dependent_refs;
ALTER TABLE proposals DROP COLUMN recheck_requires_ask;
ALTER TABLE proposals DROP COLUMN recheck_count;
DROP TABLE playbook_runs;
DROP TABLE playbooks;
DROP TABLE event_triage_runs;
DROP TABLE event_triage_decisions;
PRAGMA foreign_keys = OFF;
CREATE TEMP TABLE bridges_v54_tmp AS
  SELECT bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd, url,
         last_heard_at, watched_since, keyring_generation, keyring_epoch, link_source
  FROM bridges WHERE mode <> 'builtin';
DROP TRIGGER attention_duplicate;
DROP TABLE bridges;
CREATE TABLE bridges (
  bridge_id  TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  enabled    INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  removing   INTEGER NOT NULL DEFAULT 0 CHECK (removing IN (0, 1)),
  mode       TEXT NOT NULL CHECK (mode IN ('command', 'url')),
  program    TEXT,
  path       TEXT,
  args       TEXT,
  cwd        TEXT,
  url        TEXT,
  CHECK (mode = 'command' AND program IS NOT NULL AND path IS NOT NULL AND args IS NOT NULL
         AND url IS NULL
      OR mode = 'url' AND url IS NOT NULL AND program IS NULL AND path IS NULL AND args IS NULL
         AND cwd IS NULL)
) STRICT;
ALTER TABLE bridges ADD COLUMN last_heard_at INTEGER;
ALTER TABLE bridges ADD COLUMN watched_since INTEGER NOT NULL DEFAULT 0;
ALTER TABLE bridges ADD COLUMN keyring_generation TEXT;
ALTER TABLE bridges ADD COLUMN keyring_epoch BLOB;
ALTER TABLE bridges ADD COLUMN link_source BLOB NOT NULL DEFAULT X'';
INSERT INTO bridges (
  bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd, url,
  last_heard_at, watched_since, keyring_generation, keyring_epoch, link_source
)
SELECT
  bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd, url,
  last_heard_at, watched_since, keyring_generation, keyring_epoch, link_source
FROM bridges_v54_tmp;
DROP TABLE bridges_v54_tmp;
CREATE TRIGGER attention_duplicate AFTER UPDATE OF event ON events
WHEN NEW.change_seq = OLD.change_seq AND NEW.change_seq <=
  (SELECT last_change FROM attention_detached WHERE bridge_id = NEW.bridge_id)
BEGIN
  INSERT OR IGNORE INTO attention_refreshed (bridge_id, event_id)
    SELECT bridge_id, NEW.id FROM bridges WHERE bridge_id = NEW.bridge_id AND removing = 0;
END;
CREATE TRIGGER agent_settings_on_removal AFTER DELETE ON bridges
BEGIN
  -- At the maximum revision all puts already conflict. Removal must still work.
  UPDATE agent_settings SET revision = revision + 1 WHERE singleton = 1 AND revision < 4294967295;
END;
CREATE TRIGGER attention_on_removal AFTER DELETE ON bridges
BEGIN
  UPDATE attention SET revision = revision + 1 WHERE singleton = 1 AND revision < 4294967295;
  INSERT INTO attention_detached (bridge_id, last_change)
    VALUES (OLD.bridge_id, (SELECT last FROM event_changes WHERE only = 1))
    ON CONFLICT (bridge_id) DO UPDATE SET last_change = excluded.last_change;
END;
CREATE TRIGGER clear_scopes_on_registration AFTER INSERT ON bridges
BEGIN
  DELETE FROM target_scopes WHERE bridge_id=NEW.bridge_id;
END;
CREATE TRIGGER autonomy_registration_added AFTER INSERT ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_removed AFTER DELETE ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_edited
AFTER UPDATE OF name, mode, program, path, args, cwd, url ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_state AFTER UPDATE OF enabled, removing ON bridges
WHEN OLD.enabled <> NEW.enabled OR OLD.removing <> NEW.removing
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER keyring_registered AFTER INSERT ON bridges
BEGIN
  -- A legacy writer must never republish the destination of an outstanding delete.
  SELECT RAISE(ABORT, 'legacy keyring item awaiting deletion')
    WHERE NEW.keyring_generation IS NULL AND EXISTS (
      SELECT 1 FROM keyring_journal
      WHERE bridge_id = NEW.bridge_id AND state = 'retired' AND generation IS NULL);
  UPDATE bridges SET keyring_epoch = randomblob(16) WHERE bridge_id = NEW.bridge_id;
  UPDATE keyring_journal SET state = 'lost' WHERE bridge_id = NEW.bridge_id AND state = 'staged';
END;
CREATE TRIGGER keyring_edited
AFTER UPDATE OF name, mode, program, path, args, cwd, url ON bridges
BEGIN UPDATE bridges SET keyring_epoch = randomblob(16) WHERE bridge_id = NEW.bridge_id; END;
CREATE TRIGGER keyring_state AFTER UPDATE OF enabled, removing ON bridges
WHEN OLD.enabled <> NEW.enabled OR OLD.removing <> NEW.removing
BEGIN UPDATE bridges SET keyring_epoch = randomblob(16) WHERE bridge_id = NEW.bridge_id; END;
CREATE TRIGGER keyring_switched AFTER UPDATE OF keyring_generation ON bridges
WHEN OLD.keyring_generation IS NOT NEW.keyring_generation
BEGIN
  UPDATE bridges SET keyring_epoch = randomblob(16) WHERE bridge_id = NEW.bridge_id;
  UPDATE autonomy_revision SET counter = counter + 1;
END;
CREATE TRIGGER retire_autonomy_review AFTER DELETE ON bridges
BEGIN
  UPDATE autonomy_review SET pending = 0 WHERE bridge_id = OLD.bridge_id AND pending = 1;
END;
CREATE TRIGGER workstream_registration AFTER INSERT ON bridges
BEGIN
  UPDATE bridges SET link_source=randomblob(16) WHERE bridge_id=NEW.bridge_id;
END;
DROP TABLE finding_dismissals;
DROP TABLE agent_rule_hides;
CREATE TEMP TABLE activity_v4_tmp AS
  SELECT seq, id, at, type, proposal_id, workstream_id, idempotency_key FROM activity
  WHERE type <> 'rule';
DROP TABLE activity;
CREATE TABLE activity (
  seq             INTEGER PRIMARY KEY,
  id              TEXT NOT NULL UNIQUE,
  at              INTEGER NOT NULL,
  type            TEXT NOT NULL CHECK (type IN ('action', 'disposition', 'event', 'source')),
  proposal_id     TEXT REFERENCES proposals (id),
  workstream_id   TEXT REFERENCES workstreams (id),
  idempotency_key TEXT REFERENCES approvals (idempotency_key),
  CHECK (type NOT IN ('action', 'disposition') OR proposal_id IS NOT NULL),
  CHECK ((type = 'action') = (idempotency_key IS NOT NULL))
) STRICT;
INSERT INTO activity (seq, id, at, type, proposal_id, workstream_id, idempotency_key)
  SELECT seq, id, at, type, proposal_id, workstream_id, idempotency_key FROM activity_v4_tmp;
DROP TABLE activity_v4_tmp;
CREATE INDEX activity_by_proposal ON activity (proposal_id) WHERE proposal_id IS NOT NULL;
CREATE TRIGGER activity_never_changes
BEFORE UPDATE OF seq, id, at, type, proposal_id, workstream_id, idempotency_key ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;
CREATE TRIGGER activity_stays BEFORE DELETE ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;
PRAGMA foreign_keys = ON;
DROP INDEX briefing_promises;
CREATE INDEX briefing_promises ON commitments (due, created_at, id) WHERE due IS NOT NULL;
ALTER TABLE commitments DROP COLUMN done_at;
DROP TABLE pin_presses;
DROP TABLE pins;
DROP TABLE memory_versions;
DROP TABLE memories;
DROP TABLE rule_versions;
DROP TABLE rules;
DROP TABLE done_week;
DROP TRIGGER workstream_done;
DROP TRIGGER workstream_reopened;
DROP TRIGGER workstream_made_done;
DROP INDEX workstreams_done;
ALTER TABLE workstreams DROP COLUMN done_at;
DROP INDEX proposals_started;
DROP TABLE local_calls;
DROP TABLE pushes;
DROP TRIGGER actions_local;
DROP TRIGGER actions_local_fixed;
ALTER TABLE actions DROP COLUMN local;
ALTER TABLE watches DROP COLUMN review_bridge;
ALTER TABLE watches DROP COLUMN review_key;
ALTER TABLE watches DROP COLUMN review_source;
ALTER TABLE watches DROP COLUMN review_posted;
DROP INDEX agent_native;
DROP TRIGGER autonomy_requests_changed;
PRAGMA user_version = 30;"
    };
}

macro_rules! undo_v30 {
    () => {
        concat!(
            undo_v31!(),
            "DROP INDEX proposals_on_change;
         DROP TABLE proposal_heads;
         DROP TABLE change_heads;
         PRAGMA user_version = 29;"
        )
    };
}
pub(super) const UNDO_V30: &str = undo_v30!();

macro_rules! undo_v29 {
    () => {
        concat!(
            undo_v30!(),
            "DROP TABLE suggestion_members;
         DROP TABLE suggestion_deferrals;
         DROP INDEX pending_suggestions;
         DROP TRIGGER suggestion_decision;
         ALTER TABLE proposals DROP COLUMN suggestion_generation;
         PRAGMA user_version = 28;"
        )
    };
}
pub(in crate::store) const UNDO_V29: &str = undo_v29!();

macro_rules! undo_v28 {
    () => {
        concat!(
            undo_v29!(),
            "DROP TABLE assistant_pending;
         DROP TABLE assistant_details;
         DROP TABLE assistant_receipts;
         DROP TABLE assistant_panel;
         PRAGMA user_version = 27;"
        )
    };
}
pub(in crate::store) const UNDO_V28: &str = undo_v28!();

macro_rules! undo_v27 {
    () => {
        concat!(
            undo_v28!(),
            "
    ALTER TABLE workstream_links DROP COLUMN source_label;
    ALTER TABLE workstream_links DROP COLUMN source_identity;
    ALTER TABLE workstream_links DROP COLUMN source_bridge;
    ALTER TABLE events DROP COLUMN link_source;
    DROP TRIGGER workstream_registration;
    ALTER TABLE bridges DROP COLUMN link_source;
    DROP INDEX workstreams_by_create_key;
    ALTER TABLE workstreams DROP COLUMN create_digest;
    ALTER TABLE workstreams DROP COLUMN create_key;
    ALTER TABLE workstreams DROP COLUMN priority;
    ALTER TABLE workstreams DROP COLUMN goal;
    PRAGMA user_version = 26;"
        )
    };
}
pub(super) const UNDO_V27: &str = undo_v27!();

macro_rules! undo_v26 {
    () => {
        concat!(
            undo_v27!(),
            "
    DROP INDEX workstream_events_unread;
    ALTER TABLE workstream_events DROP COLUMN looked_revision;
    CREATE INDEX workstream_events_by_arrival
      ON workstream_events (workstream_id, arrived_at, occurred_at, event);
    PRAGMA user_version = 25;"
        )
    };
}
pub(super) const UNDO_V26: &str = undo_v26!();

macro_rules! undo_v25 {
    () => {
        concat!(
            undo_v26!(),
            "
    DROP TRIGGER retire_autonomy_review;
    DROP TABLE autonomy_review;
    DROP TRIGGER proposals_review_once;
    ALTER TABLE proposals DROP COLUMN upgrade_review;
    PRAGMA user_version = 24;"
        )
    };
}
pub(super) const UNDO_V25: &str = undo_v25!();

macro_rules! undo_v24 {
    () => {
        concat!(
            undo_v25!(),
            "
    DROP TABLE awaiting_hello;
    DROP TRIGGER proposals_sender_once;
    ALTER TABLE proposals DROP COLUMN sender_changed;
    PRAGMA user_version = 23;"
        )
    };
}

pub(super) const UNDO_V24: &str = undo_v24!();

macro_rules! undo_v23 {
    () => {
        concat!(
            undo_v24!(),
            "
    DROP TRIGGER keyring_registered;
    DROP TRIGGER keyring_edited;
    DROP TRIGGER keyring_state;
    DROP TRIGGER keyring_switched;
    DROP TRIGGER keyring_drained;
    DROP TABLE keyring_journal;
    DROP TABLE keyring_sequence;
    ALTER TABLE bridges DROP COLUMN keyring_epoch;
    ALTER TABLE bridges DROP COLUMN keyring_generation;
    PRAGMA user_version = 22;"
        )
    };
}

pub(super) const UNDO_V23: &str = undo_v23!();

macro_rules! undo_v22 {
    () => {
        concat!(
            undo_v23!(),
            "
    DROP TRIGGER rotate_autonomy;
    DROP TRIGGER autonomy_registration_added;
    DROP TRIGGER autonomy_registration_removed;
    DROP TRIGGER autonomy_registration_edited;
    DROP TRIGGER autonomy_registration_state;
    DROP TRIGGER autonomy_hello_added;
    DROP TRIGGER autonomy_hello_removed;
    DROP TRIGGER autonomy_hello_changed;
    DROP TRIGGER autonomy_level_added;
    DROP TRIGGER autonomy_level_changed;
    DROP TRIGGER autonomy_level_removed;
    DROP TRIGGER autonomy_override_added;
    DROP TRIGGER autonomy_override_changed;
    DROP TRIGGER autonomy_override_removed;
    DROP TABLE autonomy_revision;
    PRAGMA user_version = 21;"
        )
    };
}
pub(super) const UNDO_V22: &str = undo_v22!();

macro_rules! undo_v21 {
    () => {
        concat!(
            undo_v22!(),
            "
    DROP TRIGGER clear_scopes_on_registration;
    DROP INDEX proven_targets;
    ALTER TABLE target_scopes DROP COLUMN proven;
    PRAGMA user_version = 20;"
        )
    };
}
pub(super) const UNDO_V21: &str = undo_v21!();

macro_rules! undo_v20 {
    () => {
        concat!(
            undo_v21!(),
            "
    DROP TRIGGER target_on_creation;
    DROP TRIGGER target_on_revision;
    DROP TABLE proposal_targets;
    PRAGMA user_version = 19;"
        )
    };
}
pub(super) const UNDO_V20: &str = undo_v20!();

macro_rules! undo_v19 {
    () => {
        concat!(
            undo_v20!(),
            "
    DROP INDEX briefing_lapses;
    DROP INDEX briefing_coverage;
    DROP INDEX briefing_waits;
    DROP INDEX briefing_promises;
    DROP INDEX briefing_changes;
    DROP INDEX briefing_arrivals;
    DROP INDEX briefing_sent;
    DROP INDEX briefing_needs;
    DROP TABLE scope_watches;
    DROP TABLE briefing_slots;
    DROP TABLE app_actions;
    PRAGMA user_version = 18;"
        )
    };
}
pub(super) const UNDO_V19: &str = undo_v19!();

macro_rules! undo_v18 {
    () => {
        concat!(
            undo_v19!(),
            "
    DROP TRIGGER attention_on_removal;
    DROP TRIGGER attention_duplicate;
    DROP TABLE attention_refreshed;
    DROP TABLE attention_detached;
    DROP INDEX commitments_by_due;
    DROP TABLE attention_sources;
    DROP TABLE attention_people;
    DROP TABLE attention;
    PRAGMA user_version = 17;"
        )
    };
}
pub(in crate::store) const UNDO_V18: &str = undo_v18!();

macro_rules! undo_v17 {
    () => {
        concat!(
            undo_v18!(),
            "
    DROP TRIGGER actions_require_registration;
    DROP TRIGGER approvals_require_registration;
    DROP TRIGGER proposals_orphaned_once;
    DROP INDEX proposals_orphaned_waiting;
    DROP INDEX proposals_by_registration;
    ALTER TABLE proposals DROP COLUMN orphaned;
    PRAGMA user_version = 16;"
        )
    };
}
pub(super) const UNDO_V17: &str = undo_v17!();
pub(super) const UNDO_V16: &str = concat!(
    undo_v17!(),
    "
    DROP TRIGGER requests_agent_end;
    DROP TRIGGER requests_agent_binding;
    DROP INDEX requests_agent_calls;
    DROP INDEX requests_agent_pending;
    ALTER TABLE requests DROP COLUMN agent_error;
    ALTER TABLE requests DROP COLUMN agent_ended_at;
    ALTER TABLE requests DROP COLUMN agent_key;
    ALTER TABLE requests DROP COLUMN agent_session;
    DROP INDEX events_by_thread;
    DROP TRIGGER agent_settings_on_removal;
    DROP TABLE agent_investigator_ask;
    DROP TABLE agent_settings;
    PRAGMA user_version = 15;"
);

#[test]
fn a_v15_database_keeps_every_row_and_gives_no_request_an_agent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v15.db");
    let request = NewRequest {
        id: "req_01JFAX7Z9Y8X7W6V5U4T3S2R01".parse().unwrap(),
        bridge: bridge("slack"),
        kind: "search".parse().unwrap(),
        params: json!({"query":"ping"}).as_object().unwrap().clone(),
        deadline: t("12:00").into(),
    };
    let before = {
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        let session = super::agent::drafter(&mut store, "11:11", None);
        store
            .start_run(&session.id, "run", t("11:11").into())
            .unwrap();
        store.new_request(&request, t("11:12")).unwrap();
        store.request_sent(&request.id, t("11:13")).unwrap();
        store.request(&request.id).unwrap().unwrap()
    };
    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(UNDO_V16).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..15] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            kept.push((table.clone(), cols.clone(), rows(&conn, &table, &cols)));
        }
    }
    let mut store = Store::open(&path).unwrap();
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(schema(store.connection()), schema(fresh.connection()));
    assert_eq!(
        store.agent_settings().unwrap(),
        fresh.agent_settings().unwrap()
    );
    for (table, cols, data) in kept {
        assert_eq!(rows(store.connection(), &table, &cols), data, "{table}");
    }
    assert!(
        !store
            .connection()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert_eq!(store.request(&request.id).unwrap().unwrap(), before);
    let changes = store.expire_requests_with_changes(t("12:00")).unwrap();
    assert_eq!(changes.ids, [request.id]);
    assert!(changes.answers.is_empty());
}

#[test]
fn v22_keyring_upgrade_preserves_every_row_including_a_removal_in_progress() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v22.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    store.mark_bridge_removing(&bridge("jira")).unwrap();
    let bridges = store.bridges().unwrap();
    let revision = store.autonomy().unwrap().revision.unwrap();
    store.connection().execute_batch(undo_v23!()).unwrap();
    let old = Connection::open_in_memory().unwrap();
    for step in &MIGRATIONS[..22] {
        old.execute_batch(step).unwrap();
    }
    assert_eq!(schema(store.connection()), schema(&old));
    let history = |s: &Store| {
        tables(&old)
            .iter()
            .map(|name| rows(s.connection(), name, &columns(&old, name, "main")))
            .collect::<Vec<_>>()
    };
    let before = history(&store);
    drop(store);

    through_v24(&path);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(history(&store), before);
    assert_eq!(store.recover_keyring().unwrap(), 0);
    assert_eq!(store.bridges().unwrap(), bridges);
    for r in bridges {
        let snapshot = store.keyring_basis(&r.id).unwrap();
        assert_eq!(snapshot.registration(), Some(&r));
        assert_eq!(snapshot.user(), Some(format!("bridge/{}", r.id)));
        assert_eq!(snapshot.revision(), &revision);
        if r.removing {
            assert!(store.stage_keyring(&snapshot).unwrap().is_none());
        }
    }
}

#[test]
fn v23_last_sender_is_the_baseline_but_first_ever_hello_is_not_a_change() {
    use super::autonomy::set;
    use armageddon_proto::local_api::autonomy::Level;
    for prior in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v23.db");
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        let id = bridge("slack");
        let mut h = hello("slack", world_kinds("slack"));
        h.account = Some(serde_json::from_value(json!({"id":"A"})).unwrap());
        store.set_hello(&id, &h, t("11:00")).unwrap();
        set(
            &mut store,
            "slack",
            "message.reply",
            None,
            Level::Countdown { seconds: 60 },
        )
        .unwrap();
        let card = reply(&mut store, "legacy");
        let armed = get(&store, &card);
        assert!(matches!(
            armed.brief.state,
            ProposalState::CountingDown { .. }
        ));
        if !prior {
            store
                .connection()
                .execute("DELETE FROM hellos WHERE bridge_id='slack'", [])
                .unwrap();
        }
        store.connection().execute_batch(undo_v24!()).unwrap();
        let old = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..23] {
            old.execute_batch(step).unwrap();
        }
        assert_eq!(schema(store.connection()), schema(&old));
        let history = |s: &Store| {
            tables(&old)
                .iter()
                .map(|name| rows(s.connection(), name, &columns(&old, name, "main")))
                .collect::<Vec<_>>()
        };
        let before = history(&store);
        drop(store);
        through_v24(&path);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(history(&store), before);
        assert_eq!(get(&store, &card), armed);
        h.account = Some(serde_json::from_value(json!({"id":"B"})).unwrap());
        let out = store.set_hello(&id, &h, t("11:18")).unwrap();
        assert!(out.effects.is_empty());
        assert_eq!(out.changed.len(), usize::from(prior));
        if prior {
            assert!(matches!(
                get(&store, &card).brief.state,
                ProposalState::Withdrawn { .. }
            ));
        } else {
            assert_eq!(get(&store, &card), armed);
        }
    }
}

#[test]
fn v56_to_v57_drops_legacy_playbook_tables_and_matches_fresh_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v56.db");
    let staying_before: Vec<(String, Vec<String>, Vec<String>)>;
    {
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        crate::store::migrate(&mut conn, 56).unwrap();
        // Seed staying rows and legacy playbook rows across V56 tables.
        conn.execute_batch(
            "INSERT INTO bridges (bridge_id, name, created_at, enabled, removing, mode, url, watched_since)
             VALUES ('b1', 'Bridge 1', 100, 1, 0, 'url', 'http://127.0.0.1:47900', 100);
             INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES ('ws_01JFW00000000000000000001', 'Stay', 'doing', 100, 100);
             INSERT INTO commitments (id, workstream_id, text, created_at)
             VALUES ('cmt_01JFC0000000000000000001', 'ws_01JFW00000000000000000001', 'Keep promise', 100);
             INSERT INTO event_triage_decisions (at, bridge_id, event_id, event_revision, outcome_kind, needs_you, reason)
             VALUES (200, 'b1', 'b1:msg:1', 1, 'decided', 1, 'kept');
             INSERT INTO review_projects (bridge_id, project, link_source, id, directory, repository)
             VALUES ('b1', 'sys:project:p', X'', 'repo_01JFR0000000000000000001', '/tmp/p', randomblob(32));
             INSERT INTO coder_projects (bridge_id, project, scope, id, selection, registration, account, directory, repository, enabled_at)
             VALUES ('b1', 'sys:project:p', 's', 'fix_01JFC0000000000000000001', randomblob(16), randomblob(16), 'acc', '/tmp/p', randomblob(32), 100);
             INSERT INTO incident_searches (bridge_id, id, generation, saved_at, registration, config)
             VALUES ('b1', 'inc_01JFI0000000000000000001', 1, 100, randomblob(16), '{}');
             INSERT INTO commitment_alias (bridge_id, registration)
             VALUES ('b1', randomblob(16));
             INSERT INTO fix_pipelines (gitlab, change_ref, source, at, winner)
             VALUES ('b1', 'sys:mr:1', X'', 100, 1);",
        )
        .unwrap();
        let fresh = Store::open_in_memory().unwrap();
        staying_before = tables(fresh.connection())
            .into_iter()
            .filter_map(|name| {
                let cols = columns(&conn, &name, "main");
                if cols.is_empty() {
                    return None;
                }
                let data = rows(&conn, &name, &cols);
                Some((name, cols, data))
            })
            .collect();
    }

    let upgraded = Store::open(&path).unwrap();
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(upgraded.schema_version().unwrap(), Store::known_version());
    assert_eq!(schema(upgraded.connection()), schema(fresh.connection()));
    for (name, cols, data) in staying_before {
        assert_eq!(rows(upgraded.connection(), &name, &cols), data, "{name}");
    }
    assert!(
        !upgraded
            .connection()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[test]
fn v57_to_v58_adds_playbooks_tables_and_matches_fresh_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v57.db");
    let staying_before: Vec<(String, Vec<String>, Vec<String>)>;
    {
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        crate::store::migrate(&mut conn, 57).unwrap();
        conn.execute_batch(
            "INSERT INTO bridges (bridge_id, name, created_at, enabled, removing, mode, url, watched_since)
             VALUES ('b1', 'Bridge 1', 100, 1, 0, 'url', 'http://127.0.0.1:47900', 100);
             INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES ('ws_01JFW00000000000000000001', 'Stay', 'doing', 100, 100);",
        )
        .unwrap();
        staying_before = tables(&conn)
            .into_iter()
            .map(|name| {
                let cols = columns(&conn, &name, "main");
                let data = rows(&conn, &name, &cols);
                (name, cols, data)
            })
            .collect();
    }

    let upgraded = Store::open(&path).unwrap();
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(upgraded.schema_version().unwrap(), Store::known_version());
    assert_eq!(schema(upgraded.connection()), schema(fresh.connection()));
    for (name, cols, data) in staying_before {
        assert_eq!(rows(upgraded.connection(), &name, &cols), data, "{name}");
    }
    assert!(
        !upgraded
            .connection()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[test]
fn v58_to_v59_adds_preconditions_and_recheck_columns_and_matches_fresh_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v58.db");
    let staying_before: Vec<(String, Vec<String>, Vec<String>)>;
    {
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        crate::store::migrate(&mut conn, 58).unwrap();
        conn.execute_batch(
            "INSERT INTO bridges (bridge_id, name, created_at, enabled, removing, mode, url, watched_since)
             VALUES ('b1', 'Bridge 1', 100, 1, 0, 'url', 'http://127.0.0.1:47900', 100);
             INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES ('ws_01JFW00000000000000000001', 'Stay', 'doing', 100, 100);",
        )
        .unwrap();
        staying_before = tables(&conn)
            .into_iter()
            .map(|name| {
                let cols = columns(&conn, &name, "main");
                let data = rows(&conn, &name, &cols);
                (name, cols, data)
            })
            .collect();
    }

    let upgraded = Store::open(&path).unwrap();
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(upgraded.schema_version().unwrap(), Store::known_version());
    assert_eq!(schema(upgraded.connection()), schema(fresh.connection()));
    for (name, cols, data) in staying_before {
        assert_eq!(rows(upgraded.connection(), &name, &cols), data, "{name}");
    }
    assert!(
        !upgraded
            .connection()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
}
