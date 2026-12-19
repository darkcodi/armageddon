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

macro_rules! undo_v56 {
    () => {
        "DROP TABLE event_triage_runs;
DROP TABLE event_triage_decisions;
PRAGMA user_version = 55;
"
    };
}

macro_rules! undo_v55 {
    () => {
        concat!(
            undo_v56!(),
            "PRAGMA foreign_keys = OFF;
CREATE TEMP TABLE bridges_v54_tmp AS
  SELECT bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd, url,
         last_heard_at, watched_since, keyring_generation, keyring_epoch, link_source
  FROM bridges WHERE mode <> 'builtin';
DROP TRIGGER commitment_link;
DROP VIEW commitment_owners;
DROP TRIGGER attention_duplicate;
DROP TRIGGER coder_declared;
DROP TRIGGER coder_redeclared;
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
CREATE VIEW commitment_owners AS
 SELECT l.ref,l.workstream_id,b.bridge_id,
  CASE WHEN length(b.link_source)=0 THEN a.registration ELSE b.link_source END AS registration,
  json_extract(h.hello,'$.system') AS system
 FROM workstream_links l JOIN hellos h ON json_extract(h.hello,'$.system')=substr(l.ref,1,instr(l.ref,':')-1)
 JOIN bridges b ON b.bridge_id=h.bridge_id LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 WHERE l.source_bridge IS NULL AND b.removing=0 AND json_extract(h.hello,'$.account.id') IS NOT NULL
  AND json_extract(h.hello,'$.system') IN ('slack','jira')
  AND NOT EXISTS(SELECT 1 FROM hellos x WHERE json_extract(x.hello,'$.system')=json_extract(h.hello,'$.system')
   AND x.bridge_id<>b.bridge_id)
  AND NOT EXISTS(SELECT 1 FROM awaiting_hello x WHERE x.system=json_extract(h.hello,'$.system'));
CREATE TRIGGER commitment_link AFTER INSERT ON workstream_links WHEN NEW.source_bridge IS NULL
BEGIN
 INSERT INTO commitment_legacy SELECT * FROM commitment_owners WHERE ref=NEW.ref AND workstream_id=NEW.workstream_id;
END;
CREATE TRIGGER attention_duplicate AFTER UPDATE OF event ON events
WHEN NEW.change_seq = OLD.change_seq AND NEW.change_seq <=
  (SELECT last_change FROM attention_detached WHERE bridge_id = NEW.bridge_id)
BEGIN
  INSERT OR IGNORE INTO attention_refreshed (bridge_id, event_id)
    SELECT bridge_id, NEW.id FROM bridges WHERE bridge_id = NEW.bridge_id AND removing = 0;
END;
CREATE TRIGGER coder_declared AFTER INSERT ON hellos
BEGIN
 UPDATE coder_projects SET problem=CASE
   WHEN json_extract(NEW.hello,'$.account.id') IS NOT account THEN 'account_changed'
   WHEN json_extract(NEW.hello,'$.system') IS NOT substr(project,1,instr(project,':')-1)
    OR registration IS NOT (SELECT coalesce(nullif(b.link_source,x''),a.registration) FROM bridges b
     LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id WHERE b.bridge_id=NEW.bridge_id)
    THEN 'registration_changed'
   ELSE 'missing_declaration' END
 WHERE bridge_id=NEW.bridge_id AND problem IS NULL AND (
   json_extract(NEW.hello,'$.account.id') IS NOT account
   OR json_extract(NEW.hello,'$.system') IS NOT substr(project,1,instr(project,':')-1)
   OR registration IS NOT (SELECT coalesce(nullif(b.link_source,x''),a.registration) FROM bridges b
     LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id WHERE b.bridge_id=NEW.bridge_id)
   OR NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.event_kinds') WHERE value='pipeline.failed')
   OR NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.request_kinds')
     WHERE json_extract(value,'$.kind')='object'));
END;
CREATE TRIGGER coder_redeclared AFTER UPDATE OF hello ON hellos
BEGIN
 UPDATE coder_projects SET problem=CASE
   WHEN json_extract(NEW.hello,'$.account.id') IS NOT account THEN 'account_changed'
   WHEN json_extract(NEW.hello,'$.system') IS NOT substr(project,1,instr(project,':')-1)
    OR registration IS NOT (SELECT coalesce(nullif(b.link_source,x''),a.registration) FROM bridges b
     LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id WHERE b.bridge_id=NEW.bridge_id)
    THEN 'registration_changed'
   ELSE 'missing_declaration' END
 WHERE bridge_id=NEW.bridge_id AND problem IS NULL AND (
   json_extract(NEW.hello,'$.account.id') IS NOT account
   OR json_extract(NEW.hello,'$.system') IS NOT substr(project,1,instr(project,':')-1)
   OR registration IS NOT (SELECT coalesce(nullif(b.link_source,x''),a.registration) FROM bridges b
     LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id WHERE b.bridge_id=NEW.bridge_id)
   OR NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.event_kinds') WHERE value='pipeline.failed')
   OR NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.request_kinds')
     WHERE json_extract(value,'$.kind')='object'));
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
CREATE TRIGGER review_sender_changed AFTER UPDATE OF link_source ON bridges
WHEN NEW.link_source IS NOT OLD.link_source
BEGIN DELETE FROM review_projects WHERE bridge_id=OLD.bridge_id; END;
CREATE TRIGGER review_off AFTER UPDATE OF enabled,removing ON bridges
WHEN NEW.enabled=0 OR NEW.removing=1
BEGIN DELETE FROM review_intake WHERE bridge_id=OLD.bridge_id; END;
CREATE TRIGGER commitment_off AFTER UPDATE OF enabled,removing,link_source ON bridges
WHEN NEW.enabled=0 OR NEW.removing=1 OR NEW.link_source IS NOT OLD.link_source
BEGIN
 DELETE FROM commitment_intake WHERE bridge_id=NEW.bridge_id;
 DELETE FROM commitment_legacy WHERE bridge_id=NEW.bridge_id AND NEW.link_source IS NOT OLD.link_source;
END;
CREATE TRIGGER fix_off AFTER UPDATE OF enabled,removing,link_source ON bridges
WHEN NEW.enabled=0 OR NEW.removing=1 OR NEW.link_source IS NOT OLD.link_source
BEGIN UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE (gitlab=NEW.bridge_id OR jira=NEW.bridge_id) AND stage NOT IN ('stale','failed','expired'); END;
CREATE TRIGGER incident_registration AFTER UPDATE OF enabled,removing,link_source ON bridges
WHEN NEW.enabled=0 OR NEW.removing=1 OR OLD.link_source IS NOT NEW.link_source
BEGIN
 UPDATE incident_searches SET retired='source' WHERE bridge_id=NEW.bridge_id AND retired IS NULL;
 UPDATE incident_searches SET retired='channel'
  WHERE json_extract(config,'$.channel.bridge')=NEW.bridge_id AND retired IS NULL;
END;
CREATE TRIGGER incident_removed AFTER DELETE ON bridges
BEGIN
 UPDATE incident_searches SET retired='channel'
  WHERE json_extract(config,'$.channel.bridge')=OLD.bridge_id AND retired IS NULL;
END;
CREATE TRIGGER incident_reset AFTER UPDATE OF enabled,removing,link_source ON bridges
WHEN NEW.enabled<>OLD.enabled OR NEW.removing<>OLD.removing OR NEW.link_source IS NOT OLD.link_source
BEGIN
 UPDATE incident_watches SET complete_until=NULL,after_scan=(SELECT coalesce(max(seq),0) FROM scan_reports),
   since=CASE WHEN NEW.link_source IS NOT OLD.link_source THEN NULL ELSE since END
 WHERE bridge_id=NEW.bridge_id;
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=NEW.bridge_id AND stage IN ('intake','waiting','ready');
END;
PRAGMA foreign_keys = ON;
PRAGMA user_version = 54;"
        )
    };
}

macro_rules! undo_v54 {
    () => {
        concat!(
            undo_v55!(),
            "DROP INDEX finding_dismissals_by_at;
DROP INDEX finding_dismissals_by_key;
DROP TABLE finding_dismissals;
PRAGMA user_version = 53;"
        )
    };
}
pub(super) const UNDO_V54: &str = undo_v54!();

macro_rules! undo_v53 {
    () => {
        concat!(
            undo_v54!(),
            "DROP TABLE agent_rule_hides;
PRAGMA foreign_keys = OFF;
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
PRAGMA user_version = 52;"
        )
    };
}
pub(super) const UNDO_V53: &str = undo_v53!();

macro_rules! undo_v52 {
    () => {
        concat!(
            undo_v53!(),
            "CREATE TABLE pin_presses_v48 (
 seq INTEGER PRIMARY KEY,
 pin_id TEXT NOT NULL REFERENCES pins(id),
 session TEXT NOT NULL REFERENCES agent_sessions(id),
 version INTEGER NOT NULL,
 pressed TEXT NOT NULL CHECK(json_valid(pressed)),
 UNIQUE(pin_id, version)
) STRICT;
INSERT INTO pin_presses_v48 (seq,pin_id,session,version,pressed)
 SELECT seq,pin_id,session,version,pressed FROM pin_presses;
DROP TABLE pin_presses;
ALTER TABLE pin_presses_v48 RENAME TO pin_presses;
CREATE INDEX pin_presses_of ON pin_presses(session, seq);
CREATE TRIGGER pin_presses_owner BEFORE INSERT ON pin_presses
WHEN NOT EXISTS(SELECT 1 FROM pins WHERE id=NEW.pin_id AND session=NEW.session)
BEGIN SELECT RAISE(ABORT,'a press is told to its pin''s owner'); END;
CREATE TRIGGER pin_presses_fixed BEFORE UPDATE ON pin_presses
BEGIN SELECT RAISE(ABORT,'a press is what it was'); END;
PRAGMA user_version = 51;"
        )
    };
}
pub(super) const UNDO_V52: &str = undo_v52!();

macro_rules! undo_v51 {
    () => {
        concat!(
            undo_v52!(),
            "DROP INDEX briefing_promises;
CREATE INDEX briefing_promises ON commitments (due, created_at, id) WHERE due IS NOT NULL;
ALTER TABLE commitments DROP COLUMN done_at;
DROP TRIGGER pins_builtin_bridge;
DROP TRIGGER pins_builtin_kind;
DROP INDEX pins_builtin;
PRAGMA user_version = 50;"
        )
    };
}
pub(super) const UNDO_V51: &str = undo_v51!();

macro_rules! undo_v50 {
    () => {
        concat!(
            undo_v51!(),
            "DROP TRIGGER coder_acquire_problem;
DROP TRIGGER coder_acquire_disabled;
DROP TRIGGER coder_acquire_settlement;
DROP TRIGGER coder_acquire_final;
DROP TRIGGER coder_acquire_fixed;
DROP INDEX coder_acquire_by_change;
DROP INDEX coder_acquire_by_stage;
DROP TABLE coder_acquire;
PRAGMA user_version = 49;"
        )
    };
}
pub(super) const UNDO_V50: &str = undo_v50!();

macro_rules! undo_v49 {
    () => {
        concat!(
            undo_v50!(),
            "DROP TRIGGER memory_versions_stay;
DROP TRIGGER memory_versions_fixed;
DROP TRIGGER memories_versioned;
DROP TRIGGER memories_versioned_first;
DROP TRIGGER memories_room_back;
DROP TRIGGER memories_room;
DROP TRIGGER memories_stay;
DROP TRIGGER memories_version;
DROP TRIGGER memories_fixed;
DROP TRIGGER memories_first;
DROP TABLE memory_versions;
DROP TABLE memories;
DROP TRIGGER rule_versions_stay;
DROP TRIGGER rule_versions_fixed;
DROP TRIGGER rules_versioned;
DROP TRIGGER rules_versioned_first;
DROP TRIGGER rules_room_back;
DROP TRIGGER rules_room;
DROP TRIGGER rules_stay;
DROP TRIGGER rules_applied;
DROP TRIGGER rules_version;
DROP TRIGGER rules_fixed;
DROP TRIGGER rules_first;
DROP TABLE rule_versions;
DROP TABLE rules;
PRAGMA user_version = 48;"
        )
    };
}
pub(super) const UNDO_V49: &str = undo_v49!();

macro_rules! undo_v48 {
    () => {
        concat!(
            undo_v49!(),
            "DROP TRIGGER pin_presses_fixed;
DROP TRIGGER pin_presses_owner;
DROP INDEX pin_presses_of;
DROP TABLE pin_presses;
DROP TRIGGER pins_room_back;
DROP TRIGGER pins_room;
DROP TRIGGER pins_owner_ended_new;
DROP TRIGGER pins_owner_ended;
DROP TRIGGER pins_gone;
DROP TRIGGER pins_version;
DROP TRIGGER pins_stay;
DROP TRIGGER pins_fixed;
DROP INDEX pins_of_session;
DROP INDEX pins_until;
DROP INDEX pins_shown;
DROP TABLE pins;
PRAGMA user_version = 47;"
        )
    };
}
pub(super) const UNDO_V48: &str = undo_v48!();

macro_rules! undo_v47 {
    () => {
        concat!(
            undo_v48!(),
            "DROP TRIGGER pushes_of_coder;
DROP TRIGGER coder_jobs_stay;
DROP TRIGGER coder_phase;
DROP TRIGGER coder_draft;
DROP TRIGGER coder_once;
DROP TRIGGER coder_binding_fixed;
DROP TRIGGER coder_native_reserved;
DROP TRIGGER coder_job_session;
DROP INDEX coder_kept;
DROP TABLE coder_jobs;
DROP TRIGGER coder_intake_problem;
DROP TRIGGER coder_intake_disabled;
DROP TABLE coder_invalidations;
DROP TRIGGER coder_intake_stay;
DROP TRIGGER coder_intake_fixed;
DROP INDEX coder_intake_by_workstream;
DROP INDEX coder_intake_by_coder;
DROP INDEX coder_intake_by_change;
DROP TABLE coder_intake;
PRAGMA user_version = 46;"
        )
    };
}
pub(super) const UNDO_V47: &str = undo_v47!();

macro_rules! undo_v46 {
    () => {
        concat!(
            undo_v47!(),
            "DROP INDEX proposals_started;
DROP TABLE done_week;
DROP TRIGGER workstream_made_done;
DROP TRIGGER workstream_reopened;
DROP TRIGGER workstream_done;
DROP INDEX workstreams_done;
ALTER TABLE workstreams DROP COLUMN done_at;
PRAGMA user_version = 45;"
        )
    };
}
pub(super) const UNDO_V46: &str = undo_v46!();

macro_rules! undo_v45 {
    () => {
        concat!(
            undo_v46!(),
            "DROP TRIGGER autonomy_coder_removed;
DROP TRIGGER autonomy_coder_added;
DROP TRIGGER push_problem;
DROP TRIGGER push_disabled;
DROP TABLE push_invalidations;
DROP TRIGGER local_calls_stay;
DROP TRIGGER local_push_kept_local;
DROP TRIGGER local_push_is_local;
DROP TRIGGER local_answered_once;
DROP TRIGGER local_pushed_once;
DROP INDEX local_wakes;
DROP TABLE local_calls;
DROP TRIGGER pushes_stay;
DROP TRIGGER pushes_fixed;
DROP TRIGGER pushes_of_git_push;
DROP INDEX pushes_by_coder;
DROP INDEX pushes_by_session;
DROP INDEX pushes_by_change;
DROP TABLE pushes;
DROP TRIGGER actions_local_fixed;
DROP TRIGGER actions_local;
ALTER TABLE actions DROP COLUMN local;
PRAGMA user_version = 44;"
        )
    };
}
pub(super) const UNDO_V45: &str = undo_v45!();

macro_rules! undo_v44 {
    () => {
        concat!(
            undo_v45!(),
            "DROP TRIGGER coder_unwatched;
DROP TRIGGER coder_redeclared;
DROP TRIGGER coder_declared;
DROP TRIGGER coder_events;
DROP TRIGGER coder_latched;
DROP TRIGGER coder_disabled;
DROP TRIGGER coder_enabled;
DROP TRIGGER coder_fixed;
DROP INDEX coder_by_scope;
DROP TABLE coder_projects;
DROP TRIGGER rotate_coder;
DROP TABLE coder_epoch;
PRAGMA user_version = 43;"
        )
    };
}
pub(super) const UNDO_V44: &str = undo_v44!();

macro_rules! undo_v43 {
    () => {
        concat!(
            undo_v44!(),
            "CREATE TRIGGER incident_route AFTER UPDATE OF hello ON hellos
WHEN json_extract(NEW.hello,'$.state') IS NOT 'ok'
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE stage IN ('intake','waiting','ready')
 AND mapping IN (SELECT id FROM incident_searches WHERE json_extract(config,'$.channel.bridge')=NEW.bridge_id);
END;
PRAGMA user_version = 42;"
        )
    };
}
pub(super) const UNDO_V43: &str = undo_v43!();

macro_rules! undo_v42 {
    () => {
        concat!(
            undo_v43!(),
            "DROP TRIGGER incident_post_ended;
DROP TABLE incident_posts;
DROP TRIGGER incident_edited;
CREATE TRIGGER incident_edited AFTER UPDATE OF event ON events
WHEN OLD.kind IN ('alert.fired','query.threshold_breached') AND (
  OLD.link_source IS NOT NEW.link_source OR OLD.change_seq<>NEW.change_seq OR
  json_remove(OLD.event,'$.observed_at','$.scan_id','$.raw','$.request_id') IS NOT
  json_remove(NEW.event,'$.observed_at','$.scan_id','$.raw','$.request_id') OR
  (OLD.request_id IS NOT NEW.request_id AND NOT EXISTS(
    SELECT 1 FROM incident_sessions i JOIN incident_reads d ON d.session_id=i.session_id
    WHERE i.generation=OLD.change_seq AND d.request=i.request AND d.attempts>0
    AND d.state IN ('pending','ready') AND i.terminal IS NULL
    AND (OLD.request_id IS NULL OR OLD.request_id=d.request)
    AND (NEW.request_id IS NULL OR NEW.request_id=d.request))))
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND event_id=OLD.id
 AND stage IN ('intake','waiting','ready');
END;
PRAGMA user_version = 41;"
        )
    };
}
pub(super) const UNDO_V42: &str = undo_v42!();

macro_rules! undo_v41 {
    () => {
        concat!(
            undo_v42!(),
            "DROP TRIGGER incident_edited;
DROP TRIGGER incident_corrected;
DROP TRIGGER incident_writer_fixed;
ALTER TABLE incident_sessions DROP COLUMN writer;
DROP TRIGGER incident_read_closed;
DROP TABLE incident_hits;
DROP TABLE incident_reads;
CREATE TRIGGER incident_edited AFTER UPDATE OF event ON events
WHEN OLD.kind IN ('alert.fired','query.threshold_breached') AND (
  OLD.link_source IS NOT NEW.link_source OR OLD.change_seq<>NEW.change_seq OR
  json_remove(OLD.event,'$.observed_at','$.scan_id','$.raw') IS NOT
  json_remove(NEW.event,'$.observed_at','$.scan_id','$.raw'))
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND event_id=OLD.id
 AND stage IN ('intake','waiting','ready');
END;
PRAGMA user_version = 40;"
        )
    };
}
pub(super) const UNDO_V41: &str = undo_v41!();

macro_rules! undo_v40 {
    () => {
        concat!(
            undo_v41!(),
            "DROP TRIGGER incident_native_reserved;
DROP TRIGGER incident_owner_fixed;
DROP TABLE incident_sessions;
DROP INDEX incident_unclaimed;
DROP INDEX incident_ledger;
ALTER TABLE incident_intake DROP COLUMN owner_digest;
PRAGMA user_version = 39;"
        )
    };
}
pub(super) const UNDO_V40: &str = undo_v40!();

macro_rules! undo_v39 {
    () => {
        concat!(
            undo_v40!(),
            "DROP TRIGGER incident_watch;
DROP TRIGGER incident_drop;
DROP TRIGGER incident_reset;
DROP TRIGGER incident_sender;
DROP TRIGGER incident_sender_insert;
DROP TRIGGER incident_no_hello;
DROP TRIGGER incident_unavailable;
DROP TRIGGER incident_route;
DROP TRIGGER incident_policy;
DROP TRIGGER incident_configured;
DROP TRIGGER incident_disconnected;
DROP TRIGGER incident_invalid;
DROP TRIGGER incident_closed;
DROP TRIGGER incident_linked;
DROP TRIGGER incident_edited;
DROP TRIGGER incident_cursor;
DROP TRIGGER incident_scan;
DROP TRIGGER incident_confirm;
DROP TABLE incident_intake;
DROP TABLE incident_watches;
DROP INDEX incident_transitions;
DROP INDEX incident_latest;
DROP INDEX incident_reports;
PRAGMA user_version = 38;"
        )
    };
}
pub(super) const UNDO_V39: &str = undo_v39!();

macro_rules! undo_v38 {
    () => {
        concat!(
            undo_v39!(),
            "DROP TRIGGER incident_registration;
DROP TRIGGER incident_removed;
DROP TRIGGER incident_undeclared;
DROP TRIGGER incident_unwatched;
DROP TRIGGER incident_channel_kind;
DROP TRIGGER incident_declaration;
DROP TRIGGER incident_saved;
DROP TRIGGER incident_forgotten;
DROP TRIGGER incident_retired;
DROP TABLE incident_searches;
DROP TABLE incident_epoch;
PRAGMA user_version = 37;"
        )
    };
}
pub(super) const UNDO_V38: &str = undo_v38!();

macro_rules! undo_v37 {
    () => {
        concat!(
            undo_v38!(),
            "DROP TRIGGER fix_invalidated;
DROP TABLE fix_invalidations;
DROP TRIGGER fix_binding;
DROP TRIGGER fix_settlement;
DROP TRIGGER fix_cursor;
DROP TRIGGER fix_off;
DROP TRIGGER fix_ask;
DROP TRIGGER fix_no_hello;
DROP TRIGGER fix_scope;
DROP TRIGGER fix_declaration;
DROP TRIGGER fix_refresh;
DROP TRIGGER fix_pair_link;
DROP TRIGGER fix_pair_state;
DROP TABLE fix_intake;
DROP TABLE fix_pipelines;
DROP INDEX fix_openings;
DROP INDEX fix_tickets;
PRAGMA user_version = 36;"
        )
    };
}
pub(super) const UNDO_V37: &str = undo_v37!();

macro_rules! undo_v36 {
    () => {
        concat!(
            undo_v37!(),
            "DROP TRIGGER commitment_link;
DROP TRIGGER commitment_competitor;
DROP TRIGGER commitment_switch;
DROP TRIGGER commitment_cursor;
DROP TRIGGER commitment_off;
DROP TRIGGER commitment_undeclared;
DROP TRIGGER commitment_kinds;
DROP TRIGGER commitment_unwatched;
DROP TRIGGER commitment_closed;
DROP TRIGGER commitment_overlap;
DROP TRIGGER commitment_edit;
DROP TRIGGER commitment_target_changed;
DROP TRIGGER commitment_lost_owner;
DROP TRIGGER commitment_withdraw;
DROP TABLE commitment_marks;
DROP TABLE commitment_intake;
DROP TRIGGER commitment_abandoned;
DROP TABLE commitment_runs;
DROP VIEW commitment_owners;
DROP TABLE commitment_legacy;
DROP INDEX commitment_system;
DROP TABLE commitment_alias;
PRAGMA user_version = 35;"
        )
    };
}
pub(super) const UNDO_V36: &str = undo_v36!();

macro_rules! undo_v35 {
    () => {
        concat!(
            undo_v36!(),
            "DROP TABLE review_posts;
         DROP INDEX review_watching;
         ALTER TABLE watches DROP COLUMN review_bridge;
         ALTER TABLE watches DROP COLUMN review_key;
         ALTER TABLE watches DROP COLUMN review_source;
         ALTER TABLE watches DROP COLUMN review_posted;
         ALTER TABLE review_completions DROP COLUMN watch_key;
         PRAGMA user_version = 34;"
        )
    };
}
pub(super) const UNDO_V35: &str = undo_v35!();

macro_rules! undo_v34 {
    () => {
        concat!(
            undo_v35!(),
            "DROP TABLE review_completions;
         DROP INDEX review_closed;
         PRAGMA user_version = 33;"
        )
    };
}
pub(super) const UNDO_V34: &str = undo_v34!();

macro_rules! undo_v33 {
    () => {
        concat!(
            undo_v34!(),
            "DROP TRIGGER review_native_reserved;
 DROP TABLE review_sessions;
 DROP INDEX agent_native;
 DROP INDEX reviews_unclaimed;
 ALTER TABLE review_intake DROP COLUMN claimed;
 PRAGMA user_version = 32;"
        )
    };
}
pub(super) const UNDO_V33: &str = undo_v33!();

macro_rules! undo_v32 {
    () => {
        concat!(
            undo_v33!(),
            "DROP TRIGGER review_edited;
    DROP TRIGGER review_no_scope;
    DROP TRIGGER review_no_hello;
    DROP TRIGGER review_unmapped;
    DROP TRIGGER review_off;
    DROP TRIGGER review_settlement;
    DROP INDEX review_answers;
    DROP INDEX review_capacity;
    DROP TABLE review_intake;
    ALTER TABLE review_projects DROP COLUMN connected_at;
    PRAGMA user_version = 31;"
        )
    };
}
pub(super) const UNDO_V32: &str = undo_v32!();

macro_rules! undo_v31 {
    () => {
        concat!(
            undo_v32!(),
            "DROP TRIGGER autonomy_requests_changed;
         DROP TRIGGER review_sender_changed;
         DROP TABLE review_projects;
         PRAGMA user_version = 30;"
        )
    };
}
pub(super) const UNDO_V31: &str = undo_v31!();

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
fn v55_to_v56_upgrade_adds_event_triage_tables_and_preserves_existing_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v55.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    store.connection().execute_batch(undo_v56!()).unwrap();
    let old = Connection::open_in_memory().unwrap();
    for step in &MIGRATIONS[..55] {
        old.execute_batch(step).unwrap();
    }
    assert_eq!(schema(store.connection()), schema(&old));
    let before: Vec<_> = tables(&old)
        .iter()
        .map(|name| {
            let cols = columns(&old, name, "main");
            (
                name.clone(),
                cols.clone(),
                rows(store.connection(), name, &cols),
            )
        })
        .collect();
    drop(store);

    let upgraded = Store::open(&path).unwrap();
    let fresh = Store::open_in_memory().unwrap();
    assert_eq!(upgraded.schema_version().unwrap(), Store::known_version());
    assert_eq!(schema(upgraded.connection()), schema(fresh.connection()));
    for (name, cols, data) in before {
        assert_eq!(rows(upgraded.connection(), &name, &cols), data, "{name}");
    }
}
