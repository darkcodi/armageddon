//! The store's schema, as an ordered list of migrations. Migration `n` (from 1) takes a database
//! from `PRAGMA user_version` `n - 1` to `n`. A migration is never edited once it has landed:
//! a change is a new step at the end.

/// Every step, in order. `MIGRATIONS.len()` is the version this build writes.
pub const MIGRATIONS: &[&str] = &[V1];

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
