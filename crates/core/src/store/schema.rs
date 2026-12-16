//! The store's schema, as an ordered list of migrations. Migration `n` (from 1) takes a database
//! from `PRAGMA user_version` `n - 1` to `n`. A migration is never edited once it has landed:
//! a change is a new step at the end.

/// Every step, in order. `MIGRATIONS.len()` is the version this build writes.
pub const MIGRATIONS: &[&str] = &[V1, V2, V3];

/// Times are integer nanoseconds since 1970, UTC ([`super::time`]).
const V1: &str = r#"
CREATE TABLE hellos (
  bridge_id   TEXT PRIMARY KEY,
  hello       TEXT NOT NULL,
  received_at INTEGER NOT NULL
) STRICT;

CREATE TABLE scopes (
  bridge_id        TEXT NOT NULL,
  scope            TEXT NOT NULL,
  label            TEXT NOT NULL,
  kind             TEXT NOT NULL,
  interval_seconds INTEGER,
  declared_at      INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, scope)
) STRICT;

CREATE TABLE events (
  rowid       INTEGER PRIMARY KEY,
  bridge_id   TEXT NOT NULL,
  id          TEXT NOT NULL,
  kind        TEXT NOT NULL,
  scope       TEXT,
  subject     TEXT NOT NULL,
  occurred_at INTEGER NOT NULL,
  observed_at INTEGER NOT NULL,
  received_at INTEGER NOT NULL,
  revised_at  INTEGER NOT NULL,
  seen_at     INTEGER NOT NULL,
  deleted     INTEGER NOT NULL CHECK (deleted IN (0, 1)),
  request_id  TEXT,
  scan_id     TEXT,
  revision    INTEGER NOT NULL,
  late        INTEGER NOT NULL CHECK (late IN (0, 1)),
  event       TEXT NOT NULL,
  UNIQUE (bridge_id, id)
) STRICT;
CREATE INDEX events_by_time    ON events (occurred_at);
CREATE INDEX events_by_scope   ON events (bridge_id, scope, occurred_at);
CREATE INDEX events_by_subject ON events (subject);
CREATE INDEX events_by_request ON events (request_id) WHERE request_id IS NOT NULL;

CREATE TABLE event_revisions (
  event       INTEGER NOT NULL REFERENCES events (rowid) ON DELETE CASCADE,
  revision    INTEGER NOT NULL,
  kind        TEXT NOT NULL,
  title       TEXT,
  text        TEXT,
  deleted     INTEGER NOT NULL CHECK (deleted IN (0, 1)),
  edited_at   INTEGER,
  received_at INTEGER NOT NULL,
  replaced_at INTEGER NOT NULL,
  PRIMARY KEY (event, revision)
) STRICT;

CREATE TABLE scan_reports (
  seq         INTEGER PRIMARY KEY,
  bridge_id   TEXT NOT NULL,
  scan_id     TEXT NOT NULL,
  run_id      TEXT,
  scope       TEXT NOT NULL,
  window_from INTEGER NOT NULL,
  window_to   INTEGER NOT NULL CHECK (window_to >= window_from),
  status      TEXT NOT NULL CHECK (status IN ('complete', 'partial', 'failed')),
  events      INTEGER NOT NULL,
  started_at  INTEGER NOT NULL,
  finished_at INTEGER NOT NULL,
  received_at INTEGER NOT NULL,
  clamped     INTEGER NOT NULL CHECK (clamped IN (0, 1)),
  request_id  TEXT,
  report      TEXT NOT NULL,
  UNIQUE (bridge_id, scan_id)
) STRICT;
CREATE INDEX scan_reports_by_scope ON scan_reports (bridge_id, scope, seq);
CREATE INDEX scan_reports_complete ON scan_reports (bridge_id, scope, window_from)
  WHERE status = 'complete';

CREATE VIRTUAL TABLE events_fts USING fts5 (
  title, text, subject_title, actor, location,
  content = '', contentless_delete = 1,
  tokenize = 'unicode61 remove_diacritics 2'
);
"#;

/// Registered bridges (SPEC §7.1). A secret variable's value and the token are never here: they
/// are in the keyring ([`crate::secrets`]).
const V2: &str = r#"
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

CREATE TABLE bridge_env (
  bridge_id TEXT NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  position  INTEGER NOT NULL,
  name      TEXT NOT NULL,
  secret    INTEGER NOT NULL CHECK (secret IN (0, 1)),
  value     TEXT,
  CHECK ((secret = 1) = (value IS NULL)),
  PRIMARY KEY (bridge_id, position),
  UNIQUE (bridge_id, name)
) STRICT;
"#;

/// Requests the daemon sends its bridges (SPEC §9.6, §13), and their outcomes. `outcome` is the
/// outcome as received, in JCS, so a duplicate is recognised byte for byte (SPEC §13.3).
/// `result` is kept even when it failed its check; `result_valid` says which.
const V3: &str = r#"
CREATE TABLE requests (
  request_id     TEXT PRIMARY KEY,
  bridge_id      TEXT NOT NULL,
  kind           TEXT NOT NULL,
  params         TEXT NOT NULL,
  deadline       INTEGER NOT NULL,
  state          TEXT NOT NULL
                 CHECK (state IN ('created', 'sent', 'completed', 'failed', 'expired')),
  created_at     INTEGER NOT NULL,
  sent_at        INTEGER,
  finished_at    INTEGER,
  error          TEXT,
  outcome        TEXT,
  outcome_status TEXT CHECK (outcome_status IN ('completed', 'failed')),
  outcome_at     INTEGER,
  events         INTEGER,
  result         TEXT,
  result_valid   INTEGER CHECK (result_valid IN (0, 1)),
  result_problem TEXT,
  CHECK ((outcome IS NULL) = (outcome_status IS NULL)),
  CHECK ((outcome IS NULL) OR state = outcome_status),
  CHECK ((result IS NULL) = (result_valid IS NULL)),
  CHECK ((result_valid = 0) = (result_problem IS NOT NULL))
) STRICT;

CREATE INDEX requests_by_bridge ON requests (bridge_id, created_at);
CREATE INDEX requests_open ON requests (deadline) WHERE state IN ('created', 'sent');
"#;
