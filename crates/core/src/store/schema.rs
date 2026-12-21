//! The store's v0.3.0 schema (`PRAGMA application_id = 0x41524D33`), starting from `V1`
//! plus additive migrations.
//!
//! No migrations are carried over from v0.2.x databases. Opening a database that already has
//! tables and a different `application_id` fails with [`StoreError::IncompatibleSchema`].

/// SQLite `PRAGMA application_id` identifying an Armageddon v0.3.0 database ("ARM3").
pub const APPLICATION_ID: i32 = 0x4152_4D33;

/// Every step, in order. `MIGRATIONS.len()` is the version this build writes.
pub const MIGRATIONS: &[&str] = &[V1, V2, V3, V4, V5, V6];

/// Versions that rebuild a table referenced by others.
pub const REBUILDS: &[i64] = &[6];

/// Times are integer nanoseconds since 1970, UTC ([`super::time`]).
const V1: &str = r#"
-- ---------------------------------------------------------------------------------------------
-- Bridge protocol & ingest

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
  stale_at         INTEGER,
  PRIMARY KEY (bridge_id, scope)
) STRICT;

CREATE TABLE bridges (
  bridge_id          TEXT PRIMARY KEY,
  name               TEXT NOT NULL,
  created_at         INTEGER NOT NULL,
  enabled            INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  removing           INTEGER NOT NULL DEFAULT 0 CHECK (removing IN (0, 1)),
  mode               TEXT NOT NULL CHECK (mode IN ('command', 'url', 'builtin')),
  program            TEXT,
  path               TEXT,
  args               TEXT,
  cwd                TEXT,
  url                TEXT,
  builtin            TEXT CHECK (builtin IS NULL OR builtin IN ('gitlab', 'jira', 'sentry', 'slack', 'splunk')),
  last_heard_at      INTEGER,
  watched_since      INTEGER NOT NULL DEFAULT 0,
  keyring_generation TEXT,
  keyring_epoch      BLOB,
  link_source        BLOB NOT NULL DEFAULT X'',
  CHECK (mode = 'command' AND program IS NOT NULL AND path IS NOT NULL AND args IS NOT NULL
         AND url IS NULL AND builtin IS NULL
      OR mode = 'url' AND url IS NOT NULL AND program IS NULL AND path IS NULL AND args IS NULL
         AND cwd IS NULL AND builtin IS NULL
      OR mode = 'builtin' AND builtin IS NOT NULL AND program IS NULL AND path IS NULL
         AND args IS NULL AND cwd IS NULL AND url IS NULL)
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

CREATE TABLE awaiting_hello (
  bridge_id TEXT PRIMARY KEY REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  system    TEXT NOT NULL,
  account   TEXT
) STRICT;

CREATE TABLE keyring_sequence (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  issued    INTEGER NOT NULL CHECK (issued >= 0),
  pending   INTEGER NOT NULL CHECK (pending BETWEEN 0 AND 1024)
) STRICT;
INSERT INTO keyring_sequence VALUES (1, 0, 0);

CREATE TABLE keyring_journal (
  seq        INTEGER PRIMARY KEY,
  bridge_id  TEXT NOT NULL,
  generation TEXT,
  state      TEXT NOT NULL CHECK (state IN ('staged', 'lost', 'retired')),
  CHECK (generation IS NOT NULL OR state = 'retired')
) STRICT;
CREATE INDEX keyring_by_state  ON keyring_journal (state, seq);
CREATE INDEX keyring_by_bridge ON keyring_journal (bridge_id, state);
CREATE TRIGGER keyring_drained AFTER DELETE ON keyring_journal
BEGIN UPDATE keyring_sequence SET pending = pending - 1; END;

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
  change_seq  INTEGER NOT NULL DEFAULT 0,
  link_source BLOB DEFAULT X'',
  UNIQUE (bridge_id, id)
) STRICT;
CREATE INDEX events_by_time     ON events (occurred_at);
CREATE INDEX events_by_scope    ON events (bridge_id, scope, occurred_at);
CREATE INDEX events_by_subject  ON events (subject, occurred_at);
CREATE INDEX events_by_request  ON events (request_id) WHERE request_id IS NOT NULL;
CREATE INDEX events_by_id       ON events (id);
CREATE INDEX events_by_location ON events (bridge_id, json_extract(event, '$.location.ref'))
  WHERE deleted = 0;
CREATE UNIQUE INDEX events_by_change ON events (change_seq);
CREATE INDEX events_by_thread   ON events (bridge_id, subject, occurred_at, id) WHERE deleted = 0;

CREATE TABLE event_changes (
  only INTEGER PRIMARY KEY CHECK (only = 1),
  last INTEGER NOT NULL CHECK (last >= 0)
) STRICT;
INSERT INTO event_changes (only, last) VALUES (1, 0);
CREATE TRIGGER event_changes_only_grow BEFORE UPDATE ON event_changes WHEN NEW.last <= OLD.last
BEGIN SELECT RAISE(ABORT, 'a change seq only grows'); END;
CREATE TRIGGER event_changes_stay BEFORE DELETE ON event_changes
BEGIN SELECT RAISE(ABORT, 'the change seq is kept'); END;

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

CREATE VIRTUAL TABLE events_fts USING fts5 (
  title, text, subject_title, actor, location,
  content = '', contentless_delete = 1,
  tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE event_refs (
  ref   TEXT NOT NULL,
  event INTEGER NOT NULL REFERENCES events (rowid),
  PRIMARY KEY (ref, event)
) STRICT, WITHOUT ROWID;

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

-- ---------------------------------------------------------------------------------------------
-- Playbooks (unified single prompt + autonomy level)

CREATE TABLE playbooks (
  id                   TEXT    PRIMARY KEY,
  name                 TEXT    NOT NULL UNIQUE,
  enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  prompt               TEXT    NOT NULL,
  autonomy             TEXT    NOT NULL DEFAULT 'propose_only'
                       CHECK (autonomy IN ('propose_only', 'autonomous_read_subagents', 'autonomous_write_subagents')),
  model                TEXT,
  max_runs_per_hour    INTEGER NOT NULL DEFAULT 3 CHECK (max_runs_per_hour >= 1),
  max_open_per_subject INTEGER NOT NULL DEFAULT 1 CHECK (max_open_per_subject >= 1),
  per_run_micros       INTEGER CHECK (per_run_micros IS NULL OR per_run_micros >= 10000),
  preset               TEXT,
  created_at           INTEGER NOT NULL,
  updated_at           INTEGER NOT NULL
) STRICT;

-- ---------------------------------------------------------------------------------------------
-- Workstreams, folders, event links, proposals, categorizations, promises, notes, watches

CREATE TABLE workstreams (
  id              TEXT PRIMARY KEY,
  title           TEXT NOT NULL,
  goal            TEXT,
  state           TEXT NOT NULL CHECK (state IN ('next', 'doing', 'waiting', 'done', 'archived')),
  priority        TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('urgent', 'high', 'normal', 'low')),
  lead_session_id TEXT REFERENCES agent_sessions (id) ON DELETE SET NULL,
  looked_at       INTEGER,
  done_at         INTEGER,
  create_key      TEXT,
  create_digest   BLOB,
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX workstreams_by_create_key ON workstreams (create_key)
  WHERE create_key IS NOT NULL;
CREATE INDEX workstreams_done ON workstreams (done_at) WHERE done_at IS NOT NULL;
CREATE TRIGGER workstream_done AFTER UPDATE OF state ON workstreams
WHEN NEW.state = 'done' AND OLD.state <> 'done'
BEGIN UPDATE workstreams SET done_at = NEW.updated_at WHERE id = NEW.id; END;
CREATE TRIGGER workstream_reopened AFTER UPDATE OF state ON workstreams
WHEN NEW.state IN ('next', 'doing', 'waiting')
BEGIN UPDATE workstreams SET done_at = NULL WHERE id = NEW.id AND done_at IS NOT NULL; END;
CREATE TRIGGER workstream_made_done AFTER INSERT ON workstreams WHEN NEW.state = 'done'
BEGIN UPDATE workstreams SET done_at = NEW.updated_at WHERE id = NEW.id; END;

CREATE TABLE done_week (
  one   INTEGER PRIMARY KEY CHECK (one = 1),
  since INTEGER NOT NULL
) STRICT;

CREATE TABLE workstream_folders (
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  path          TEXT    NOT NULL,
  added_at      INTEGER NOT NULL,
  PRIMARY KEY (workstream_id, path)
) STRICT;

CREATE TABLE workstream_links (
  workstream_id   TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  ref             TEXT    NOT NULL,
  n               INTEGER NOT NULL CHECK (n >= 0),
  source_bridge   TEXT,
  source_identity BLOB,
  source_label    TEXT,
  PRIMARY KEY (ref, workstream_id),
  UNIQUE (workstream_id, n)
) STRICT, WITHOUT ROWID;

CREATE TABLE workstream_events (
  workstream_id     TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  bridge_id         TEXT    NOT NULL,
  event_id          TEXT    NOT NULL,
  linked_at         INTEGER NOT NULL,
  linked_by         TEXT    NOT NULL CHECK (linked_by IN ('categorizer', 'user', 'proposal')),
  delivered_to_lead INTEGER NOT NULL DEFAULT 0 CHECK (delivered_to_lead IN (0, 1)),
  PRIMARY KEY (workstream_id, bridge_id, event_id)
) STRICT;
CREATE INDEX workstream_events_by_event ON workstream_events (bridge_id, event_id);
CREATE INDEX workstream_events_undelivered ON workstream_events (workstream_id, linked_at)
  WHERE delivered_to_lead = 0;

CREATE TABLE workstream_proposals (
  id                     TEXT PRIMARY KEY,
  title                  TEXT NOT NULL,
  goal                   TEXT,
  priority               TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('urgent', 'high', 'normal', 'low')),
  folders_json           TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(folders_json)),
  why                    TEXT NOT NULL,
  state                  TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'merged', 'discarded')),
  resolved_workstream_id TEXT,
  created_at             INTEGER NOT NULL,
  updated_at             INTEGER NOT NULL
) STRICT;
CREATE INDEX workstream_proposals_by_state ON workstream_proposals (state, created_at DESC, id DESC);

CREATE TABLE workstream_proposal_events (
  proposal_id TEXT    NOT NULL REFERENCES workstream_proposals (id) ON DELETE CASCADE,
  bridge_id   TEXT    NOT NULL,
  event_id    TEXT    NOT NULL,
  linked_at   INTEGER NOT NULL,
  PRIMARY KEY (proposal_id, bridge_id, event_id)
) STRICT;
CREATE INDEX workstream_proposal_events_by_event ON workstream_proposal_events (bridge_id, event_id);

CREATE TABLE event_categorizations (
  bridge_id      TEXT    NOT NULL,
  event_id       TEXT    NOT NULL,
  status         TEXT    NOT NULL CHECK (status IN ('pending', 'linked', 'proposed', 'discarded')),
  why            TEXT,
  categorized_at INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, event_id)
) STRICT;
CREATE INDEX event_categorizations_by_status ON event_categorizations (status, categorized_at DESC);

CREATE TABLE notes (
  id            TEXT    PRIMARY KEY,
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  text          TEXT    NOT NULL CHECK (length(text) BETWEEN 1 AND 4000),
  author        TEXT    NOT NULL,
  at            INTEGER NOT NULL
) STRICT;
CREATE INDEX notes_by_workstream ON notes (workstream_id, at, id);

CREATE TABLE commitments (
  id            TEXT    PRIMARY KEY,
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  to_json       TEXT,
  text          TEXT    NOT NULL CHECK (length(text) BETWEEN 1 AND 500),
  due_date      TEXT    CHECK (due_date IS NULL OR date(due_date) IS due_date),
  done_at       INTEGER,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
) STRICT;
CREATE INDEX commitments_by_workstream ON commitments (workstream_id, created_at, id);
CREATE INDEX commitments_by_due ON commitments (workstream_id, due_date)
  WHERE due_date IS NOT NULL AND done_at IS NULL;

-- ---------------------------------------------------------------------------------------------
-- Agents (Categorizer, Lead, Subagent)

CREATE TABLE agent_sessions (
  seq               INTEGER PRIMARY KEY,
  id                TEXT    NOT NULL UNIQUE,
  kind              TEXT    NOT NULL CHECK (kind IN ('lead', 'subagent')),
  capability        TEXT    NOT NULL CHECK (capability IN ('read_only', 'write_folders')),
  workstream_id     TEXT    REFERENCES workstreams (id) ON DELETE SET NULL,
  parent_session_id TEXT    REFERENCES agent_sessions (id) ON DELETE SET NULL,
  playbook_id       TEXT    REFERENCES playbooks (id) ON DELETE SET NULL,
  label             TEXT,
  cwd               TEXT    NOT NULL,
  claude_session_id TEXT    NOT NULL,
  model             TEXT    NOT NULL,
  state             TEXT    NOT NULL,
  state_name        TEXT    NOT NULL CHECK (state_name IN
                    ('queued', 'working', 'needs_you', 'idle', 'live', 'done', 'failed', 'stopped')),
  live_id           TEXT,
  live_pid          INTEGER,
  queued_turn       TEXT,
  given_through     INTEGER NOT NULL DEFAULT 0,
  pressed_through   INTEGER NOT NULL DEFAULT 0,
  started_at        INTEGER NOT NULL,
  ended_at          INTEGER,
  ran_ms            INTEGER NOT NULL CHECK (ran_ms >= 0),
  running_since     INTEGER,
  cost_micros       INTEGER CHECK (cost_micros IS NULL OR cost_micros >= 0),
  host              TEXT    NOT NULL,
  entries_n         INTEGER NOT NULL DEFAULT 0,
  entries_dropped   INTEGER NOT NULL DEFAULT 0,
  rank              INTEGER GENERATED ALWAYS AS
                    (CASE state_name WHEN 'needs_you' THEN 0 WHEN 'working' THEN 1 ELSE 2 END) VIRTUAL,
  CHECK (json_extract(state, '$.state') IS state_name),
  CHECK ((live_id IS NOT NULL) = (state_name = 'live')),
  CHECK (live_id IS NULL OR live_id IS json_extract(state, '$.live')),
  CHECK (live_pid IS NULL OR (live_id IS NOT NULL AND live_pid >= 2)),
  CHECK ((ended_at IS NOT NULL) = (state_name IN ('done', 'failed', 'stopped'))),
  CHECK (running_since IS NULL OR state_name IN ('working', 'needs_you')),
  CHECK (entries_dropped >= 0 AND entries_dropped <= entries_n)
) STRICT;
CREATE INDEX agent_sessions_current    ON agent_sessions (rank, started_at DESC, seq DESC)
  WHERE ended_at IS NULL;
CREATE INDEX agent_sessions_earlier    ON agent_sessions (ended_at DESC, seq DESC)
  WHERE ended_at IS NOT NULL;
CREATE INDEX agent_sessions_workstream ON agent_sessions (workstream_id)
  WHERE workstream_id IS NOT NULL;
CREATE INDEX agent_sessions_parent     ON agent_sessions (parent_session_id)
  WHERE parent_session_id IS NOT NULL;
CREATE TRIGGER agent_sessions_never_change
BEFORE UPDATE OF seq, id, kind, capability, parent_session_id, cwd, claude_session_id,
  started_at ON agent_sessions
BEGIN SELECT RAISE(ABORT, 'a session is what it was made as'); END;
CREATE TRIGGER agent_sessions_stay BEFORE DELETE ON agent_sessions
BEGIN SELECT RAISE(ABORT, 'a session is kept'); END;

CREATE TABLE playbook_runs (
  session_id  TEXT    PRIMARY KEY REFERENCES agent_sessions (id) ON DELETE CASCADE,
  playbook_id TEXT    NOT NULL REFERENCES playbooks (id) ON DELETE CASCADE,
  subject_key TEXT    NOT NULL,
  started_at  INTEGER NOT NULL
) STRICT;
CREATE INDEX playbook_runs_by_hour    ON playbook_runs (playbook_id, started_at DESC);
CREATE INDEX playbook_runs_by_subject ON playbook_runs (playbook_id, subject_key);

CREATE TABLE agent_runs (
  seq         INTEGER PRIMARY KEY,
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  n           INTEGER NOT NULL CHECK (n >= 1),
  run_id      TEXT    NOT NULL UNIQUE,
  started_at  INTEGER NOT NULL,
  ended_at    INTEGER,
  outcome     TEXT    CHECK (outcome IN ('rested', 'failed', 'stopped', 'parked', 'interrupted')),
  kept_n      INTEGER NOT NULL DEFAULT 0 CHECK (kept_n >= 0),
  kept_bytes  INTEGER NOT NULL DEFAULT 0 CHECK (kept_bytes >= 0),
  dropped_n   INTEGER NOT NULL DEFAULT 0 CHECK (dropped_n >= 0),
  UNIQUE (session_seq, n),
  CHECK ((ended_at IS NULL) = (outcome IS NULL)),
  CHECK (ended_at IS NULL OR ended_at >= started_at)
) STRICT;
CREATE UNIQUE INDEX agent_runs_open ON agent_runs (session_seq) WHERE ended_at IS NULL;
CREATE TRIGGER agent_runs_never_change
BEFORE UPDATE OF seq, session_seq, n, run_id, started_at ON agent_runs
BEGIN SELECT RAISE(ABORT, 'a run is the one it was started as'); END;

CREATE TABLE agent_entries (
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  n           INTEGER NOT NULL CHECK (n >= 1),
  at          INTEGER NOT NULL,
  entry       TEXT    NOT NULL,
  PRIMARY KEY (session_seq, n)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER agent_entries_keep_at BEFORE UPDATE OF session_seq, n, at ON agent_entries
BEGIN SELECT RAISE(ABORT, 'an entry keeps its place and when it began'); END;

CREATE TABLE agent_ledger (
  run_id        TEXT    PRIMARY KEY,
  kind          TEXT    NOT NULL CHECK (kind IN ('categorizer', 'lead', 'subagent')),
  most          INTEGER CHECK (most IS NULL OR most >= 0),
  at            INTEGER NOT NULL,
  session       TEXT    CHECK (session IS NULL OR length(CAST(session AS BLOB)) <= 64),
  charged_at    INTEGER,
  usd           INTEGER CHECK (usd IS NULL OR usd >= 0),
  failed        INTEGER CHECK (failed IN (0, 1)),
  session_total INTEGER CHECK (session_total IS NULL OR session_total >= 0),
  estimated     INTEGER CHECK (estimated IN (0, 1)),
  CHECK ((charged_at IS NULL) = (usd IS NULL)),
  CHECK ((charged_at IS NULL) = (failed IS NULL)),
  CHECK ((charged_at IS NULL) = (estimated IS NULL)),
  CHECK (charged_at IS NOT NULL OR session_total IS NULL)
) STRICT;
CREATE INDEX agent_ledger_charged ON agent_ledger (charged_at);
CREATE INDEX agent_ledger_session ON agent_ledger (session, session_total)
  WHERE session_total IS NOT NULL;

CREATE TABLE agent_fetched (
  seq         INTEGER PRIMARY KEY,
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  run_seq     INTEGER NOT NULL REFERENCES agent_runs (seq),
  ref         TEXT    NOT NULL CHECK (length(CAST(ref AS BLOB)) BETWEEN 1 AND 512),
  kind        TEXT    NOT NULL CHECK (kind IN ('object', 'event')),
  object      TEXT,
  event_rowid INTEGER,
  bytes       INTEGER NOT NULL CHECK (bytes >= 0),
  at          INTEGER NOT NULL,
  dropped     INTEGER NOT NULL DEFAULT 0 CHECK (dropped IN (0, 1)),
  CHECK (CASE WHEN dropped = 1 THEN object IS NULL AND event_rowid IS NULL AND bytes = 0
              WHEN kind = 'object' THEN object IS NOT NULL AND event_rowid IS NULL
              ELSE event_rowid IS NOT NULL AND object IS NULL END)
) STRICT;
CREATE INDEX agent_fetched_by_ref  ON agent_fetched (session_seq, ref, dropped, seq);
CREATE INDEX agent_fetched_kept    ON agent_fetched (run_seq, seq) WHERE dropped = 0;
CREATE INDEX agent_fetched_dropped ON agent_fetched (run_seq, seq) WHERE dropped = 1;

CREATE TABLE agent_intake (
  only   INTEGER PRIMARY KEY CHECK (only = 1),
  cursor INTEGER NOT NULL CHECK (cursor >= 0)
) STRICT;

CREATE TABLE agent_asks (
  seq         INTEGER PRIMARY KEY,
  id          TEXT    NOT NULL UNIQUE,
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  run_seq     INTEGER NOT NULL REFERENCES agent_runs (seq),
  ask_key     TEXT    NOT NULL CHECK (length(CAST(ask_key AS BLOB)) BETWEEN 1 AND 256),
  kind        TEXT    NOT NULL CHECK (kind IN ('permission', 'question')),
  what        TEXT    NOT NULL CHECK (json_valid(what) AND json_extract(what, '$.ask') IS kind),
  rule        TEXT    CHECK (rule IS NULL OR json_valid(rule)),
  asked_at    INTEGER NOT NULL,
  state_name  TEXT    NOT NULL
              CHECK (state_name IN ('waiting', 'answered', 'withdrawn', 'expired')),
  answer      TEXT    CHECK (answer IS NULL OR json_valid(answer)),
  answered_by TEXT    CHECK (answered_by IN ('you', 'rule')),
  ended_at    INTEGER,
  needs_you   INTEGER GENERATED ALWAYS AS (state_name = 'waiting') VIRTUAL,
  UNIQUE (session_seq, ask_key),
  CHECK ((rule IS NULL) = (json_extract(what, '$.always_allow') IS NULL)),
  CHECK ((state_name = 'answered') = (answer IS NOT NULL)),
  CHECK ((answer IS NULL) = (answered_by IS NULL)),
  CHECK ((state_name = 'waiting') = (ended_at IS NULL)),
  CHECK (ended_at IS NULL OR ended_at >= asked_at),
  CHECK (answered_by IS NOT 'rule'
         OR (kind = 'permission' AND json_extract(answer, '$.choice') IS 'allow_once')),
  CHECK (state_name <> 'expired' OR kind = 'permission'),
  CHECK (json_extract(answer, '$.choice') IS NOT 'always_allow' OR rule IS NOT NULL)
) STRICT;
CREATE INDEX agent_asks_waiting    ON agent_asks (state_name, asked_at DESC, seq DESC)
  WHERE state_name = 'waiting';
CREATE INDEX agent_asks_of_session ON agent_asks (session_seq, state_name);
CREATE INDEX agent_asks_of_run     ON agent_asks (run_seq, state_name);
CREATE TRIGGER agent_asks_never_change
BEFORE UPDATE OF seq, id, session_seq, run_seq, ask_key, kind, what, rule, asked_at ON agent_asks
BEGIN SELECT RAISE(ABORT, 'an ask is what was asked'); END;
CREATE TRIGGER agent_asks_end_once BEFORE UPDATE ON agent_asks WHEN OLD.state_name <> 'waiting'
BEGIN SELECT RAISE(ABORT, 'an ask ends once'); END;
CREATE TRIGGER agent_asks_stay BEFORE DELETE ON agent_asks
BEGIN SELECT RAISE(ABORT, 'an ask is kept'); END;

CREATE TABLE agent_rules (
  seq           INTEGER PRIMARY KEY,
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  kind          TEXT    NOT NULL CHECK (kind IN ('lead', 'subagent')),
  rule          TEXT    NOT NULL CHECK (json_valid(rule)),
  made_at       INTEGER NOT NULL,
  ask_seq       INTEGER NOT NULL UNIQUE REFERENCES agent_asks (seq)
) STRICT;
CREATE INDEX agent_rules_of ON agent_rules (workstream_id, kind);
CREATE TRIGGER agent_rules_never_change BEFORE UPDATE ON agent_rules
BEGIN SELECT RAISE(ABORT, 'a rule is what it was made as'); END;

CREATE TABLE agent_settings (
  singleton                        INTEGER PRIMARY KEY CHECK (singleton = 1),
  categorizer_model                TEXT    NOT NULL,
  categorizer_debounce_s           INTEGER NOT NULL,
  categorizer_cooldown_s           INTEGER NOT NULL,
  categorizer_fast_lane_cooldown_s INTEGER,
  categorizer_notes                TEXT    NOT NULL DEFAULT '',
  lead_default_model               TEXT    NOT NULL,
  lead_per_run_micros              INTEGER,
  lead_per_day_micros              INTEGER,
  subagent_default_model           TEXT    NOT NULL,
  subagent_at_once                 INTEGER NOT NULL,
  subagent_per_run_micros          INTEGER,
  subagent_per_day_micros          INTEGER,
  total_at_once                    INTEGER NOT NULL,
  total_per_day_micros             INTEGER,
  revision                         INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295)
) STRICT;
INSERT INTO agent_settings (
  singleton, categorizer_model, categorizer_debounce_s, categorizer_cooldown_s,
  categorizer_fast_lane_cooldown_s, categorizer_notes, lead_default_model, lead_per_run_micros,
  lead_per_day_micros, subagent_default_model, subagent_at_once, subagent_per_run_micros,
  subagent_per_day_micros, total_at_once, total_per_day_micros, revision
) VALUES (1, 'haiku', 20, 300, 30, '', 'opus', NULL, NULL, 'sonnet', 4, NULL, NULL, 6, NULL, 0);

-- ---------------------------------------------------------------------------------------------
-- Requests (SPEC §9.6, §13)

CREATE TABLE requests (
  request_id     TEXT    PRIMARY KEY,
  bridge_id      TEXT    NOT NULL,
  kind           TEXT    NOT NULL,
  params         TEXT    NOT NULL,
  deadline       INTEGER NOT NULL,
  state          TEXT    NOT NULL
                 CHECK (state IN ('created', 'sent', 'completed', 'failed', 'expired')),
  created_at     INTEGER NOT NULL,
  sent_at        INTEGER,
  finished_at    INTEGER,
  error          TEXT,
  outcome        TEXT,
  outcome_status TEXT    CHECK (outcome_status IN ('completed', 'failed')),
  outcome_at     INTEGER,
  events         INTEGER,
  result         TEXT,
  result_valid   INTEGER CHECK (result_valid IN (0, 1)),
  result_problem TEXT,
  agent_session  TEXT    REFERENCES agent_sessions (id),
  agent_key      TEXT
    CHECK ((agent_session IS NULL) = (agent_key IS NULL))
    CHECK (length(agent_key) = 64 AND agent_key NOT GLOB '*[^0-9a-f]*'),
  agent_ended_at INTEGER CHECK (agent_ended_at IS NULL OR agent_session IS NOT NULL),
  agent_error    TEXT    CHECK (agent_error IS NULL OR agent_ended_at IS NOT NULL),
  CHECK ((outcome IS NULL) = (outcome_status IS NULL)),
  CHECK ((outcome IS NULL) OR state = outcome_status),
  CHECK ((result IS NULL) = (result_valid IS NULL)),
  CHECK ((result_valid = 0) = (result_problem IS NOT NULL))
) STRICT;
CREATE INDEX requests_by_bridge       ON requests (bridge_id, created_at);
CREATE INDEX requests_open            ON requests (deadline) WHERE state IN ('created', 'sent');
CREATE UNIQUE INDEX requests_agent_pending ON requests (agent_session, agent_key)
  WHERE agent_session IS NOT NULL AND state IN ('created', 'sent');
CREATE INDEX requests_agent_calls     ON requests (agent_session, agent_key)
  WHERE agent_session IS NOT NULL;
CREATE TRIGGER requests_agent_binding BEFORE UPDATE OF agent_session, agent_key ON requests
WHEN NEW.agent_session IS NOT OLD.agent_session OR NEW.agent_key IS NOT OLD.agent_key
BEGIN SELECT RAISE(ABORT, 'a request keeps its session and key'); END;
CREATE TRIGGER requests_agent_end BEFORE UPDATE OF agent_ended_at, agent_error ON requests
WHEN OLD.agent_ended_at IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a request keeps its first resolution'); END;

-- ---------------------------------------------------------------------------------------------
-- Proposals, revisions, approvals, actions, executor (I1 & I2 safety triggers preserved verbatim)

CREATE TABLE proposals (
  seq                   INTEGER PRIMARY KEY,
  id                    TEXT    NOT NULL UNIQUE,
  workstream_id         TEXT    REFERENCES workstreams (id) ON DELETE SET NULL,
  playbook_id           TEXT    REFERENCES playbooks (id) ON DELETE SET NULL,
  origin                TEXT    NOT NULL DEFAULT 'system'
                        CHECK (origin IN ('playbook', 'proactive', 'user_chat', 'system')),
  created_at            INTEGER NOT NULL,
  about                 TEXT,
  place                 TEXT,
  cause                 TEXT,
  why_now               TEXT,
  bridge_id             TEXT,
  kind                  TEXT,
  suggestion            TEXT,
  revision              INTEGER,
  state                 TEXT    NOT NULL,
  state_name            TEXT    NOT NULL CHECK (state_name IN ('pending', 'counting_down', 'sending', 'sent',
                          'failed', 'not_sent', 'unknown', 'expired', 'stale', 'deferred', 'hidden',
                          'rejected', 'dismissed', 'accepted', 'withdrawn')),
  state_at              INTEGER NOT NULL,
  needs_you             INTEGER NOT NULL CHECK (needs_you IN (0, 1)),
  dev_key               TEXT    UNIQUE,
  deferred_until        INTEGER,
  target                TEXT,
  suggestion_key        TEXT,
  agent_session         INTEGER REFERENCES agent_sessions (seq),
  orphaned              INTEGER NOT NULL DEFAULT 0
                        CHECK (orphaned = 0 OR (orphaned = 1 AND bridge_id IS NOT NULL)),
  sender_changed        INTEGER NOT NULL DEFAULT 0
                        CHECK (sender_changed = 0 OR (sender_changed = 1 AND orphaned = 1)),
  suggestion_generation INTEGER NOT NULL DEFAULT 0 CHECK (suggestion_generation >= 0),
  CHECK (bridge_id IS NOT NULL AND kind IS NOT NULL AND revision IS NOT NULL AND suggestion IS NULL
      OR bridge_id IS NULL AND kind IS NULL AND revision IS NULL AND suggestion IS NOT NULL),
  CHECK (suggestion_key IS NULL OR suggestion IS NOT NULL),
  FOREIGN KEY (id, revision) REFERENCES revisions (proposal_id, n) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX proposals_by_state      ON proposals (state_name, seq);
CREATE INDEX proposals_needing_you   ON proposals (seq) WHERE needs_you = 1;
CREATE INDEX proposals_by_workstream ON proposals (workstream_id, seq);
CREATE INDEX proposals_deferred_until ON proposals (deferred_until)
  WHERE deferred_until IS NOT NULL;
CREATE INDEX proposals_decided_by_workstream ON proposals (workstream_id, state_at, seq)
  WHERE state_name IN ('sent', 'rejected', 'dismissed', 'accepted');
CREATE INDEX proposals_by_target     ON proposals (bridge_id, target)
  WHERE target IS NOT NULL AND state_name IN ('pending', 'counting_down');
CREATE UNIQUE INDEX proposals_by_suggestion_key ON proposals (suggestion_key)
  WHERE suggestion_key IS NOT NULL;
CREATE INDEX proposals_by_agent      ON proposals (agent_session, kind, target)
  WHERE agent_session IS NOT NULL;
CREATE INDEX proposals_by_registration ON proposals (bridge_id, orphaned);
CREATE INDEX proposals_orphaned_waiting ON proposals (orphaned, seq)
  WHERE orphaned = 1 AND state_name IN
    ('pending', 'stale', 'deferred', 'hidden', 'counting_down', 'sending');
CREATE INDEX proposals_on_change     ON proposals (bridge_id, target)
  WHERE kind IN ('change.comment', 'change.approve') AND orphaned = 0;
CREATE INDEX pending_suggestions     ON proposals (state_name, seq)
  WHERE suggestion IS NOT NULL AND state_name = 'pending';

-- workstream_id is intentionally excluded so deleting a workstream can detach historical sent proposals.
CREATE TRIGGER proposals_never_change
BEFORE UPDATE OF id, bridge_id, kind, created_at, dev_key ON proposals
BEGIN SELECT RAISE(ABORT, 'what a proposal is never changes'); END;
CREATE TRIGGER proposals_suggestion_key_released BEFORE UPDATE OF suggestion_key ON proposals
WHEN NEW.suggestion_key IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a suggestion''s key is only ever released'); END;
CREATE TRIGGER proposals_agent_session_fixed BEFORE UPDATE OF agent_session ON proposals
BEGIN SELECT RAISE(ABORT, 'a proposal''s session never changes'); END;
CREATE TRIGGER proposals_orphaned_once BEFORE UPDATE OF orphaned ON proposals
WHEN OLD.orphaned = 1 AND NEW.orphaned IS NOT 1
BEGIN SELECT RAISE(ABORT, 'a proposal stays with its original registration'); END;
CREATE TRIGGER proposals_sender_once BEFORE UPDATE OF sender_changed ON proposals
WHEN OLD.sender_changed = 1 AND NEW.sender_changed IS NOT 1
BEGIN SELECT RAISE(ABORT, 'a proposal cannot return to its old sender'); END;
CREATE TRIGGER suggestion_decision AFTER UPDATE OF state, state_name, deferred_until,
  suggestion, suggestion_key ON proposals WHEN OLD.suggestion IS NOT NULL
BEGIN
  UPDATE proposals SET suggestion_generation = OLD.suggestion_generation + 1 WHERE seq = OLD.seq;
END;

CREATE TABLE revisions (
  proposal_id   TEXT    NOT NULL REFERENCES proposals (id),
  n             INTEGER NOT NULL CHECK (n >= 1),
  payload       TEXT    NOT NULL,
  preconditions TEXT    NOT NULL,
  payload_hash  TEXT    NOT NULL,
  packet        TEXT,
  context       TEXT,
  author        TEXT    NOT NULL,
  created_at    INTEGER NOT NULL,
  agent_key     TEXT
    CHECK (agent_key IS NULL OR length(CAST(agent_key AS BLOB)) BETWEEN 1 AND 512),
  PRIMARY KEY (proposal_id, n),
  CHECK ((packet IS NULL) = (context IS NULL)),
  CHECK (n > 1 OR packet IS NOT NULL)
) STRICT;
CREATE UNIQUE INDEX revisions_by_agent_key ON revisions (agent_key) WHERE agent_key IS NOT NULL;
CREATE TRIGGER revisions_never_change BEFORE UPDATE ON revisions
BEGIN SELECT RAISE(ABORT, 'a revision is never changed'); END;
CREATE TRIGGER revisions_stay BEFORE DELETE ON revisions
BEGIN SELECT RAISE(ABORT, 'a revision is never removed'); END;

CREATE TABLE proposal_targets (
  proposal_id    TEXT    NOT NULL,
  n              INTEGER NOT NULL,
  target         TEXT    NOT NULL,
  event_revision INTEGER NOT NULL CHECK (event_revision >= 1),
  PRIMARY KEY (proposal_id, n),
  FOREIGN KEY (proposal_id, n) REFERENCES revisions (proposal_id, n) DEFERRABLE INITIALLY DEFERRED
) STRICT, WITHOUT ROWID;
CREATE TRIGGER proposal_targets_never_change BEFORE UPDATE ON proposal_targets
BEGIN SELECT RAISE(ABORT, 'a revision keeps its target'); END;
CREATE TRIGGER proposal_targets_stay BEFORE DELETE ON proposal_targets
BEGIN SELECT RAISE(ABORT, 'a revision keeps its target'); END;
CREATE TRIGGER target_on_creation AFTER INSERT ON proposals
WHEN NEW.target IS NOT NULL
BEGIN
  INSERT INTO proposal_targets VALUES (NEW.id, NEW.revision, NEW.target,
    coalesce((SELECT revision FROM events WHERE bridge_id = NEW.bridge_id AND id = NEW.target), 1));
END;
CREATE TRIGGER target_on_revision AFTER UPDATE OF revision ON proposals
WHEN NEW.revision <> OLD.revision AND NEW.target IS NOT NULL
BEGIN
  INSERT INTO proposal_targets VALUES (NEW.id, NEW.revision, NEW.target,
    coalesce((SELECT revision FROM events WHERE bridge_id = NEW.bridge_id AND id = NEW.target), 1));
END;

CREATE TABLE proposal_dependent_refs (
  proposal_id TEXT NOT NULL REFERENCES proposals (id) ON DELETE CASCADE,
  ref         TEXT NOT NULL,
  PRIMARY KEY (proposal_id, ref)
) STRICT;
CREATE INDEX proposal_dependent_refs_by_ref ON proposal_dependent_refs (ref);

CREATE TABLE proposal_preconditions (
  proposal_id TEXT    NOT NULL,
  revision    INTEGER NOT NULL,
  bridge_id   TEXT    NOT NULL,
  name        TEXT    NOT NULL,
  about       TEXT    NOT NULL,
  value       TEXT    NOT NULL,
  is_default  INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  FOREIGN KEY (proposal_id, revision) REFERENCES revisions (proposal_id, n) ON DELETE CASCADE,
  PRIMARY KEY (proposal_id, revision, bridge_id, name)
) STRICT;

CREATE TABLE change_heads (
  bridge_id     TEXT    NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  subject       TEXT    NOT NULL,
  link_source   BLOB    NOT NULL,
  occurred_at   INTEGER NOT NULL,
  sha           TEXT,
  seen_at       INTEGER NOT NULL,
  last_other_at INTEGER,
  PRIMARY KEY (bridge_id, subject)
) STRICT;

CREATE TABLE proposal_heads (
  proposal_id TEXT    NOT NULL,
  n           INTEGER NOT NULL,
  sha         TEXT    NOT NULL,
  fetched_at  INTEGER NOT NULL,
  changed_at  INTEGER,
  found       TEXT,
  stale_at    INTEGER,
  PRIMARY KEY (proposal_id, n),
  FOREIGN KEY (proposal_id, n) REFERENCES revisions (proposal_id, n)
) STRICT;

CREATE TABLE drafts (
  proposal_id   TEXT    PRIMARY KEY REFERENCES proposals (id),
  base_revision INTEGER NOT NULL,
  payload       TEXT    NOT NULL,
  saved_at      INTEGER NOT NULL,
  FOREIGN KEY (proposal_id, base_revision) REFERENCES revisions (proposal_id, n)
) STRICT;

CREATE TABLE approvals (
  idempotency_key TEXT    PRIMARY KEY,
  proposal_id     TEXT    NOT NULL,
  revision        INTEGER NOT NULL,
  by              TEXT    NOT NULL CHECK (by IN ('you', 'countdown', 'auto')),
  at              INTEGER NOT NULL,
  deadline        INTEGER NOT NULL,
  withdrawn_at    INTEGER,
  sends_at        INTEGER,
  FOREIGN KEY (proposal_id, revision) REFERENCES revisions (proposal_id, n),
  UNIQUE (idempotency_key, proposal_id, revision)
) STRICT;
CREATE INDEX approvals_by_proposal ON approvals (proposal_id);
CREATE TRIGGER approvals_never_change
BEFORE UPDATE OF idempotency_key, proposal_id, revision, by, at, deadline ON approvals
BEGIN SELECT RAISE(ABORT, 'an approval is never changed'); END;
CREATE TRIGGER approvals_sends_at_never_changes BEFORE UPDATE OF sends_at ON approvals
BEGIN SELECT RAISE(ABORT, 'an approval is never changed'); END;
CREATE TRIGGER approvals_withdrawn_once BEFORE UPDATE OF withdrawn_at ON approvals
WHEN OLD.withdrawn_at IS NOT NULL OR NEW.withdrawn_at IS NULL
BEGIN SELECT RAISE(ABORT, 'an approval is withdrawn once'); END;
CREATE TRIGGER approvals_stay BEFORE DELETE ON approvals
BEGIN SELECT RAISE(ABORT, 'an approval is never removed'); END;
CREATE TRIGGER approvals_countdown_sends_at BEFORE INSERT ON approvals
WHEN NEW.by = 'countdown' AND NEW.sends_at IS NULL
  OR NEW.by = 'auto' AND NEW.sends_at IS NOT NULL
  OR NEW.sends_at IS NOT NULL AND NEW.deadline < NEW.sends_at
BEGIN SELECT RAISE(ABORT, 'a countdown''s approval sends at its sends_at, before its deadline'); END;
CREATE TRIGGER approvals_require_registration BEFORE INSERT ON approvals
WHEN (SELECT orphaned FROM proposals WHERE id = NEW.proposal_id) = 1
BEGIN SELECT RAISE(ABORT, 'an orphaned proposal cannot be approved'); END;

CREATE TABLE countdowns (
  idempotency_key TEXT    PRIMARY KEY REFERENCES approvals (idempotency_key),
  proposal_id     TEXT    NOT NULL UNIQUE REFERENCES proposals (id),
  sends_at        INTEGER NOT NULL
) STRICT;
CREATE INDEX countdowns_by_time ON countdowns (sends_at);
CREATE TRIGGER countdowns_are_their_approvals BEFORE INSERT ON countdowns
WHEN NOT EXISTS (SELECT 1 FROM approvals WHERE idempotency_key = NEW.idempotency_key
                   AND proposal_id = NEW.proposal_id AND sends_at = NEW.sends_at
                   AND withdrawn_at IS NULL)
BEGIN SELECT RAISE(ABORT, 'a countdown is its approval''s, unwithdrawn'); END;
CREATE TRIGGER countdowns_never_change BEFORE UPDATE ON countdowns
BEGIN SELECT RAISE(ABORT, 'a countdown is never changed'); END;

CREATE TABLE actions (
  idempotency_key TEXT    PRIMARY KEY,
  proposal_id     TEXT    NOT NULL,
  revision        INTEGER NOT NULL,
  bridge_id       TEXT    NOT NULL,
  body            BLOB    NOT NULL,
  state           TEXT    NOT NULL,
  reserved_at     INTEGER NOT NULL,
  call            INTEGER NOT NULL DEFAULT 0,
  calling         TEXT    CHECK (calling IN ('post', 'get', 'resume', 'deadline', 'check')),
  wake_at         INTEGER,
  wake_for        TEXT    CHECK (wake_for IN ('send', 'get', 'deadline')),
  misses          INTEGER NOT NULL DEFAULT 0,
  heard_at        INTEGER,
  outcome         TEXT,
  outcomes        INTEGER NOT NULL DEFAULT 0,
  unknown_by      TEXT    CHECK (unknown_by IN ('bridge', 'daemon')),
  settled_at      INTEGER,
  finding         TEXT,
  answered        INTEGER CHECK (answered IN (0, 1)),
  answered_at     INTEGER,
  asks            INTEGER NOT NULL DEFAULT 0,
  last_ask_at     INTEGER,
  receipt_ref     TEXT,
  acked_at        INTEGER,
  orphaned_at     INTEGER,
  local           INTEGER NOT NULL DEFAULT 0 CHECK (local IN (0, 1)),
  FOREIGN KEY (idempotency_key, proposal_id, revision)
    REFERENCES approvals (idempotency_key, proposal_id, revision)
) STRICT;
CREATE INDEX actions_by_proposal ON actions (proposal_id);
CREATE INDEX actions_by_receipt  ON actions (bridge_id, receipt_ref) WHERE receipt_ref IS NOT NULL;
CREATE INDEX actions_waking      ON actions (wake_at) WHERE wake_at IS NOT NULL;
CREATE INDEX actions_by_state    ON actions (state, bridge_id);
CREATE INDEX actions_by_bridge   ON actions (bridge_id, reserved_at, idempotency_key);

CREATE TRIGGER approvals_sent_never_withdrawn BEFORE UPDATE OF withdrawn_at ON approvals
WHEN EXISTS (SELECT 1 FROM actions WHERE idempotency_key = NEW.idempotency_key)
BEGIN SELECT RAISE(ABORT, 'an approval with an action is never withdrawn'); END;
CREATE TRIGGER actions_body_never_changes
BEFORE UPDATE OF idempotency_key, proposal_id, revision, bridge_id, body, reserved_at ON actions
BEGIN SELECT RAISE(ABORT, 'a reserved action is never changed'); END;
CREATE TRIGGER actions_go_to_their_proposals_bridge BEFORE INSERT ON actions
WHEN NEW.bridge_id IS NOT (SELECT bridge_id FROM proposals WHERE id = NEW.proposal_id)
BEGIN SELECT RAISE(ABORT, 'an action never goes to another bridge than its proposal''s'); END;
CREATE TRIGGER actions_stay BEFORE DELETE ON actions
BEGIN SELECT RAISE(ABORT, 'a reserved action is never removed'); END;
CREATE TRIGGER actions_never_withdrawn BEFORE INSERT ON actions
WHEN (SELECT withdrawn_at FROM approvals WHERE idempotency_key = NEW.idempotency_key) IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a withdrawn approval never sends'); END;
CREATE TRIGGER actions_never_early BEFORE INSERT ON actions
WHEN EXISTS (SELECT 1 FROM countdowns WHERE idempotency_key = NEW.idempotency_key)
  OR NEW.reserved_at < (SELECT sends_at FROM approvals WHERE idempotency_key = NEW.idempotency_key)
BEGIN SELECT RAISE(ABORT, 'a countdown never sends before it ends'); END;
CREATE TRIGGER actions_state_known BEFORE UPDATE OF state ON actions
WHEN NEW.state NOT IN ('reserved', 'sent', 'accepted', 'succeeded', 'failed', 'rejected',
                       'unknown', 'expired', 'not_sent')
BEGIN SELECT RAISE(ABORT, 'no such action state'); END;
CREATE TRIGGER actions_state_known_at_first BEFORE INSERT ON actions
WHEN NEW.state IS NOT 'reserved'
BEGIN SELECT RAISE(ABORT, 'an action begins reserved'); END;
CREATE TRIGGER actions_never_reserved_again BEFORE UPDATE OF state ON actions
WHEN NEW.state = 'reserved' AND OLD.state IS NOT 'reserved'
BEGIN SELECT RAISE(ABORT, 'an action is reserved once'); END;
CREATE TRIGGER actions_final_stays BEFORE UPDATE OF state ON actions
WHEN OLD.state IN ('succeeded', 'failed', 'rejected') AND NEW.state IS NOT OLD.state
BEGIN SELECT RAISE(ABORT, 'a bridge''s final outcome is final'); END;
CREATE TRIGGER actions_unsent_stays_unsent BEFORE UPDATE OF state ON actions
WHEN OLD.state IN ('expired', 'not_sent') AND NEW.state IS NOT OLD.state
  AND (NEW.state NOT IN ('succeeded', 'unknown')
       OR NOT EXISTS (SELECT 1 FROM action_calls c
                      WHERE c.idempotency_key = NEW.idempotency_key AND c.call = 'post'
                        AND c.answer IS NOT 'not_delivered'))
BEGIN SELECT RAISE(ABORT, 'an action that never reached the bridge never happened'); END;
CREATE TRIGGER actions_acked_stays BEFORE UPDATE OF acked_at ON actions
WHEN OLD.acked_at IS NOT NULL AND NEW.acked_at IS NOT OLD.acked_at
BEGIN SELECT RAISE(ABORT, 'a key the bridge acknowledged stays acknowledged'); END;
CREATE TRIGGER actions_acked_happened BEFORE UPDATE OF state, acked_at ON actions
WHEN NEW.acked_at IS NOT NULL AND NEW.state IN ('expired', 'not_sent')
BEGIN SELECT RAISE(ABORT, 'a key the bridge acknowledged never expires unsent'); END;
CREATE TRIGGER actions_outcome_once BEFORE UPDATE OF outcome ON actions
WHEN OLD.outcome IS NOT NULL AND NEW.outcome IS NOT OLD.outcome
  AND (NEW.outcome IS NULL OR OLD.outcomes >= 2
       OR json_extract(OLD.outcome, '$.status') IS NOT 'unknown'
       OR json_extract(NEW.outcome, '$.status') NOT IN ('succeeded', 'failed'))
BEGIN SELECT RAISE(ABORT, 'an outcome changes only from unknown, once'); END;
CREATE TRIGGER actions_outcome_is_its_own BEFORE UPDATE OF outcome ON actions
WHEN NEW.outcome IS NOT NULL
  AND json_extract(NEW.outcome, '$.idempotency_key') IS NOT NEW.idempotency_key
BEGIN SELECT RAISE(ABORT, 'an outcome is its own key''s'); END;
CREATE TRIGGER actions_orphaned_once BEFORE UPDATE OF orphaned_at ON actions
WHEN OLD.orphaned_at IS NOT NULL AND NEW.orphaned_at IS NOT OLD.orphaned_at
BEGIN SELECT RAISE(ABORT, 'an action''s orphaning is never undone'); END;
CREATE TRIGGER actions_require_registration BEFORE INSERT ON actions
WHEN (SELECT orphaned FROM proposals WHERE id = NEW.proposal_id) = 1
BEGIN SELECT RAISE(ABORT, 'an orphaned proposal cannot be sent'); END;
CREATE TRIGGER actions_local BEFORE INSERT ON actions
WHEN NEW.local IS NOT ((SELECT kind FROM proposals WHERE id = NEW.proposal_id) = 'git.push')
BEGIN SELECT RAISE(ABORT, 'only git.push is a local action'); END;
CREATE TRIGGER actions_local_fixed BEFORE UPDATE OF local ON actions
BEGIN SELECT RAISE(ABORT, 'a reserved action is never changed'); END;

CREATE TABLE action_calls (
  idempotency_key TEXT    NOT NULL REFERENCES actions (idempotency_key),
  n               INTEGER NOT NULL,
  call            TEXT    NOT NULL CHECK (call IN ('post', 'get')),
  why             TEXT    NOT NULL CHECK (why IN ('send', 'retry', 'resume', 'deadline')),
  at              INTEGER NOT NULL,
  answer          TEXT    CHECK (answer IN ('accepted', 'pending', 'final', 'refused', 'conflict',
                                            'not_found', 'no_answer', 'not_delivered')),
  answered_at     INTEGER,
  PRIMARY KEY (idempotency_key, n)
) STRICT;
CREATE TRIGGER action_calls_post_in_time BEFORE INSERT ON action_calls
WHEN NEW.call = 'post'
  AND NEW.at >= (SELECT deadline FROM approvals WHERE idempotency_key = NEW.idempotency_key)
BEGIN SELECT RAISE(ABORT, 'no Post at or after the deadline'); END;
CREATE TRIGGER action_calls_post_unsettled BEFORE INSERT ON action_calls
WHEN NEW.call = 'post'
  AND (SELECT state FROM actions WHERE idempotency_key = NEW.idempotency_key)
      NOT IN ('reserved', 'sent', 'accepted')
BEGIN SELECT RAISE(ABORT, 'no Post for an action settled'); END;
CREATE TRIGGER action_calls_post_unacked BEFORE INSERT ON action_calls
WHEN NEW.call = 'post'
  AND (SELECT acked_at FROM actions WHERE idempotency_key = NEW.idempotency_key) IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a key the bridge acknowledged is never sent again'); END;
CREATE TRIGGER action_calls_five_posts BEFORE INSERT ON action_calls
WHEN NEW.call = 'post'
  AND (SELECT count(*) FROM action_calls
       WHERE idempotency_key = NEW.idempotency_key AND call = 'post'
         AND answer IS NOT 'not_delivered') >= 5
BEGIN SELECT RAISE(ABORT, 'at most five Posts may reach the bridge'); END;
CREATE TRIGGER action_calls_bounded BEFORE INSERT ON action_calls
WHEN (SELECT count(*) FROM action_calls WHERE idempotency_key = NEW.idempotency_key) >= 64
BEGIN SELECT RAISE(ABORT, 'at most 64 calls for an action'); END;
CREATE TRIGGER action_calls_never_change
BEFORE UPDATE OF idempotency_key, n, call, why, at ON action_calls
BEGIN SELECT RAISE(ABORT, 'a call is never changed'); END;
CREATE TRIGGER action_calls_answered_once BEFORE UPDATE OF answer, answered_at ON action_calls
WHEN OLD.answer IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a call is answered once'); END;
CREATE TRIGGER action_calls_stay BEFORE DELETE ON action_calls
BEGIN SELECT RAISE(ABORT, 'a call is never removed'); END;

CREATE TABLE action_results (
  event           INTEGER NOT NULL REFERENCES events (rowid),
  idempotency_key TEXT    NOT NULL REFERENCES actions (idempotency_key),
  PRIMARY KEY (event, idempotency_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX action_results_by_action ON action_results (idempotency_key, event);
CREATE TRIGGER action_results_never_change BEFORE UPDATE ON action_results
BEGIN SELECT RAISE(ABORT, 'an action''s result is never changed'); END;
CREATE TRIGGER action_results_stay BEFORE DELETE ON action_results
BEGIN SELECT RAISE(ABORT, 'an action''s result is never removed'); END;

CREATE TABLE feedback (
  seq           INTEGER PRIMARY KEY,
  proposal_id   TEXT    NOT NULL REFERENCES proposals (id),
  at            INTEGER NOT NULL,
  not_like_this INTEGER NOT NULL CHECK (not_like_this IN (0, 1)),
  text          TEXT
) STRICT;
CREATE INDEX feedback_by_proposal ON feedback (proposal_id);

-- ---------------------------------------------------------------------------------------------
-- Local git.push (decoupled from Coder; at-most-once local_calls preserved verbatim)

CREATE TABLE pushes (
  proposal_id   TEXT    PRIMARY KEY REFERENCES proposals (id) ON DELETE CASCADE,
  workstream_id TEXT    REFERENCES workstreams (id) ON DELETE SET NULL,
  folder        TEXT    NOT NULL,
  remote        TEXT    NOT NULL,
  branch        TEXT    NOT NULL,
  base          TEXT,
  new           TEXT    NOT NULL,
  stale_at      INTEGER,
  stale_why     TEXT,
  CHECK ((stale_at IS NULL) = (stale_why IS NULL))
) STRICT;
CREATE INDEX pushes_by_workstream ON pushes (workstream_id) WHERE stale_at IS NULL;
CREATE TRIGGER pushes_of_git_push BEFORE INSERT ON pushes
WHEN NOT EXISTS (SELECT 1 FROM proposals WHERE id = NEW.proposal_id AND kind = 'git.push')
BEGIN SELECT RAISE(ABORT, 'a push is its own git.push proposal'); END;
CREATE TRIGGER pushes_fixed BEFORE UPDATE ON pushes
WHEN (OLD.stale_at IS NOT NULL AND (NEW.stale_at IS NOT OLD.stale_at OR NEW.stale_why IS NOT OLD.stale_why))
  OR NEW.proposal_id IS NOT OLD.proposal_id
  OR NEW.folder IS NOT OLD.folder
  OR NEW.remote IS NOT OLD.remote
  OR NEW.branch IS NOT OLD.branch
  OR NEW.base IS NOT OLD.base
  OR NEW.new IS NOT OLD.new
BEGIN SELECT RAISE(ABORT, 'a push is what it was drafted as'); END;

CREATE TABLE local_calls (
  idempotency_key TEXT    PRIMARY KEY REFERENCES actions (idempotency_key),
  n               INTEGER NOT NULL DEFAULT 0 CHECK (n >= 0),
  calling         TEXT    CHECK (calling IN ('push', 'remote_ref')),
  wake_at         INTEGER,
  misses          INTEGER NOT NULL DEFAULT 0,
  reads           INTEGER NOT NULL DEFAULT 0,
  pushed_at       INTEGER,
  answer          TEXT    CHECK (answer IN ('pushed', 'stale_lease', 'refused', 'lost', 'not_run')),
  found           TEXT,
  text            TEXT,
  CHECK (calling IS NOT 'push' OR pushed_at IS NOT NULL)
) STRICT;
CREATE INDEX local_wakes ON local_calls (wake_at) WHERE wake_at IS NOT NULL AND calling IS NULL;
CREATE TRIGGER local_pushed_once BEFORE UPDATE OF pushed_at ON local_calls
WHEN OLD.pushed_at IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'an approval is pushed once'); END;
CREATE TRIGGER local_answered_once BEFORE UPDATE OF answer ON local_calls
WHEN OLD.answer IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a push is answered once'); END;
CREATE TRIGGER local_push_is_local BEFORE INSERT ON local_calls
WHEN NEW.pushed_at IS NOT NULL
 AND NOT EXISTS (SELECT 1 FROM actions WHERE idempotency_key = NEW.idempotency_key AND local = 1)
BEGIN SELECT RAISE(ABORT, 'only git.push pushes'); END;
CREATE TRIGGER local_push_kept_local BEFORE UPDATE OF pushed_at ON local_calls
WHEN NOT EXISTS (SELECT 1 FROM actions WHERE idempotency_key = NEW.idempotency_key AND local = 1)
BEGIN SELECT RAISE(ABORT, 'only git.push pushes'); END;
CREATE TRIGGER local_calls_stay BEFORE DELETE ON local_calls
BEGIN SELECT RAISE(ABORT, 'a local call is kept'); END;

-- ---------------------------------------------------------------------------------------------
-- Watches

CREATE TABLE watches (
  id            TEXT    PRIMARY KEY,
  workstream_id TEXT    REFERENCES workstreams (id) ON DELETE CASCADE,
  proposal_id   TEXT    REFERENCES proposals (id),
  subject       TEXT    NOT NULL,
  watch         TEXT    NOT NULL,
  created_at    INTEGER NOT NULL,
  expires_at    INTEGER NOT NULL CHECK (expires_at > created_at),
  ended         TEXT    CHECK (ended IN ('fired', 'expired', 'withdrawn')),
  ended_at      INTEGER,
  fired_event   INTEGER REFERENCES events (rowid),
  newest_at     INTEGER,
  CHECK (workstream_id IS NOT NULL OR proposal_id IS NOT NULL),
  CHECK ((ended IS NULL) = (ended_at IS NULL)),
  CHECK ((ended IS 'fired') = (fired_event IS NOT NULL))
) STRICT;
CREATE INDEX watches_live_by_subject    ON watches (subject) WHERE ended IS NULL;
CREATE INDEX watches_live_by_expiry     ON watches (expires_at) WHERE ended IS NULL;
CREATE INDEX watches_live_by_workstream ON watches (workstream_id, created_at, id)
  WHERE ended IS NULL;
CREATE UNIQUE INDEX watches_live_by_proposal ON watches (proposal_id)
  WHERE ended IS NULL AND proposal_id IS NOT NULL;
CREATE TRIGGER watches_never_change
BEFORE UPDATE OF id, proposal_id, subject, watch, created_at, expires_at, newest_at
ON watches
BEGIN SELECT RAISE(ABORT, 'a watch is never changed'); END;
CREATE TRIGGER watches_end_once BEFORE UPDATE OF ended, ended_at, fired_event ON watches
WHEN OLD.ended IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a watch ends once'); END;

-- ---------------------------------------------------------------------------------------------
-- Autonomy

CREATE TABLE autonomy_levels (
  bridge_id TEXT    NOT NULL,
  kind      TEXT    NOT NULL,
  level     TEXT    NOT NULL CHECK (level IN ('ask', 'countdown', 'auto', 'never')),
  seconds   INTEGER,
  confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind),
  CHECK ((level = 'countdown') = (seconds IS NOT NULL)),
  CHECK (seconds IS NULL OR seconds BETWEEN 1 AND 3600),
  CHECK (level <> 'auto' OR confirmed = 1)
) STRICT;

CREATE TABLE autonomy_overrides (
  bridge_id TEXT    NOT NULL,
  kind      TEXT    NOT NULL,
  scope     TEXT    NOT NULL,
  level     TEXT    NOT NULL CHECK (level IN ('ask', 'countdown', 'auto', 'never')),
  seconds   INTEGER,
  confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind, scope),
  CHECK ((level = 'countdown') = (seconds IS NOT NULL)),
  CHECK (seconds IS NULL OR seconds BETWEEN 1 AND 3600),
  CHECK (level <> 'auto' OR confirmed = 1)
) STRICT;

CREATE TABLE autonomy_request_levels (
  bridge_id TEXT    NOT NULL,
  kind      TEXT    NOT NULL,
  level     TEXT    NOT NULL CHECK (level IN ('auto', 'ask', 'never')),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind)
) STRICT;

CREATE TABLE target_scopes (
  bridge_id TEXT    NOT NULL,
  ref       TEXT    NOT NULL,
  role      TEXT    NOT NULL CHECK (role IN ('id', 'subject', 'place')),
  scope     TEXT    NOT NULL,
  proven    INTEGER NOT NULL DEFAULT 0 CHECK (proven IN (0, 1)),
  PRIMARY KEY (bridge_id, ref, role, scope)
) STRICT, WITHOUT ROWID;
CREATE INDEX proven_targets ON target_scopes (bridge_id, ref, role) WHERE proven = 1;

CREATE TABLE autonomy_revision (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  prefix    BLOB    NOT NULL CHECK (length(prefix) = 16),
  counter   INTEGER NOT NULL CHECK (counter >= 0)
);
INSERT INTO autonomy_revision VALUES (1, randomblob(16), 0);
CREATE TRIGGER rotate_autonomy AFTER UPDATE OF counter ON autonomy_revision
WHEN NEW.counter >= 9223372036854775807
BEGIN UPDATE autonomy_revision SET prefix = randomblob(16), counter = 0; END;

CREATE TRIGGER autonomy_hello_added AFTER INSERT ON hellos
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_hello_removed AFTER DELETE ON hellos
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_hello_changed AFTER UPDATE OF hello ON hellos
WHEN OLD.hello <> NEW.hello AND (
  json_extract(OLD.hello, '$.protocol', '$.bridge', '$.base_url', '$.system',
               '$.account', '$.action_kinds', '$.scopes') IS NOT
  json_extract(NEW.hello, '$.protocol', '$.bridge', '$.base_url', '$.system',
               '$.account', '$.action_kinds', '$.scopes')
  OR json_extract(OLD.hello, '$.request_kinds') IS NOT
     json_extract(NEW.hello, '$.request_kinds'))
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;

CREATE TRIGGER autonomy_level_added AFTER INSERT ON autonomy_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_level_changed AFTER UPDATE ON autonomy_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_level_removed AFTER DELETE ON autonomy_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_override_added AFTER INSERT ON autonomy_overrides
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_override_changed AFTER UPDATE ON autonomy_overrides
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_override_removed AFTER DELETE ON autonomy_overrides
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_request_level_added AFTER INSERT ON autonomy_request_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_request_level_changed AFTER UPDATE ON autonomy_request_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_request_level_removed AFTER DELETE ON autonomy_request_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;

-- ---------------------------------------------------------------------------------------------
-- Rules, memories, finding dismissals

CREATE TABLE rules (
  seq        INTEGER PRIMARY KEY,
  id         TEXT    NOT NULL UNIQUE,
  version    INTEGER NOT NULL,
  name       TEXT    NOT NULL,
  does       TEXT    NOT NULL CHECK (json_valid(does) AND json_type(does, '$.does') IS 'text'),
  origin     TEXT    NOT NULL CHECK (json_valid(origin) AND json_type(origin, '$.origin') IS 'text'),
  enabled    INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  removed    INTEGER NOT NULL CHECK (removed IN (0, 1)),
  applied    INTEGER NOT NULL DEFAULT 0 CHECK (applied BETWEEN 0 AND 4294967295),
  change     TEXT    NOT NULL CHECK (json_valid(change)
    AND json_extract(change, '$.change') IN
      ('added', 'edited', 'enabled', 'disabled', 'removed', 'undone', 'accepted')
    AND (json_extract(change, '$.change') IS 'undone') IS (json_type(change, '$.to') IS NOT NULL)
    AND (json_type(change, '$.to') IS NULL OR (json_type(change, '$.to') IS 'integer'
      AND json_extract(change, '$.to') BETWEEN 1 AND version - 1))
    AND (json_extract(change, '$.change') IS 'accepted')
      IS (json_type(change, '$.proposal') IS NOT NULL)
    AND (json_type(change, '$.proposal') IS NULL OR json_type(change, '$.proposal') IS 'text')),
  updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE rule_versions (
  rule    INTEGER NOT NULL REFERENCES rules (seq),
  version INTEGER NOT NULL,
  name    TEXT    NOT NULL,
  does    TEXT    NOT NULL,
  enabled INTEGER NOT NULL,
  removed INTEGER NOT NULL,
  change  TEXT    NOT NULL,
  at      INTEGER NOT NULL,
  PRIMARY KEY (rule, version)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER rules_first BEFORE INSERT ON rules
WHEN NEW.version IS NOT 1 OR NEW.removed IS NOT 0
 OR json_extract(NEW.change, '$.change') NOT IN ('added', 'accepted')
BEGIN SELECT RAISE(ABORT, 'a rule starts at its first version'); END;
CREATE TRIGGER rules_fixed BEFORE UPDATE OF seq, id, origin ON rules
WHEN NEW.seq IS NOT OLD.seq OR NEW.id IS NOT OLD.id OR NEW.origin IS NOT OLD.origin
BEGIN SELECT RAISE(ABORT, 'a rule is the one it was'); END;
CREATE TRIGGER rules_version BEFORE UPDATE ON rules
WHEN (NEW.version IS NOT OLD.version AND NEW.version IS NOT OLD.version + 1)
  OR (NEW.version IS OLD.version AND (NEW.name IS NOT OLD.name OR NEW.does IS NOT OLD.does
    OR NEW.enabled IS NOT OLD.enabled OR NEW.removed IS NOT OLD.removed
    OR NEW.change IS NOT OLD.change OR NEW.updated_at IS NOT OLD.updated_at))
  OR (NEW.version IS NOT OLD.version
    AND json_extract(NEW.change, '$.change') IN ('added', 'accepted'))
BEGIN SELECT RAISE(ABORT, 'a rule changes by its next version'); END;
CREATE TRIGGER rules_applied BEFORE UPDATE OF applied ON rules
WHEN NEW.applied < OLD.applied
BEGIN SELECT RAISE(ABORT, 'applied never goes down'); END;
CREATE TRIGGER rules_stay BEFORE DELETE ON rules
BEGIN SELECT RAISE(ABORT, 'a rule is removed, never deleted'); END;
CREATE TRIGGER rules_room BEFORE INSERT ON rules
WHEN (SELECT count(*) FROM rules WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT, 'no room for this rule'); END;
CREATE TRIGGER rules_room_back BEFORE UPDATE OF removed ON rules
WHEN OLD.removed IS 1 AND NEW.removed IS 0
 AND (SELECT count(*) FROM rules WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT, 'no room for this rule'); END;
CREATE TRIGGER rules_versioned_first AFTER INSERT ON rules
BEGIN
  INSERT INTO rule_versions (rule, version, name, does, enabled, removed, change, at)
  VALUES (NEW.seq, NEW.version, NEW.name, NEW.does, NEW.enabled, NEW.removed, NEW.change,
    NEW.updated_at);
END;
CREATE TRIGGER rules_versioned AFTER UPDATE OF version ON rules
WHEN NEW.version IS NOT OLD.version
BEGIN
  INSERT INTO rule_versions (rule, version, name, does, enabled, removed, change, at)
  VALUES (NEW.seq, NEW.version, NEW.name, NEW.does, NEW.enabled, NEW.removed, NEW.change,
    NEW.updated_at);
END;
CREATE TRIGGER rule_versions_fixed BEFORE UPDATE ON rule_versions
BEGIN SELECT RAISE(ABORT, 'a version is what it was'); END;
CREATE TRIGGER rule_versions_stay BEFORE DELETE ON rule_versions
BEGIN SELECT RAISE(ABORT, 'a version is what it was'); END;

CREATE TABLE agent_rule_hides (
  run_seq INTEGER NOT NULL REFERENCES agent_runs (seq),
  rule    INTEGER NOT NULL REFERENCES rules (seq),
  hidden  INTEGER NOT NULL CHECK (hidden BETWEEN 1 AND 4294967295),
  PRIMARY KEY (run_seq, rule)
) STRICT, WITHOUT ROWID;

CREATE TABLE memories (
  seq        INTEGER PRIMARY KEY,
  id         TEXT    NOT NULL UNIQUE,
  version    INTEGER NOT NULL,
  text       TEXT    NOT NULL,
  origin     TEXT    NOT NULL CHECK (json_valid(origin) AND json_type(origin, '$.origin') IS 'text'),
  removed    INTEGER NOT NULL CHECK (removed IN (0, 1)),
  change     TEXT    NOT NULL CHECK (json_valid(change)
    AND json_extract(change, '$.change') IN ('added', 'edited', 'removed', 'undone')
    AND (json_extract(change, '$.change') IS 'undone') IS (json_type(change, '$.to') IS NOT NULL)
    AND (json_type(change, '$.to') IS NULL OR (json_type(change, '$.to') IS 'integer'
      AND json_extract(change, '$.to') BETWEEN 1 AND version - 1))
    AND json_type(change, '$.proposal') IS NULL),
  updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE memory_versions (
  memory  INTEGER NOT NULL REFERENCES memories (seq),
  version INTEGER NOT NULL,
  text    TEXT    NOT NULL,
  removed INTEGER NOT NULL,
  change  TEXT    NOT NULL,
  at      INTEGER NOT NULL,
  PRIMARY KEY (memory, version)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER memories_first BEFORE INSERT ON memories
WHEN NEW.version IS NOT 1 OR NEW.removed IS NOT 0
 OR json_extract(NEW.change, '$.change') IS NOT 'added'
BEGIN SELECT RAISE(ABORT, 'a memory starts at its first version'); END;
CREATE TRIGGER memories_fixed BEFORE UPDATE OF seq, id, origin ON memories
WHEN NEW.seq IS NOT OLD.seq OR NEW.id IS NOT OLD.id OR NEW.origin IS NOT OLD.origin
BEGIN SELECT RAISE(ABORT, 'a memory is the one it was'); END;
CREATE TRIGGER memories_version BEFORE UPDATE ON memories
WHEN NEW.version IS NOT OLD.version + 1
 OR json_extract(NEW.change, '$.change') IS 'added'
BEGIN SELECT RAISE(ABORT, 'a memory changes by its next version'); END;
CREATE TRIGGER memories_stay BEFORE DELETE ON memories
BEGIN SELECT RAISE(ABORT, 'a memory is removed, never deleted'); END;
CREATE TRIGGER memories_room BEFORE INSERT ON memories
WHEN (SELECT count(*) FROM memories WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT, 'no room for this memory'); END;
CREATE TRIGGER memories_room_back BEFORE UPDATE OF removed ON memories
WHEN OLD.removed IS 1 AND NEW.removed IS 0
 AND (SELECT count(*) FROM memories WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT, 'no room for this memory'); END;
CREATE TRIGGER memories_versioned_first AFTER INSERT ON memories
BEGIN
  INSERT INTO memory_versions (memory, version, text, removed, change, at)
  VALUES (NEW.seq, NEW.version, NEW.text, NEW.removed, NEW.change, NEW.updated_at);
END;
CREATE TRIGGER memories_versioned AFTER UPDATE ON memories
BEGIN
  INSERT INTO memory_versions (memory, version, text, removed, change, at)
  VALUES (NEW.seq, NEW.version, NEW.text, NEW.removed, NEW.change, NEW.updated_at);
END;
CREATE TRIGGER memory_versions_fixed BEFORE UPDATE ON memory_versions
BEGIN SELECT RAISE(ABORT, 'a version is what it was'); END;
CREATE TRIGGER memory_versions_stay BEFORE DELETE ON memory_versions
BEGIN SELECT RAISE(ABORT, 'a version is what it was'); END;

CREATE TABLE finding_dismissals (
  proposal_id TEXT    PRIMARY KEY REFERENCES proposals (id),
  bridge_id   TEXT    NOT NULL,
  kind        TEXT    NOT NULL,
  finding     TEXT    NOT NULL CHECK (finding IN ('performance', 'tests', 'docs', 'naming', 'formatting', 'style')),
  at          INTEGER NOT NULL
) STRICT;
CREATE INDEX finding_dismissals_by_key ON finding_dismissals (bridge_id, kind, finding, at);
CREATE INDEX finding_dismissals_by_at  ON finding_dismissals (at);

-- ---------------------------------------------------------------------------------------------
-- Workstream-scoped Activity

CREATE TABLE activity (
  seq             INTEGER PRIMARY KEY,
  id              TEXT    NOT NULL UNIQUE,
  at              INTEGER NOT NULL,
  workstream_id   TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  type            TEXT    NOT NULL CHECK (type IN ('action', 'disposition', 'event', 'rule', 'subagent', 'workstream_change')),
  proposal_id     TEXT    REFERENCES proposals (id),
  idempotency_key TEXT    REFERENCES approvals (idempotency_key),
  bridge_id       TEXT,
  event_id        TEXT,
  session_id      TEXT    REFERENCES agent_sessions (id),
  summary         TEXT,
  rule            INTEGER REFERENCES rules (seq),
  hidden          INTEGER CHECK (hidden IS NULL OR hidden BETWEEN 0 AND 4294967295),
  held            INTEGER CHECK (held IS NULL OR held BETWEEN 0 AND 4294967295),
  shown           INTEGER CHECK (shown IS NULL OR shown BETWEEN 0 AND 4294967295),
  CHECK (type NOT IN ('action', 'disposition') OR proposal_id IS NOT NULL),
  CHECK ((type = 'action') = (idempotency_key IS NOT NULL)),
  CHECK ((type = 'rule') = (rule IS NOT NULL)),
  CHECK ((type = 'rule') = (hidden IS NOT NULL)),
  CHECK ((type = 'rule') = (held IS NOT NULL)),
  CHECK ((type = 'rule') = (shown IS NOT NULL)),
  CHECK (type <> 'rule' OR (proposal_id IS NULL AND hidden + held + shown > 0)),
  CHECK (type <> 'subagent' OR session_id IS NOT NULL),
  CHECK (type <> 'workstream_change' OR summary IS NOT NULL)
) STRICT;
CREATE INDEX activity_by_workstream ON activity (workstream_id, seq DESC);
CREATE INDEX activity_by_proposal   ON activity (proposal_id) WHERE proposal_id IS NOT NULL;
CREATE TRIGGER activity_never_changes
BEFORE UPDATE OF seq, id, at, workstream_id, type, proposal_id, idempotency_key,
  bridge_id, event_id, session_id, summary, rule, hidden, held, shown ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;

-- ---------------------------------------------------------------------------------------------
-- Workstream-scoped Pins

CREATE TABLE pins (
  seq           INTEGER PRIMARY KEY,
  id            TEXT    NOT NULL UNIQUE,
  kind          TEXT    NOT NULL,
  session       TEXT    REFERENCES agent_sessions (id),
  key           TEXT,
  by            TEXT    CHECK (by IS NULL OR json_valid(by)),
  title         TEXT    NOT NULL,
  workstream_id TEXT    REFERENCES workstreams (id) ON DELETE CASCADE,
  workstream    TEXT,
  bridge_id     TEXT,
  wide          INTEGER NOT NULL CHECK (wide IN (0, 1)),
  version       INTEGER NOT NULL CHECK (version BETWEEN 1 AND 4294967295),
  updated_at    INTEGER NOT NULL,
  until         INTEGER,
  blocks        TEXT    NOT NULL CHECK (json_valid(blocks) AND length(CAST(blocks AS BLOB)) <= 65536),
  ticked        TEXT    NOT NULL DEFAULT '[]' CHECK (json_valid(ticked)),
  gone          TEXT    CHECK (gone IN ('unpinned', 'expired', 'evicted')),
  gone_at       INTEGER,
  CHECK ((gone IS NULL) = (gone_at IS NULL)),
  CHECK ((kind IS 'agent') = (session IS NOT NULL)),
  CHECK ((session IS NULL) = (key IS NULL)),
  CHECK ((session IS NULL) = (by IS NOT NULL)),
  CHECK ((workstream_id IS NULL) = (workstream IS NULL)),
  UNIQUE (session, key)
) STRICT;
CREATE INDEX pins_shown      ON pins (seq) WHERE gone IS NULL;
CREATE INDEX pins_until      ON pins (until) WHERE gone IS NULL AND until IS NOT NULL;
CREATE INDEX pins_of_session ON pins (session) WHERE gone IS NULL;
CREATE INDEX pins_workstream ON pins (workstream_id) WHERE gone IS NULL AND workstream_id IS NOT NULL;
CREATE TRIGGER pins_fixed BEFORE UPDATE OF seq, id, kind, session, key, by ON pins
BEGIN SELECT RAISE(ABORT, 'a pin is what it was made as'); END;
CREATE TRIGGER pins_version BEFORE UPDATE ON pins
WHEN NEW.version < OLD.version OR NEW.version > OLD.version + 1
 OR (NEW.version IS OLD.version AND NEW.gone IS NULL AND (NEW.title IS NOT OLD.title
  OR NEW.workstream_id IS NOT OLD.workstream_id OR NEW.workstream IS NOT OLD.workstream
  OR NEW.bridge_id IS NOT OLD.bridge_id OR NEW.wide IS NOT OLD.wide
  OR NEW.until IS NOT OLD.until OR NEW.blocks IS NOT OLD.blocks
  OR NEW.ticked IS NOT OLD.ticked OR NEW.updated_at IS NOT OLD.updated_at))
BEGIN SELECT RAISE(ABORT, 'a pin changes only by its next version'); END;
CREATE TRIGGER pins_gone BEFORE UPDATE ON pins
WHEN OLD.gone IS NOT NULL AND (OLD.gone IS 'unpinned' OR NEW.gone IS NOT NULL
 OR NEW.version IS NOT OLD.version + 1)
BEGIN SELECT RAISE(ABORT, 'a pin that left comes back only by a set, unless you unpinned it'); END;
CREATE TRIGGER pins_owner_ended BEFORE UPDATE OF version ON pins
WHEN NEW.version IS NOT OLD.version
 AND EXISTS (SELECT 1 FROM agent_sessions WHERE id = OLD.session AND ended_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'its owner has ended'); END;
CREATE TRIGGER pins_owner_ended_new BEFORE INSERT ON pins
WHEN EXISTS (SELECT 1 FROM agent_sessions WHERE id = NEW.session AND ended_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'its owner has ended'); END;
CREATE TRIGGER pins_room BEFORE INSERT ON pins
WHEN NEW.gone IS NULL AND (
 (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session = NEW.session AND gone IS NULL) >= 4)
 OR (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session IS NOT NULL AND gone IS NULL) >= 28)
 OR (SELECT count(*) FROM pins WHERE gone IS NULL) >= 32)
BEGIN SELECT RAISE(ABORT, 'no room for this pin'); END;
CREATE TRIGGER pins_room_back BEFORE UPDATE OF gone ON pins
WHEN OLD.gone IS NOT NULL AND NEW.gone IS NULL AND (
 (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session = NEW.session AND gone IS NULL) >= 4)
 OR (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session IS NOT NULL AND gone IS NULL) >= 28)
 OR (SELECT count(*) FROM pins WHERE gone IS NULL) >= 32)
BEGIN SELECT RAISE(ABORT, 'no room for this pin'); END;

CREATE TABLE pin_presses (
  seq     INTEGER PRIMARY KEY AUTOINCREMENT,
  pin_id  TEXT    NOT NULL REFERENCES pins (id) ON DELETE CASCADE,
  session TEXT    NOT NULL REFERENCES agent_sessions (id),
  version INTEGER NOT NULL,
  pressed TEXT    NOT NULL CHECK (json_valid(pressed)),
  UNIQUE (pin_id, version)
) STRICT;
CREATE INDEX pin_presses_of ON pin_presses (session, seq);
CREATE TRIGGER pin_presses_owner BEFORE INSERT ON pin_presses
WHEN NOT EXISTS (SELECT 1 FROM pins WHERE id = NEW.pin_id AND session = NEW.session)
BEGIN SELECT RAISE(ABORT, 'a press is told to its pin''s owner'); END;
CREATE TRIGGER pin_presses_fixed BEFORE UPDATE ON pin_presses
BEGIN SELECT RAISE(ABORT, 'a press is what it was'); END;

-- ---------------------------------------------------------------------------------------------
-- Attention

CREATE TABLE attention (
  singleton           INTEGER PRIMARY KEY CHECK (singleton = 1),
  revision            INTEGER NOT NULL DEFAULT 0 CHECK (revision BETWEEN 0 AND 4294967295),
  settings            TEXT,
  settings_changed_at INTEGER,
  first_run_done_at   INTEGER,
  morning_since       INTEGER,
  evening_since       INTEGER,
  focus_start         INTEGER,
  focus_end           INTEGER,
  CHECK ((focus_start IS NULL AND focus_end IS NULL) OR
         (focus_start IS NOT NULL AND focus_end IS NOT NULL AND focus_start < focus_end))
) STRICT;
INSERT INTO attention (singleton) VALUES (1);

CREATE TABLE attention_people (
  position  INTEGER PRIMARY KEY,
  bridge_id TEXT    NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  actor_id  TEXT    NOT NULL,
  actor     TEXT    NOT NULL,
  UNIQUE (bridge_id, actor_id)
) STRICT;

CREATE TABLE attention_sources (
  proposal_id TEXT    NOT NULL REFERENCES proposals (id),
  position    INTEGER NOT NULL,
  bridge_id   TEXT    NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  event_id    TEXT    NOT NULL,
  PRIMARY KEY (proposal_id, position)
) STRICT;
CREATE INDEX attention_by_bridge ON attention_sources (bridge_id);

CREATE TABLE attention_detached (
  bridge_id   TEXT    PRIMARY KEY,
  last_change INTEGER NOT NULL
) STRICT;

CREATE TABLE attention_refreshed (
  bridge_id TEXT NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  event_id  TEXT NOT NULL,
  PRIMARY KEY (bridge_id, event_id)
) STRICT;

CREATE TRIGGER attention_duplicate AFTER UPDATE OF event ON events
WHEN NEW.change_seq = OLD.change_seq AND NEW.change_seq <=
  (SELECT last_change FROM attention_detached WHERE bridge_id = NEW.bridge_id)
BEGIN
  INSERT OR IGNORE INTO attention_refreshed (bridge_id, event_id)
    SELECT bridge_id, NEW.id FROM bridges WHERE bridge_id = NEW.bridge_id AND removing = 0;
END;

-- ---------------------------------------------------------------------------------------------
-- Cross-table bridge triggers

CREATE TRIGGER agent_settings_on_removal AFTER DELETE ON bridges
BEGIN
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
  DELETE FROM target_scopes WHERE bridge_id = NEW.bridge_id;
END;

CREATE TRIGGER autonomy_registration_added AFTER INSERT ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_removed AFTER DELETE ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_edited
AFTER UPDATE OF name, mode, program, path, args, cwd, url, builtin ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_state AFTER UPDATE OF enabled, removing ON bridges
WHEN OLD.enabled <> NEW.enabled OR OLD.removing <> NEW.removing
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;

CREATE TRIGGER keyring_registered AFTER INSERT ON bridges
BEGIN
  SELECT RAISE(ABORT, 'legacy keyring item awaiting deletion')
    WHERE NEW.keyring_generation IS NULL AND EXISTS (
      SELECT 1 FROM keyring_journal
      WHERE bridge_id = NEW.bridge_id AND state = 'retired' AND generation IS NULL);
  UPDATE bridges SET keyring_epoch = randomblob(16) WHERE bridge_id = NEW.bridge_id;
  UPDATE keyring_journal SET state = 'lost' WHERE bridge_id = NEW.bridge_id AND state = 'staged';
END;
CREATE TRIGGER keyring_edited
AFTER UPDATE OF name, mode, program, path, args, cwd, url, builtin ON bridges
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

CREATE TRIGGER workstream_registration AFTER INSERT ON bridges
BEGIN
  UPDATE bridges SET link_source = randomblob(16) WHERE bridge_id = NEW.bridge_id;
END;
"#;

/// V2: deterministic fast-link rule cache + `event_categorizations.fast_link_key`.
const V2: &str = r#"
CREATE TABLE fast_link_rules (
  rule_key            TEXT    PRIMARY KEY,
  rule_kind           TEXT    NOT NULL CHECK (rule_kind IN ('subject', 'template')),
  bridge_id           TEXT    NOT NULL,
  event_kind          TEXT    NOT NULL DEFAULT '',
  subject             TEXT    NOT NULL,
  meta_key            TEXT    NOT NULL DEFAULT '',
  token_len           INTEGER NOT NULL DEFAULT 0 CHECK (token_len >= 0),
  template            TEXT    NOT NULL DEFAULT '',
  target_kind         TEXT    NOT NULL CHECK (target_kind IN ('workstreams', 'proposal', 'discard')),
  workstream_ids_json TEXT    NOT NULL DEFAULT '[]' CHECK (json_valid(workstream_ids_json)),
  proposal_id         TEXT    REFERENCES workstream_proposals (id) ON DELETE CASCADE,
  created_at          INTEGER NOT NULL,
  last_hit_at         INTEGER NOT NULL,
  expires_at          INTEGER NOT NULL,
  hits                INTEGER NOT NULL DEFAULT 1 CHECK (hits >= 0),
  CHECK (
    (target_kind = 'workstreams' AND proposal_id IS NULL)
    OR (target_kind = 'proposal' AND proposal_id IS NOT NULL)
    OR (target_kind = 'discard' AND proposal_id IS NULL)
  )
) STRICT;
CREATE INDEX fast_link_rules_by_scope ON fast_link_rules (bridge_id, subject, expires_at);
CREATE INDEX fast_link_rules_by_proposal ON fast_link_rules (proposal_id) WHERE proposal_id IS NOT NULL;
CREATE INDEX fast_link_rules_by_expiry ON fast_link_rules (expires_at);

ALTER TABLE event_categorizations ADD COLUMN fast_link_key TEXT;
"#;

/// V3: global tool & MCP settings and per-workstream overrides.
const V3: &str = r#"
CREATE TABLE tool_settings (
  singleton   INTEGER PRIMARY KEY CHECK (singleton = 1),
  revision    INTEGER NOT NULL DEFAULT 0 CHECK (revision BETWEEN 0 AND 4294967295),
  policy_json TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(policy_json))
) STRICT;
INSERT INTO tool_settings (singleton) VALUES (1);

CREATE TABLE workstream_tool_overrides (
  workstream_id TEXT    PRIMARY KEY REFERENCES workstreams (id) ON DELETE CASCADE,
  override_json TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(override_json)),
  updated_at    INTEGER NOT NULL
) STRICT;
"#;

/// V4: drop Attention tables and triggers; keep `first_run_done_at` in `app_state`.
const V4: &str = r#"
CREATE TABLE app_state (
  singleton         INTEGER PRIMARY KEY CHECK (singleton = 1),
  first_run_done_at INTEGER
) STRICT;
INSERT INTO app_state (singleton, first_run_done_at)
  SELECT 1, first_run_done_at FROM attention WHERE singleton = 1;

DROP TRIGGER IF EXISTS attention_duplicate;
DROP TRIGGER IF EXISTS attention_on_removal;
DROP TABLE IF EXISTS attention_refreshed;
DROP TABLE IF EXISTS attention_detached;
DROP TABLE IF EXISTS attention_sources;
DROP TABLE IF EXISTS attention_people;
DROP TABLE IF EXISTS attention;
"#;

/// V5: record per-workstream Lead unlink reasons so re-queued events carry feedback to Categorizer.
const V5: &str = r#"
CREATE TABLE event_unlinks (
  bridge_id     TEXT    NOT NULL,
  event_id      TEXT    NOT NULL,
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  reason        TEXT    NOT NULL,
  unlinked_at   INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, event_id, workstream_id)
) STRICT;
CREATE INDEX event_unlinks_by_event ON event_unlinks (bridge_id, event_id, unlinked_at DESC);
"#;

/// V6: drop Rules, Memories, Playbooks, and `agent_settings.categorizer_notes`; introduce
/// two-scope `guidelines` (`categorizer` | `general`).
const V6: &str = r#"
CREATE TABLE guidelines (
  id         TEXT    PRIMARY KEY,
  scope      TEXT    NOT NULL CHECK (scope IN ('categorizer', 'general')),
  name       TEXT    NOT NULL,
  text       TEXT    NOT NULL,
  enabled    INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE (scope, name)
) STRICT;
CREATE INDEX guidelines_by_scope ON guidelines (scope, created_at ASC, name ASC);

INSERT INTO guidelines (id, scope, name, text, enabled, created_at, updated_at)
SELECT 'gl_' || substr(id, 4), 'general', name, prompt, enabled, created_at, updated_at
FROM playbooks;

INSERT INTO guidelines (id, scope, name, text, enabled, created_at, updated_at)
SELECT 'gl_01J000000000000000CATEG001', 'categorizer', 'Categorization notes',
       trim(categorizer_notes), 1, 0, 0
FROM agent_settings
WHERE singleton = 1 AND trim(categorizer_notes) <> '';

CREATE TABLE agent_settings_v6 (
  singleton                        INTEGER PRIMARY KEY CHECK (singleton = 1),
  categorizer_model                TEXT    NOT NULL,
  categorizer_debounce_s           INTEGER NOT NULL,
  categorizer_cooldown_s           INTEGER NOT NULL,
  categorizer_fast_lane_cooldown_s INTEGER,
  lead_default_model               TEXT    NOT NULL,
  lead_per_run_micros              INTEGER,
  lead_per_day_micros              INTEGER,
  subagent_default_model           TEXT    NOT NULL,
  subagent_at_once                 INTEGER NOT NULL,
  subagent_per_run_micros          INTEGER,
  subagent_per_day_micros          INTEGER,
  total_at_once                    INTEGER NOT NULL,
  total_per_day_micros             INTEGER,
  revision                         INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295)
) STRICT;
INSERT INTO agent_settings_v6 (
  singleton, categorizer_model, categorizer_debounce_s, categorizer_cooldown_s,
  categorizer_fast_lane_cooldown_s, lead_default_model, lead_per_run_micros,
  lead_per_day_micros, subagent_default_model, subagent_at_once, subagent_per_run_micros,
  subagent_per_day_micros, total_at_once, total_per_day_micros, revision
)
SELECT
  singleton, categorizer_model, categorizer_debounce_s, categorizer_cooldown_s,
  categorizer_fast_lane_cooldown_s, lead_default_model, lead_per_run_micros,
  lead_per_day_micros, subagent_default_model, subagent_at_once, subagent_per_run_micros,
  subagent_per_day_micros, total_at_once, total_per_day_micros, revision
FROM agent_settings;
DROP TRIGGER agent_settings_on_removal;
DROP TABLE agent_settings;
ALTER TABLE agent_settings_v6 RENAME TO agent_settings;
CREATE TRIGGER agent_settings_on_removal AFTER DELETE ON bridges
BEGIN
  UPDATE agent_settings SET revision = revision + 1 WHERE singleton = 1 AND revision < 4294967295;
END;

CREATE TABLE agent_sessions_v6 (
  seq               INTEGER PRIMARY KEY,
  id                TEXT    NOT NULL UNIQUE,
  kind              TEXT    NOT NULL CHECK (kind IN ('lead', 'subagent')),
  capability        TEXT    NOT NULL CHECK (capability IN ('read_only', 'write_folders')),
  workstream_id     TEXT    REFERENCES workstreams (id) ON DELETE SET NULL,
  parent_session_id TEXT    REFERENCES agent_sessions (id) ON DELETE SET NULL,
  label             TEXT,
  cwd               TEXT    NOT NULL,
  claude_session_id TEXT    NOT NULL,
  model             TEXT    NOT NULL,
  state             TEXT    NOT NULL,
  state_name        TEXT    NOT NULL CHECK (state_name IN
                    ('queued', 'working', 'needs_you', 'idle', 'live', 'done', 'failed', 'stopped')),
  live_id           TEXT,
  live_pid          INTEGER,
  queued_turn       TEXT,
  given_through     INTEGER NOT NULL DEFAULT 0,
  pressed_through   INTEGER NOT NULL DEFAULT 0,
  started_at        INTEGER NOT NULL,
  ended_at          INTEGER,
  ran_ms            INTEGER NOT NULL CHECK (ran_ms >= 0),
  running_since     INTEGER,
  cost_micros       INTEGER CHECK (cost_micros IS NULL OR cost_micros >= 0),
  host              TEXT    NOT NULL,
  entries_n         INTEGER NOT NULL DEFAULT 0,
  entries_dropped   INTEGER NOT NULL DEFAULT 0,
  rank              INTEGER GENERATED ALWAYS AS
                    (CASE state_name WHEN 'needs_you' THEN 0 WHEN 'working' THEN 1 ELSE 2 END) VIRTUAL,
  CHECK (json_extract(state, '$.state') IS state_name),
  CHECK ((live_id IS NOT NULL) = (state_name = 'live')),
  CHECK (live_id IS NULL OR live_id IS json_extract(state, '$.live')),
  CHECK (live_pid IS NULL OR (live_id IS NOT NULL AND live_pid >= 2)),
  CHECK ((ended_at IS NOT NULL) = (state_name IN ('done', 'failed', 'stopped'))),
  CHECK (running_since IS NULL OR state_name IN ('working', 'needs_you')),
  CHECK (entries_dropped >= 0 AND entries_dropped <= entries_n)
) STRICT;
INSERT INTO agent_sessions_v6 (
  seq, id, kind, capability, workstream_id, parent_session_id, label, cwd, claude_session_id,
  model, state, state_name, live_id, live_pid, queued_turn, given_through, pressed_through,
  started_at, ended_at, ran_ms, running_since, cost_micros, host, entries_n, entries_dropped
)
SELECT
  seq, id, kind, capability, workstream_id, parent_session_id, label, cwd, claude_session_id,
  model, state, state_name, live_id, live_pid, queued_turn, given_through, pressed_through,
  started_at, ended_at, ran_ms, running_since, cost_micros, host, entries_n, entries_dropped
FROM agent_sessions;
DROP TRIGGER pins_owner_ended;
DROP TRIGGER pins_owner_ended_new;
DROP TABLE agent_sessions;
ALTER TABLE agent_sessions_v6 RENAME TO agent_sessions;
CREATE INDEX agent_sessions_current    ON agent_sessions (rank, started_at DESC, seq DESC)
  WHERE ended_at IS NULL;
CREATE INDEX agent_sessions_earlier    ON agent_sessions (ended_at DESC, seq DESC)
  WHERE ended_at IS NOT NULL;
CREATE INDEX agent_sessions_workstream ON agent_sessions (workstream_id)
  WHERE workstream_id IS NOT NULL;
CREATE INDEX agent_sessions_parent     ON agent_sessions (parent_session_id)
  WHERE parent_session_id IS NOT NULL;
CREATE TRIGGER agent_sessions_never_change
BEFORE UPDATE OF seq, id, kind, capability, parent_session_id, cwd, claude_session_id,
  started_at ON agent_sessions
BEGIN SELECT RAISE(ABORT, 'a session is what it was made as'); END;
CREATE TRIGGER agent_sessions_stay BEFORE DELETE ON agent_sessions
BEGIN SELECT RAISE(ABORT, 'a session is kept'); END;
CREATE TRIGGER pins_owner_ended BEFORE UPDATE OF version ON pins
WHEN NEW.version IS NOT OLD.version
 AND EXISTS (SELECT 1 FROM agent_sessions WHERE id = OLD.session AND ended_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'its owner has ended'); END;
CREATE TRIGGER pins_owner_ended_new BEFORE INSERT ON pins
WHEN EXISTS (SELECT 1 FROM agent_sessions WHERE id = NEW.session AND ended_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'its owner has ended'); END;

DELETE FROM watches WHERE proposal_id IN (
  SELECT id FROM proposals
  WHERE json_extract(suggestion, '$.suggestion') IN ('rule.add', 'playbook.create', 'playbook.update')
);

CREATE TABLE activity_v6 (
  seq             INTEGER PRIMARY KEY,
  id              TEXT    NOT NULL UNIQUE,
  at              INTEGER NOT NULL,
  workstream_id   TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  type            TEXT    NOT NULL CHECK (type IN ('action', 'disposition', 'event', 'subagent', 'workstream_change')),
  proposal_id     TEXT    REFERENCES proposals (id),
  idempotency_key TEXT    REFERENCES approvals (idempotency_key),
  bridge_id       TEXT,
  event_id        TEXT,
  session_id      TEXT    REFERENCES agent_sessions (id),
  summary         TEXT,
  CHECK (type NOT IN ('action', 'disposition') OR proposal_id IS NOT NULL),
  CHECK ((type = 'action') = (idempotency_key IS NOT NULL)),
  CHECK (type <> 'subagent' OR session_id IS NOT NULL),
  CHECK (type <> 'workstream_change' OR summary IS NOT NULL)
) STRICT;
INSERT INTO activity_v6 (
  seq, id, at, workstream_id, type, proposal_id, idempotency_key,
  bridge_id, event_id, session_id, summary
)
SELECT
  seq, id, at, workstream_id, type, proposal_id, idempotency_key,
  bridge_id, event_id, session_id, summary
FROM activity
WHERE type <> 'rule'
  AND (proposal_id IS NULL OR proposal_id NOT IN (
    SELECT id FROM proposals
    WHERE json_extract(suggestion, '$.suggestion') IN ('rule.add', 'playbook.create', 'playbook.update')
  ));
DROP TABLE activity;
ALTER TABLE activity_v6 RENAME TO activity;
CREATE INDEX activity_by_workstream ON activity (workstream_id, seq DESC);
CREATE INDEX activity_by_proposal   ON activity (proposal_id) WHERE proposal_id IS NOT NULL;
CREATE TRIGGER activity_never_changes
BEFORE UPDATE OF seq, id, at, workstream_id, type, proposal_id, idempotency_key,
  bridge_id, event_id, session_id, summary ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;

CREATE TABLE proposals_v6 (
  seq                   INTEGER PRIMARY KEY,
  id                    TEXT    NOT NULL UNIQUE,
  workstream_id         TEXT    REFERENCES workstreams (id) ON DELETE SET NULL,
  origin                TEXT    NOT NULL DEFAULT 'system'
                        CHECK (origin IN ('proactive', 'user_chat', 'system')),
  created_at            INTEGER NOT NULL,
  about                 TEXT,
  place                 TEXT,
  cause                 TEXT,
  why_now               TEXT,
  bridge_id             TEXT,
  kind                  TEXT,
  suggestion            TEXT,
  revision              INTEGER,
  state                 TEXT    NOT NULL,
  state_name            TEXT    NOT NULL CHECK (state_name IN ('pending', 'counting_down', 'sending', 'sent',
                          'failed', 'not_sent', 'unknown', 'expired', 'stale', 'deferred',
                          'rejected', 'dismissed', 'accepted', 'withdrawn')),
  state_at              INTEGER NOT NULL,
  needs_you             INTEGER NOT NULL CHECK (needs_you IN (0, 1)),
  dev_key               TEXT    UNIQUE,
  deferred_until        INTEGER,
  target                TEXT,
  suggestion_key        TEXT,
  agent_session         INTEGER REFERENCES agent_sessions (seq),
  orphaned              INTEGER NOT NULL DEFAULT 0
                        CHECK (orphaned = 0 OR (orphaned = 1 AND bridge_id IS NOT NULL)),
  sender_changed        INTEGER NOT NULL DEFAULT 0
                        CHECK (sender_changed = 0 OR (sender_changed = 1 AND orphaned = 1)),
  suggestion_generation INTEGER NOT NULL DEFAULT 0 CHECK (suggestion_generation >= 0),
  CHECK (bridge_id IS NOT NULL AND kind IS NOT NULL AND revision IS NOT NULL AND suggestion IS NULL
      OR bridge_id IS NULL AND kind IS NULL AND revision IS NULL AND suggestion IS NOT NULL),
  CHECK (suggestion_key IS NULL OR suggestion IS NOT NULL),
  FOREIGN KEY (id, revision) REFERENCES revisions (proposal_id, n) DEFERRABLE INITIALLY DEFERRED
) STRICT;
INSERT INTO proposals_v6 (
  seq, id, workstream_id, origin, created_at, about, place, cause, why_now,
  bridge_id, kind, suggestion, revision, state, state_name, state_at, needs_you,
  dev_key, deferred_until, target, suggestion_key, agent_session, orphaned,
  sender_changed, suggestion_generation
)
SELECT
  seq, id, workstream_id,
  CASE WHEN origin = 'playbook' THEN 'proactive' ELSE origin END,
  created_at, about, place, cause, why_now,
  bridge_id, kind, suggestion, revision,
  CASE WHEN state_name = 'hidden' THEN '{"state":"dismissed","at":"1970-01-01T00:00:00Z"}' ELSE state END,
  CASE WHEN state_name = 'hidden' THEN 'dismissed' ELSE state_name END,
  state_at,
  CASE WHEN state_name = 'hidden' THEN 0 ELSE needs_you END,
  dev_key, deferred_until, target, suggestion_key, agent_session, orphaned,
  sender_changed, suggestion_generation
FROM proposals
WHERE suggestion IS NULL
   OR json_extract(suggestion, '$.suggestion') NOT IN ('rule.add', 'playbook.create', 'playbook.update');
DROP TRIGGER approvals_require_registration;
DROP TRIGGER actions_go_to_their_proposals_bridge;
DROP TRIGGER actions_require_registration;
DROP TRIGGER actions_local;
DROP TRIGGER pushes_of_git_push;
DROP TABLE proposals;
ALTER TABLE proposals_v6 RENAME TO proposals;
CREATE INDEX proposals_by_state      ON proposals (state_name, seq);
CREATE INDEX proposals_needing_you   ON proposals (seq) WHERE needs_you = 1;
CREATE INDEX proposals_by_workstream ON proposals (workstream_id, seq);
CREATE INDEX proposals_deferred_until ON proposals (deferred_until)
  WHERE deferred_until IS NOT NULL;
CREATE INDEX proposals_decided_by_workstream ON proposals (workstream_id, state_at, seq)
  WHERE state_name IN ('sent', 'rejected', 'dismissed', 'accepted');
CREATE INDEX proposals_by_target     ON proposals (bridge_id, target)
  WHERE target IS NOT NULL AND state_name IN ('pending', 'counting_down');
CREATE UNIQUE INDEX proposals_by_suggestion_key ON proposals (suggestion_key)
  WHERE suggestion_key IS NOT NULL;
CREATE INDEX proposals_by_agent      ON proposals (agent_session, kind, target)
  WHERE agent_session IS NOT NULL;
CREATE INDEX proposals_by_registration ON proposals (bridge_id, orphaned);
CREATE INDEX proposals_orphaned_waiting ON proposals (orphaned, seq)
  WHERE orphaned = 1 AND state_name IN
    ('pending', 'stale', 'deferred', 'counting_down', 'sending');
CREATE INDEX proposals_on_change     ON proposals (bridge_id, target)
  WHERE kind IN ('change.comment', 'change.approve') AND orphaned = 0;
CREATE INDEX pending_suggestions     ON proposals (state_name, seq)
  WHERE suggestion IS NOT NULL AND state_name = 'pending';

CREATE TRIGGER proposals_never_change
BEFORE UPDATE OF id, bridge_id, kind, created_at, dev_key ON proposals
BEGIN SELECT RAISE(ABORT, 'what a proposal is never changes'); END;
CREATE TRIGGER proposals_suggestion_key_released BEFORE UPDATE OF suggestion_key ON proposals
WHEN NEW.suggestion_key IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a suggestion''s key is only ever released'); END;
CREATE TRIGGER proposals_agent_session_fixed BEFORE UPDATE OF agent_session ON proposals
BEGIN SELECT RAISE(ABORT, 'a proposal''s session never changes'); END;
CREATE TRIGGER proposals_orphaned_once BEFORE UPDATE OF orphaned ON proposals
WHEN OLD.orphaned = 1 AND NEW.orphaned IS NOT 1
BEGIN SELECT RAISE(ABORT, 'a proposal stays with its original registration'); END;
CREATE TRIGGER proposals_sender_once BEFORE UPDATE OF sender_changed ON proposals
WHEN OLD.sender_changed = 1 AND NEW.sender_changed IS NOT 1
BEGIN SELECT RAISE(ABORT, 'a proposal cannot return to its old sender'); END;
CREATE TRIGGER suggestion_decision AFTER UPDATE OF state, state_name, deferred_until,
  suggestion, suggestion_key ON proposals WHEN OLD.suggestion IS NOT NULL
BEGIN
  UPDATE proposals SET suggestion_generation = OLD.suggestion_generation + 1 WHERE seq = OLD.seq;
END;
CREATE TRIGGER target_on_creation AFTER INSERT ON proposals
WHEN NEW.target IS NOT NULL
BEGIN
  INSERT INTO proposal_targets VALUES (NEW.id, NEW.revision, NEW.target,
    coalesce((SELECT revision FROM events WHERE bridge_id = NEW.bridge_id AND id = NEW.target), 1));
END;
CREATE TRIGGER target_on_revision AFTER UPDATE OF revision ON proposals
WHEN NEW.revision <> OLD.revision AND NEW.target IS NOT NULL
BEGIN
  INSERT INTO proposal_targets VALUES (NEW.id, NEW.revision, NEW.target,
    coalesce((SELECT revision FROM events WHERE bridge_id = NEW.bridge_id AND id = NEW.target), 1));
END;
CREATE TRIGGER approvals_require_registration BEFORE INSERT ON approvals
WHEN (SELECT orphaned FROM proposals WHERE id = NEW.proposal_id) = 1
BEGIN SELECT RAISE(ABORT, 'an orphaned proposal cannot be approved'); END;
CREATE TRIGGER actions_go_to_their_proposals_bridge BEFORE INSERT ON actions
WHEN NEW.bridge_id IS NOT (SELECT bridge_id FROM proposals WHERE id = NEW.proposal_id)
BEGIN SELECT RAISE(ABORT, 'an action never goes to another bridge than its proposal''s'); END;
CREATE TRIGGER actions_require_registration BEFORE INSERT ON actions
WHEN (SELECT orphaned FROM proposals WHERE id = NEW.proposal_id) = 1
BEGIN SELECT RAISE(ABORT, 'an orphaned proposal cannot be sent'); END;
CREATE TRIGGER actions_local BEFORE INSERT ON actions
WHEN NEW.local IS NOT ((SELECT kind FROM proposals WHERE id = NEW.proposal_id) = 'git.push')
BEGIN SELECT RAISE(ABORT, 'only git.push is a local action'); END;
CREATE TRIGGER pushes_of_git_push BEFORE INSERT ON pushes
WHEN NOT EXISTS (SELECT 1 FROM proposals WHERE id = NEW.proposal_id AND kind = 'git.push')
BEGIN SELECT RAISE(ABORT, 'a push is its own git.push proposal'); END;

DROP TABLE IF EXISTS playbook_runs;
DROP TABLE IF EXISTS playbooks;
DROP TABLE IF EXISTS agent_rule_hides;
DROP TABLE IF EXISTS finding_dismissals;
DROP TABLE IF EXISTS rule_versions;
DROP TABLE IF EXISTS rules;
DROP TABLE IF EXISTS memory_versions;
DROP TABLE IF EXISTS memories;
"#;
