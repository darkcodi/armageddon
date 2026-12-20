//! The store's schema, as an ordered list of migrations. Migration `n` (from 1) takes a database
//! from `PRAGMA user_version` `n - 1` to `n`. A migration is never edited once it has landed:
//! a change is a new step at the end.

/// Every step, in order. `MIGRATIONS.len()` is the version this build writes.
pub const MIGRATIONS: &[&str] = &[
    V1, V2, V3, V4, V5, V6, V7, V8, V9, V10, V11, V12, V13, V14, V15, V16, V17, V18, V19, V20, V21,
    V22, V23, V24, V25, V26, V27, V28, V29, V30, V31, V32, V33, V34, V35, V36, V37, V38, V39, V40,
    V41, V42, V43, V44, V45, V46, V47, V48, V49, V50, V51, V52, V53, V54, V55, V56, V57, V58, V59,
    V60,
];

/// The versions whose step rebuilds a table others refer to, by SQLite's twelve steps
/// (<https://sqlite.org/lang_altertable.html#otheralter>): `migrate` runs them with
/// `foreign_keys` off around their transaction, which the pragma can't change inside one, and
/// commits only once `foreign_key_check` finds nothing.
pub const REBUILDS: &[i64] = &[10, 53, 55];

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

/// Proposals and what the person does with them (plan §3.4, M4): workstreams as a stub, the
/// proposals with their revisions and drafts, the approvals, the actions reserved for them, and
/// Activity.
///
/// - A revision, an approval's terms and a reserved action's body are written once: triggers
///   refuse to change or remove them. Only an approval's `withdrawn_at` is set, once.
/// - An action names its approval by key, proposal and revision together, so the database itself
///   refuses an action without the approval of that same revision (I1); an approval names a
///   revision that exists. An action goes to its proposal's bridge, and what a proposal is (its
///   id, bridge, kind, creation and key) never changes under its revisions.
/// - A proposal's current revision must exist when its transaction commits.
/// - `body` is the JCS bytes of the whole `POST /v1/actions` body, made once at reservation:
///   the executor sends exactly those bytes on every attempt.
/// - `actions.state` has no CHECK here: V5 guards it.
/// - `events_by_id` and `events_by_location` find what a proposal names: an event by id on any
///   bridge, and the latest event in a channel.
const V4: &str = r#"
CREATE TABLE workstreams (
  id         TEXT PRIMARY KEY,
  title      TEXT NOT NULL,
  state      TEXT NOT NULL CHECK (state IN ('next', 'doing', 'waiting', 'done', 'archived')),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE proposals (
  seq           INTEGER PRIMARY KEY,
  id            TEXT NOT NULL UNIQUE,
  workstream_id TEXT REFERENCES workstreams (id),
  created_at    INTEGER NOT NULL,
  about         TEXT,
  place         TEXT,
  cause         TEXT,
  why_now       TEXT,
  bridge_id     TEXT,
  kind          TEXT,
  suggestion    TEXT,
  revision      INTEGER,
  state         TEXT NOT NULL,
  state_name    TEXT NOT NULL CHECK (state_name IN ('pending', 'counting_down', 'sending', 'sent',
                  'failed', 'not_sent', 'unknown', 'expired', 'stale', 'deferred', 'hidden',
                  'rejected', 'dismissed', 'accepted')),
  state_at      INTEGER NOT NULL,
  needs_you     INTEGER NOT NULL CHECK (needs_you IN (0, 1)),
  dev_key       TEXT UNIQUE,
  CHECK (bridge_id IS NOT NULL AND kind IS NOT NULL AND revision IS NOT NULL AND suggestion IS NULL
      OR bridge_id IS NULL AND kind IS NULL AND revision IS NULL AND suggestion IS NOT NULL),
  FOREIGN KEY (id, revision) REFERENCES revisions (proposal_id, n) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX proposals_by_state      ON proposals (state_name, seq);
CREATE INDEX proposals_needing_you   ON proposals (seq) WHERE needs_you = 1;
CREATE INDEX proposals_by_workstream ON proposals (workstream_id, seq);
CREATE TRIGGER proposals_never_change
BEFORE UPDATE OF id, bridge_id, kind, created_at, dev_key ON proposals
BEGIN SELECT RAISE(ABORT, 'what a proposal is never changes'); END;

CREATE TABLE revisions (
  proposal_id   TEXT NOT NULL REFERENCES proposals (id),
  n             INTEGER NOT NULL CHECK (n >= 1),
  payload       TEXT NOT NULL,
  preconditions TEXT NOT NULL,
  payload_hash  TEXT NOT NULL,
  packet        TEXT,
  context       TEXT,
  author        TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  PRIMARY KEY (proposal_id, n),
  CHECK ((packet IS NULL) = (context IS NULL)),
  CHECK (n > 1 OR packet IS NOT NULL)
) STRICT;
CREATE TRIGGER revisions_never_change BEFORE UPDATE ON revisions
BEGIN SELECT RAISE(ABORT, 'a revision is never changed'); END;
CREATE TRIGGER revisions_stay BEFORE DELETE ON revisions
BEGIN SELECT RAISE(ABORT, 'a revision is never removed'); END;

CREATE TABLE drafts (
  proposal_id   TEXT PRIMARY KEY REFERENCES proposals (id),
  base_revision INTEGER NOT NULL,
  payload       TEXT NOT NULL,
  saved_at      INTEGER NOT NULL,
  FOREIGN KEY (proposal_id, base_revision) REFERENCES revisions (proposal_id, n)
) STRICT;

CREATE TABLE approvals (
  idempotency_key TEXT PRIMARY KEY,
  proposal_id     TEXT NOT NULL,
  revision        INTEGER NOT NULL,
  by              TEXT NOT NULL CHECK (by IN ('you', 'countdown', 'auto')),
  at              INTEGER NOT NULL,
  deadline        INTEGER NOT NULL,
  withdrawn_at    INTEGER,
  FOREIGN KEY (proposal_id, revision) REFERENCES revisions (proposal_id, n),
  UNIQUE (idempotency_key, proposal_id, revision)
) STRICT;
CREATE INDEX approvals_by_proposal ON approvals (proposal_id);
CREATE TRIGGER approvals_never_change
BEFORE UPDATE OF idempotency_key, proposal_id, revision, by, at, deadline ON approvals
BEGIN SELECT RAISE(ABORT, 'an approval is never changed'); END;
CREATE TRIGGER approvals_withdrawn_once BEFORE UPDATE OF withdrawn_at ON approvals
WHEN OLD.withdrawn_at IS NOT NULL OR NEW.withdrawn_at IS NULL
BEGIN SELECT RAISE(ABORT, 'an approval is withdrawn once'); END;
CREATE TRIGGER approvals_stay BEFORE DELETE ON approvals
BEGIN SELECT RAISE(ABORT, 'an approval is never removed'); END;

CREATE TABLE actions (
  idempotency_key TEXT PRIMARY KEY,
  proposal_id     TEXT NOT NULL,
  revision        INTEGER NOT NULL,
  bridge_id       TEXT NOT NULL,
  body            BLOB NOT NULL,
  state           TEXT NOT NULL,
  reserved_at     INTEGER NOT NULL,
  FOREIGN KEY (idempotency_key, proposal_id, revision)
    REFERENCES approvals (idempotency_key, proposal_id, revision)
) STRICT;
CREATE INDEX actions_by_proposal ON actions (proposal_id);
CREATE TRIGGER actions_body_never_changes
BEFORE UPDATE OF idempotency_key, proposal_id, revision, bridge_id, body, reserved_at ON actions
BEGIN SELECT RAISE(ABORT, 'a reserved action is never changed'); END;
CREATE TRIGGER actions_go_to_their_proposals_bridge BEFORE INSERT ON actions
WHEN NEW.bridge_id IS NOT (SELECT bridge_id FROM proposals WHERE id = NEW.proposal_id)
BEGIN SELECT RAISE(ABORT, 'an action never goes to another bridge than its proposal''s'); END;
CREATE TRIGGER actions_stay BEFORE DELETE ON actions
BEGIN SELECT RAISE(ABORT, 'a reserved action is never removed'); END;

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
CREATE INDEX activity_by_proposal ON activity (proposal_id) WHERE proposal_id IS NOT NULL;
CREATE TRIGGER activity_never_changes
BEFORE UPDATE OF seq, id, at, type, proposal_id, workstream_id, idempotency_key ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;
CREATE TRIGGER activity_stays BEFORE DELETE ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;

CREATE TABLE feedback (
  seq           INTEGER PRIMARY KEY,
  proposal_id   TEXT NOT NULL REFERENCES proposals (id),
  at            INTEGER NOT NULL,
  not_like_this INTEGER NOT NULL CHECK (not_like_this IN (0, 1)),
  text          TEXT
) STRICT;
CREATE INDEX feedback_by_proposal ON feedback (proposal_id);

CREATE INDEX events_by_id       ON events (id);
CREATE INDEX events_by_location ON events (bridge_id, json_extract(event, '$.location.ref'))
  WHERE deleted = 0;
"#;

/// Version 5 (M4-core-executor): what the executor knows of each action, from its reserved key
/// to its final outcome (SPEC §12.6, §17.2), and every call it made.
///
/// - `call` counts the calls made for a key, and `calling` is the one in flight, at most one: an
///   answer quotes its call, and one for any other changes nothing.
/// - `wake_at` and `wake_for` are the next thing the executor does on its own: send again, ask
///   again, or ask 15 minutes after the deadline.
/// - `outcome` is the bridge's outcome as received, in JCS; `outcomes` how many were recorded
///   (an `unknown` is replaced once). `receipt_ref` finds the action from your own event.
/// - `acked_at` is when the bridge first acknowledged the key (a Post answered `202`, `pending`,
///   final or `409`, a Get answered `pending` or final, an outcome recorded): it holds the key
///   for 7 days, so the key is never sent again.
/// - `action_calls` holds each Post and each Get of the executor's own loop with its answer. The
///   asks it makes when the bridge comes back or you press *Check* are counted in `asks`.
///
/// The database keeps the rules too: a state is one of nine; a bridge's final outcome never
/// changes; an action that never reached the bridge never becomes sent; one the bridge
/// acknowledged stays acknowledged, never expires or becomes not sent, and gets no Post; an outcome is replaced
/// only when it was `unknown`, once, by `succeeded` or `failed`; no Post at or after the
/// deadline, none for an action settled, at most five that may have reached the bridge, and at
/// most 64 calls for an action.
const V5: &str = r#"
ALTER TABLE actions ADD COLUMN call INTEGER NOT NULL DEFAULT 0;
ALTER TABLE actions ADD COLUMN calling TEXT
  CHECK (calling IN ('post', 'get', 'resume', 'deadline', 'check'));
ALTER TABLE actions ADD COLUMN wake_at INTEGER;
ALTER TABLE actions ADD COLUMN wake_for TEXT CHECK (wake_for IN ('send', 'get', 'deadline'));
ALTER TABLE actions ADD COLUMN misses INTEGER NOT NULL DEFAULT 0;
ALTER TABLE actions ADD COLUMN heard_at INTEGER;
ALTER TABLE actions ADD COLUMN outcome TEXT;
ALTER TABLE actions ADD COLUMN outcomes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE actions ADD COLUMN unknown_by TEXT CHECK (unknown_by IN ('bridge', 'daemon'));
ALTER TABLE actions ADD COLUMN settled_at INTEGER;
ALTER TABLE actions ADD COLUMN finding TEXT;
ALTER TABLE actions ADD COLUMN answered INTEGER CHECK (answered IN (0, 1));
ALTER TABLE actions ADD COLUMN answered_at INTEGER;
ALTER TABLE actions ADD COLUMN asks INTEGER NOT NULL DEFAULT 0;
ALTER TABLE actions ADD COLUMN last_ask_at INTEGER;
ALTER TABLE actions ADD COLUMN receipt_ref TEXT;
ALTER TABLE actions ADD COLUMN acked_at INTEGER;

CREATE INDEX actions_by_receipt ON actions (bridge_id, receipt_ref) WHERE receipt_ref IS NOT NULL;
CREATE INDEX actions_waking ON actions (wake_at) WHERE wake_at IS NOT NULL;
CREATE INDEX actions_by_state ON actions (state, bridge_id);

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

CREATE TABLE action_calls (
  idempotency_key TEXT NOT NULL REFERENCES actions (idempotency_key),
  n               INTEGER NOT NULL,
  call            TEXT NOT NULL CHECK (call IN ('post', 'get')),
  why             TEXT NOT NULL CHECK (why IN ('send', 'retry', 'resume', 'deadline')),
  at              INTEGER NOT NULL,
  answer          TEXT CHECK (answer IN ('accepted', 'pending', 'final', 'refused', 'conflict',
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
"#;

/// Version 6 (M2-heard): when the daemon last heard from each bridge, by any road (a hello, a
/// push, a health answer), so "last heard from" never goes back across a restart. NULL until
/// first heard; it only moves forward ([`super::Store::set_heard`]).
const V6: &str = r#"
ALTER TABLE bridges ADD COLUMN last_heard_at INTEGER;
"#;

/// Version 7 (M4-core-autonomy): how much each kind may do without you (plan §4 M4), and the
/// countdowns its levels start.
///
/// - `autonomy_levels` is a kind's level per bridge, `autonomy_overrides` a kind's in one scope.
///   No row is *Ask*. *Auto* needs the person's confirmation; a countdown is 1 to 3,600 s.
/// - `target_scopes` is every scope an event was reported under, against each ref it carries:
///   its own id (`id`), its subject (`subject`) and its place's ref (`place`). `events.scope`
///   holds only the latest report's; an action's target is looked up here by its ref, one index
///   range per role ([`crate::store::proposals`]).
/// - `approvals.sends_at` is when a countdown's approval sends: set when it is made, never
///   changed; an approval `by: countdown` has one, one `by: auto` never.
/// - `countdowns` holds the live ones, at most one per proposal: the row goes when the countdown
///   ends, is cancelled or withdrawn.
///
/// The database keeps the rules: no action for a withdrawn approval, none while its countdown is
/// live, none before its `sends_at`; an approval with an action is never withdrawn.
const V7: &str = r#"
CREATE TABLE autonomy_levels (
  bridge_id TEXT NOT NULL,
  kind      TEXT NOT NULL,
  level     TEXT NOT NULL CHECK (level IN ('ask', 'countdown', 'auto', 'never')),
  seconds   INTEGER,
  confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind),
  CHECK ((level = 'countdown') = (seconds IS NOT NULL)),
  CHECK (seconds IS NULL OR seconds BETWEEN 1 AND 3600),
  CHECK (level <> 'auto' OR confirmed = 1)
) STRICT;

CREATE TABLE autonomy_overrides (
  bridge_id TEXT NOT NULL,
  kind      TEXT NOT NULL,
  scope     TEXT NOT NULL,
  level     TEXT NOT NULL CHECK (level IN ('ask', 'countdown', 'auto', 'never')),
  seconds   INTEGER,
  confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind, scope),
  CHECK ((level = 'countdown') = (seconds IS NOT NULL)),
  CHECK (seconds IS NULL OR seconds BETWEEN 1 AND 3600),
  CHECK (level <> 'auto' OR confirmed = 1)
) STRICT;

CREATE TABLE target_scopes (
  bridge_id TEXT NOT NULL,
  ref       TEXT NOT NULL,
  role      TEXT NOT NULL CHECK (role IN ('id', 'subject', 'place')),
  scope     TEXT NOT NULL,
  PRIMARY KEY (bridge_id, ref, role, scope)
) STRICT, WITHOUT ROWID;
INSERT OR IGNORE INTO target_scopes (bridge_id, ref, role, scope)
  SELECT bridge_id, id, 'id', scope FROM events WHERE scope IS NOT NULL;
INSERT OR IGNORE INTO target_scopes (bridge_id, ref, role, scope)
  SELECT bridge_id, subject, 'subject', scope FROM events WHERE scope IS NOT NULL;
INSERT OR IGNORE INTO target_scopes (bridge_id, ref, role, scope)
  SELECT bridge_id, json_extract(event, '$.location.ref'), 'place', scope FROM events
  WHERE scope IS NOT NULL AND json_extract(event, '$.location.ref') IS NOT NULL;

ALTER TABLE approvals ADD COLUMN sends_at INTEGER;
CREATE TRIGGER approvals_sends_at_never_changes BEFORE UPDATE OF sends_at ON approvals
BEGIN SELECT RAISE(ABORT, 'an approval is never changed'); END;
CREATE TRIGGER approvals_countdown_sends_at BEFORE INSERT ON approvals
WHEN NEW.by = 'countdown' AND NEW.sends_at IS NULL
  OR NEW.by = 'auto' AND NEW.sends_at IS NOT NULL
  OR NEW.sends_at IS NOT NULL AND NEW.deadline < NEW.sends_at
BEGIN SELECT RAISE(ABORT, 'a countdown''s approval sends at its sends_at, before its deadline'); END;
CREATE TRIGGER approvals_sent_never_withdrawn BEFORE UPDATE OF withdrawn_at ON approvals
WHEN EXISTS (SELECT 1 FROM actions WHERE idempotency_key = NEW.idempotency_key)
BEGIN SELECT RAISE(ABORT, 'an approval with an action is never withdrawn'); END;

CREATE TABLE countdowns (
  idempotency_key TEXT PRIMARY KEY REFERENCES approvals (idempotency_key),
  proposal_id     TEXT NOT NULL UNIQUE REFERENCES proposals (id),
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

CREATE TRIGGER actions_never_withdrawn BEFORE INSERT ON actions
WHEN (SELECT withdrawn_at FROM approvals WHERE idempotency_key = NEW.idempotency_key) IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a withdrawn approval never sends'); END;
CREATE TRIGGER actions_never_early BEFORE INSERT ON actions
WHEN EXISTS (SELECT 1 FROM countdowns WHERE idempotency_key = NEW.idempotency_key)
  OR NEW.reserved_at < (SELECT sends_at FROM approvals WHERE idempotency_key = NEW.idempotency_key)
BEGIN SELECT RAISE(ABORT, 'a countdown never sends before it ends'); END;
"#;

/// Version 8 (M4-core-workstreams): what a workstream is about, what came since you looked, what
/// it waits on, what you promised and your notes (plan §4 M4), and deferrals that come back.
///
/// - `workstream_links` are its refs, byte for byte (SPEC §6.1), in the order they were given;
///   its primary key is the lookup at ingest. Links only grow.
/// - `workstream_events` is each event linked to a workstream: by its subject, or a ref it
///   carries, equal to a link. Written in ingest's own transaction, so no event is stored
///   unlinked; kept when the event is deleted. `arrived_at` is when it came to the workstream:
///   the later of its arrival and its linking.
/// - `event_refs` is each event's `refs`, so a link added later finds what mentions it.
///   `events_by_subject` now orders by time, so a link's newest event is one index step.
/// - `notes` and `commitments` are the person's, in their words; a commitment's `due` is a day.
/// - `watches` wait for the next event on a subject: a workstream's own, or a deferral's. Each
///   ends once: `fired` by an event, `expired`, or `withdrawn` when its deferral is undone.
///   `newest_at` is the source's time of the newest event stored on its subject when it was
///   made, NULL when there was none: what tells an event the person hadn't seen from history.
///   At most one live watch per proposal.
/// - `proposals.deferred_until` is a deferral's time, so `next_wake` finds it; `set_state`
///   writes it from the state. `proposals_decided_by_workstream` is a workstream's timeline of
///   decisions, newest first.
const V8: &str = r#"
ALTER TABLE workstreams ADD COLUMN looked_at INTEGER;

CREATE TABLE workstream_links (
  workstream_id TEXT NOT NULL REFERENCES workstreams (id),
  ref           TEXT NOT NULL,
  n             INTEGER NOT NULL CHECK (n >= 0),
  PRIMARY KEY (ref, workstream_id),
  UNIQUE (workstream_id, n)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER workstream_links_stay BEFORE DELETE ON workstream_links
BEGIN SELECT RAISE(ABORT, 'a link is never removed'); END;
CREATE TRIGGER workstream_links_never_change BEFORE UPDATE ON workstream_links
BEGIN SELECT RAISE(ABORT, 'a link is never changed'); END;

CREATE TABLE workstream_events (
  workstream_id TEXT NOT NULL REFERENCES workstreams (id),
  event         INTEGER NOT NULL REFERENCES events (rowid),
  occurred_at   INTEGER NOT NULL,
  arrived_at    INTEGER NOT NULL,
  PRIMARY KEY (workstream_id, event)
) STRICT, WITHOUT ROWID;
CREATE INDEX workstream_events_by_time ON workstream_events (workstream_id, occurred_at, event);
CREATE INDEX workstream_events_by_arrival
  ON workstream_events (workstream_id, arrived_at, occurred_at, event);
CREATE TRIGGER workstream_events_stay BEFORE DELETE ON workstream_events
BEGIN SELECT RAISE(ABORT, 'a linked event stays linked'); END;

CREATE TABLE event_refs (
  ref   TEXT NOT NULL,
  event INTEGER NOT NULL REFERENCES events (rowid),
  PRIMARY KEY (ref, event)
) STRICT, WITHOUT ROWID;
INSERT OR IGNORE INTO event_refs (ref, event)
  SELECT j.value, e.rowid FROM events e, json_each(e.event, '$.refs') j
  WHERE j.type = 'text';

DROP INDEX events_by_subject;
CREATE INDEX events_by_subject ON events (subject, occurred_at);

CREATE TABLE notes (
  id            TEXT PRIMARY KEY,
  workstream_id TEXT NOT NULL REFERENCES workstreams (id),
  text          TEXT NOT NULL CHECK (length(text) BETWEEN 1 AND 4000),
  author        TEXT NOT NULL,
  at            INTEGER NOT NULL
) STRICT;
CREATE INDEX notes_by_workstream ON notes (workstream_id, at, id);

CREATE TABLE commitments (
  id            TEXT PRIMARY KEY,
  workstream_id TEXT NOT NULL REFERENCES workstreams (id),
  to_actor      TEXT,
  text          TEXT NOT NULL CHECK (length(text) BETWEEN 1 AND 500),
  due           TEXT CHECK (due IS NULL OR date(due) IS due),
  created_at    INTEGER NOT NULL
) STRICT;
CREATE INDEX commitments_by_workstream ON commitments (workstream_id, created_at, id);

CREATE TABLE watches (
  id            TEXT PRIMARY KEY,
  workstream_id TEXT REFERENCES workstreams (id),
  proposal_id   TEXT REFERENCES proposals (id),
  subject       TEXT NOT NULL,
  watch         TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  expires_at    INTEGER NOT NULL CHECK (expires_at > created_at),
  ended         TEXT CHECK (ended IN ('fired', 'expired', 'withdrawn')),
  ended_at      INTEGER,
  fired_event   INTEGER REFERENCES events (rowid),
  newest_at     INTEGER,
  CHECK (workstream_id IS NOT NULL OR proposal_id IS NOT NULL),
  CHECK ((ended IS NULL) = (ended_at IS NULL)),
  CHECK ((ended IS 'fired') = (fired_event IS NOT NULL))
) STRICT;
CREATE INDEX watches_live_by_subject ON watches (subject) WHERE ended IS NULL;
CREATE INDEX watches_live_by_expiry ON watches (expires_at) WHERE ended IS NULL;
CREATE INDEX watches_live_by_workstream ON watches (workstream_id, created_at, id)
  WHERE ended IS NULL;
CREATE UNIQUE INDEX watches_live_by_proposal ON watches (proposal_id)
  WHERE ended IS NULL AND proposal_id IS NOT NULL;
CREATE TRIGGER watches_never_change
BEFORE UPDATE OF id, workstream_id, proposal_id, subject, watch, created_at, expires_at, newest_at
ON watches
BEGIN SELECT RAISE(ABORT, 'a watch is never changed'); END;
CREATE TRIGGER watches_end_once BEFORE UPDATE OF ended, ended_at, fired_event ON watches
WHEN OLD.ended IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a watch ends once'); END;
CREATE TRIGGER watches_stay BEFORE DELETE ON watches
BEGIN SELECT RAISE(ABORT, 'a watch is never removed'); END;

ALTER TABLE proposals ADD COLUMN deferred_until INTEGER;
UPDATE proposals SET deferred_until =
  (CAST(unixepoch(json_extract(state, '$.until.at'), 'subsec') AS INTEGER)
   + (unixepoch(json_extract(state, '$.until.at'), 'subsec')
      > CAST(unixepoch(json_extract(state, '$.until.at'), 'subsec') AS INTEGER))) * 1000000000
  WHERE state_name = 'deferred' AND json_extract(state, '$.until.on') = 'time';
CREATE INDEX proposals_deferred_until ON proposals (deferred_until)
  WHERE deferred_until IS NOT NULL;
CREATE INDEX proposals_decided_by_workstream ON proposals (workstream_id, state_at, seq)
  WHERE state_name IN ('sent', 'rejected', 'dismissed', 'accepted');
"#;

/// Version 9 (M4-core-activity): your own event matched to an action's receipt, a proposal's
/// target, and a bridge's Recent.
/// - `action_results`: each event, of `actor.is_me`, that is a succeeded action's result: its id
///   or one of its refs is the action's `receipt_ref`, on the action's bridge. Many to many: an
///   action's posted message and your later event naming it are both its results, and an event
///   naming two receipts is a result of both. `action_results_by_action` finds an action's.
///   Never changed or removed.
/// - `proposals.target`: the ref the current revision acts on, as `basis::target` reads it from
///   the payload (`in`, `to`, `on`, `ticket`, `change` or `project`, by kind); NULL for
///   `test.echo` and a vendor kind. Backfilled from each current revision the same way.
///   `proposals_by_target` finds the cards a changed target stales at ingest: those `pending`
///   or `counting_down`.
/// - `actions_by_bridge`: a bridge's actions by the time they were reserved, for Recent.
const V9: &str = r#"
CREATE TABLE action_results (
  event           INTEGER NOT NULL REFERENCES events (rowid),
  idempotency_key TEXT NOT NULL REFERENCES actions (idempotency_key),
  PRIMARY KEY (event, idempotency_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX action_results_by_action ON action_results (idempotency_key, event);
CREATE TRIGGER action_results_never_change BEFORE UPDATE ON action_results
BEGIN SELECT RAISE(ABORT, 'an action''s result is never changed'); END;
CREATE TRIGGER action_results_stay BEFORE DELETE ON action_results
BEGIN SELECT RAISE(ABORT, 'an action''s result is never removed'); END;

ALTER TABLE proposals ADD COLUMN target TEXT;
UPDATE proposals SET target = (
  SELECT CASE json_type(r.payload, x.path) WHEN 'text' THEN json_extract(r.payload, x.path) END
  FROM revisions r,
       (SELECT CASE proposals.kind
                 WHEN 'message.reply'     THEN '$.in'
                 WHEN 'message.send'      THEN '$.to'
                 WHEN 'message.react'     THEN '$.on'
                 WHEN 'ticket.comment'    THEN '$.ticket'
                 WHEN 'ticket.transition' THEN '$.ticket'
                 WHEN 'ticket.assign'     THEN '$.ticket'
                 WHEN 'change.comment'    THEN '$.change'
                 WHEN 'change.approve'    THEN '$.change'
                 WHEN 'change.open'       THEN '$.project'
               END AS path) x
  WHERE r.proposal_id = proposals.id AND r.n = proposals.revision AND x.path IS NOT NULL)
WHERE revision IS NOT NULL;
CREATE INDEX proposals_by_target ON proposals (bridge_id, target)
  WHERE target IS NOT NULL AND state_name IN ('pending', 'counting_down');

CREATE INDEX actions_by_bridge ON actions (bridge_id, reserved_at, idempotency_key);
"#;

/// Version 10 (M4-core-suggest): the daemon's own suggestions.
/// - `proposals` is rebuilt ([`REBUILDS`]) for one more state, `withdrawn`: a suggestion whose
///   facts went away before you decided. SQLite can't change a CHECK in place. The rows, the
///   indexes and the one trigger on it are as they were; `actions_go_to_their_proposals_bridge`,
///   another table's trigger that names it, is dropped first and made again after, so the rename
///   meets no reference to a table that is gone.
/// - `proposals.suggestion_key`: a playbook's once-only, unique while held
///   (`proposals_by_suggestion_key`). `workstream.start:<ticket ref>` is never released;
///   `bridge.setup:<bridge>` is released, set NULL, when the bridge no longer needs settings. A
///   key is set once and only ever released (`proposals_suggestion_key_released`).
const V10: &str = r#"
CREATE TABLE proposals_v10 (
  seq            INTEGER PRIMARY KEY,
  id             TEXT NOT NULL UNIQUE,
  workstream_id  TEXT REFERENCES workstreams (id),
  created_at     INTEGER NOT NULL,
  about          TEXT,
  place          TEXT,
  cause          TEXT,
  why_now        TEXT,
  bridge_id      TEXT,
  kind           TEXT,
  suggestion     TEXT,
  revision       INTEGER,
  state          TEXT NOT NULL,
  state_name     TEXT NOT NULL CHECK (state_name IN ('pending', 'counting_down', 'sending', 'sent',
                   'failed', 'not_sent', 'unknown', 'expired', 'stale', 'deferred', 'hidden',
                   'rejected', 'dismissed', 'accepted', 'withdrawn')),
  state_at       INTEGER NOT NULL,
  needs_you      INTEGER NOT NULL CHECK (needs_you IN (0, 1)),
  dev_key        TEXT UNIQUE,
  deferred_until INTEGER,
  target         TEXT,
  suggestion_key TEXT,
  CHECK (bridge_id IS NOT NULL AND kind IS NOT NULL AND revision IS NOT NULL AND suggestion IS NULL
      OR bridge_id IS NULL AND kind IS NULL AND revision IS NULL AND suggestion IS NOT NULL),
  CHECK (suggestion_key IS NULL OR suggestion IS NOT NULL),
  FOREIGN KEY (id, revision) REFERENCES revisions (proposal_id, n) DEFERRABLE INITIALLY DEFERRED
) STRICT;
INSERT INTO proposals_v10 (seq, id, workstream_id, created_at, about, place, cause, why_now,
    bridge_id, kind, suggestion, revision, state, state_name, state_at, needs_you, dev_key,
    deferred_until, target)
  SELECT seq, id, workstream_id, created_at, about, place, cause, why_now, bridge_id, kind,
    suggestion, revision, state, state_name, state_at, needs_you, dev_key, deferred_until, target
  FROM proposals;
DROP TRIGGER actions_go_to_their_proposals_bridge;
DROP TABLE proposals;
ALTER TABLE proposals_v10 RENAME TO proposals;

CREATE INDEX proposals_by_state      ON proposals (state_name, seq);
CREATE INDEX proposals_needing_you   ON proposals (seq) WHERE needs_you = 1;
CREATE INDEX proposals_by_workstream ON proposals (workstream_id, seq);
CREATE TRIGGER proposals_never_change
BEFORE UPDATE OF id, bridge_id, kind, created_at, dev_key ON proposals
BEGIN SELECT RAISE(ABORT, 'what a proposal is never changes'); END;
CREATE INDEX proposals_deferred_until ON proposals (deferred_until)
  WHERE deferred_until IS NOT NULL;
CREATE INDEX proposals_decided_by_workstream ON proposals (workstream_id, state_at, seq)
  WHERE state_name IN ('sent', 'rejected', 'dismissed', 'accepted');
CREATE INDEX proposals_by_target ON proposals (bridge_id, target)
  WHERE target IS NOT NULL AND state_name IN ('pending', 'counting_down');
CREATE TRIGGER actions_go_to_their_proposals_bridge BEFORE INSERT ON actions
WHEN NEW.bridge_id IS NOT (SELECT bridge_id FROM proposals WHERE id = NEW.proposal_id)
BEGIN SELECT RAISE(ABORT, 'an action never goes to another bridge than its proposal''s'); END;

CREATE UNIQUE INDEX proposals_by_suggestion_key ON proposals (suggestion_key)
  WHERE suggestion_key IS NOT NULL;
CREATE TRIGGER proposals_suggestion_key_released BEFORE UPDATE OF suggestion_key ON proposals
WHEN NEW.suggestion_key IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a suggestion''s key is only ever released'); END;
"#;

/// Version 11 (M4-core-sources): sources falling behind, as Activity tells it.
/// - `lapses`: one episode of a source being behind: a scope of a bridge (stale or failing,
///   core's own) or the bridge itself (`scope` NULL: degraded or failed, as the daemon says).
///   Its `lag` is the worst so far, and `until` is set when it ends, `unwatched` when it ended
///   because its source stopped being watched rather than recovering. One Activity row, type
///   `source`, is appended when it opens (`activity_id`); the item reads the lapse as it now
///   stands. At most one is open per source (`lapses_open`); a source and its start never
///   change (`lapses_never_change`).
/// - `scopes.stale_at`: when a watched scope that is fresh goes stale by time alone, as
///   [`crate::coverage::stale_at`] has it, for `next_wake` (`scopes_by_stale_at`). Each scope
///   with an interval of an enabled bridge gets its time here, `coalesce(the end of its complete
///   coverage, when it was declared) + 3 × interval + 1 ns`, saturating at the largest time as
///   `stale_at` does; one already past makes the first wake open the lapse that stands now.
const V11: &str = r#"
CREATE TABLE lapses (
  seq         INTEGER PRIMARY KEY,
  activity_id TEXT NOT NULL UNIQUE REFERENCES activity (id),
  bridge_id   TEXT NOT NULL,
  scope       TEXT,
  lag         TEXT NOT NULL CHECK (lag IN ('degraded', 'stale', 'failing', 'failed')),
  from_at     INTEGER NOT NULL,
  until       INTEGER,
  unwatched   INTEGER NOT NULL DEFAULT 0 CHECK (unwatched IN (0, 1)),
  CHECK (until IS NULL OR until >= from_at),
  CHECK ((scope IS NULL) = (lag IN ('degraded', 'failed'))),
  CHECK (unwatched = 0 OR until IS NOT NULL)
) STRICT;
CREATE UNIQUE INDEX lapses_open ON lapses (bridge_id, ifnull(scope, '')) WHERE until IS NULL;
CREATE INDEX lapses_by_source ON lapses (bridge_id, scope, seq);
CREATE TRIGGER lapses_never_change
BEFORE UPDATE OF seq, activity_id, bridge_id, scope, from_at ON lapses
BEGIN SELECT RAISE(ABORT, 'a lapse is the same source from the same time'); END;
CREATE TRIGGER lapses_stay BEFORE DELETE ON lapses
BEGIN SELECT RAISE(ABORT, 'a lapse is Activity, never removed'); END;

ALTER TABLE scopes ADD COLUMN stale_at INTEGER;
UPDATE scopes SET stale_at =
  CASE WHEN interval_seconds * 3 > (9223372036854775806 - c.base) / 1000000000
       THEN 9223372036854775807
       ELSE c.base + interval_seconds * 3000000000 + 1 END
FROM (SELECT s.bridge_id AS bridge_id, s.scope AS scope,
        coalesce((SELECT max(r.window_to) FROM scan_reports r
                  WHERE r.bridge_id = s.bridge_id AND r.scope = s.scope
                    AND r.status = 'complete'), s.declared_at) AS base
      FROM scopes s) AS c
WHERE c.bridge_id = scopes.bridge_id AND c.scope = scopes.scope
  AND scopes.interval_seconds IS NOT NULL
  AND scopes.bridge_id IN (SELECT bridge_id FROM bridges WHERE enabled = 1 AND removing = 0);
CREATE INDEX scopes_by_stale_at ON scopes (stale_at) WHERE stale_at IS NOT NULL;
"#;

/// Version 12 (M6-core-runs): the agents' sessions and what they did, kept so a restart loses
/// nothing but the processes (I5).
/// - `agent_sessions`: one per session (`ses_`). Its state is proto's `SessionState` as JSON,
///   its tag in `state_name`; `host` is the rest of the host's record, which core never reads.
///   `live_id` and `live_pid` are its driver while live. What it is (its role, workstream,
///   thread, what it may propose, folder and Claude Code's id) never changes
///   (`agent_sessions_never_change`), and a session is never removed. One drafter per thread:
///   `agent_sessions_thread` holds one session not ended for each thread key.
/// - `agent_runs`: each run of a session, by the daemon's run id; one open at a time. It
///   counts what it fetched that is kept (`kept_n`, `kept_bytes`) and dropped (`dropped_n`).
/// - `agent_entries`: its transcript, `n` from 1; the oldest past a bound are deleted and
///   counted in `entries_dropped`. An entry's `at` is when it began and never changes.
/// - `agent_ledger`: the governor's ledger: a reservation, then its charge; open ones have no
///   `charged_at`, which `agent_ledger_charged` finds as it finds a time. `session` is
///   Claude Code's id for the session, as the governor keys it.
/// - `agent_fetched`: what each run fetched, by its ref, for `propose_action`'s context. A
///   record dropped past the run's bounds keeps its ref (`dropped`) and loses its object.
/// - `triage_records`: each batch's triage, kept 30 days for replay.
/// - `agent_intake`: the seq of the last event the intake read; no row until its first start.
const V12: &str = r#"
CREATE TABLE agent_sessions (
  seq             INTEGER PRIMARY KEY,
  id              TEXT NOT NULL UNIQUE,
  role            TEXT NOT NULL
                  CHECK (role IN ('drafter', 'assistant', 'investigator', 'reviewer', 'coder')),
  workstream_id   TEXT REFERENCES workstreams (id),
  thread          TEXT CHECK (thread IS NULL OR role = 'drafter'),
  proposes_bridge TEXT,
  proposes_in     TEXT,
  cwd             TEXT NOT NULL,
  claude          TEXT NOT NULL,
  model           TEXT NOT NULL,
  state           TEXT NOT NULL,
  state_name      TEXT NOT NULL CHECK (state_name IN
                  ('queued', 'working', 'needs_you', 'idle', 'live', 'done', 'failed', 'stopped')),
  live_id         TEXT,
  live_pid        INTEGER,
  started_at      INTEGER NOT NULL,
  ended_at        INTEGER,
  ran_ms          INTEGER NOT NULL CHECK (ran_ms >= 0),
  running_since   INTEGER,
  cost_micros     INTEGER CHECK (cost_micros IS NULL OR cost_micros >= 0),
  host            TEXT NOT NULL,
  entries_n       INTEGER NOT NULL DEFAULT 0,
  entries_dropped INTEGER NOT NULL DEFAULT 0,
  rank            INTEGER GENERATED ALWAYS AS
                  (CASE state_name WHEN 'needs_you' THEN 0 WHEN 'working' THEN 1 ELSE 2 END) VIRTUAL,
  CHECK ((proposes_bridge IS NULL) = (proposes_in IS NULL)),
  CHECK (json_extract(state, '$.state') IS state_name),
  CHECK ((live_id IS NOT NULL) = (state_name = 'live')),
  CHECK (live_id IS NULL OR live_id IS json_extract(state, '$.live')),
  CHECK (live_pid IS NULL OR (live_id IS NOT NULL AND live_pid >= 2)),
  CHECK ((ended_at IS NOT NULL) = (state_name IN ('done', 'failed', 'stopped'))),
  CHECK (running_since IS NULL OR state_name IN ('working', 'needs_you')),
  CHECK (entries_dropped >= 0 AND entries_dropped <= entries_n)
) STRICT;
CREATE INDEX agent_sessions_current ON agent_sessions (rank, started_at DESC, seq DESC)
  WHERE ended_at IS NULL;
CREATE INDEX agent_sessions_earlier ON agent_sessions (ended_at DESC, seq DESC)
  WHERE ended_at IS NOT NULL;
CREATE UNIQUE INDEX agent_sessions_thread ON agent_sessions (thread)
  WHERE thread IS NOT NULL AND ended_at IS NULL;
CREATE TRIGGER agent_sessions_never_change
BEFORE UPDATE OF seq, id, role, workstream_id, thread, proposes_bridge, proposes_in, cwd, claude,
  started_at ON agent_sessions
BEGIN SELECT RAISE(ABORT, 'a session is what it was made as'); END;
CREATE TRIGGER agent_sessions_stay BEFORE DELETE ON agent_sessions
BEGIN SELECT RAISE(ABORT, 'a session is kept'); END;

CREATE TABLE agent_runs (
  seq         INTEGER PRIMARY KEY,
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  n           INTEGER NOT NULL CHECK (n >= 1),
  run_id      TEXT NOT NULL UNIQUE,
  started_at  INTEGER NOT NULL,
  ended_at    INTEGER,
  outcome     TEXT CHECK (outcome IN ('rested', 'failed', 'stopped', 'parked', 'interrupted')),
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
  entry       TEXT NOT NULL,
  PRIMARY KEY (session_seq, n)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER agent_entries_keep_at BEFORE UPDATE OF session_seq, n, at ON agent_entries
BEGIN SELECT RAISE(ABORT, 'an entry keeps its place and when it began'); END;

CREATE TABLE agent_ledger (
  run_id        TEXT PRIMARY KEY,
  role          TEXT NOT NULL CHECK (role IN
                ('triage', 'summarize', 'drafter', 'assistant', 'investigator', 'reviewer', 'coder')),
  most          INTEGER CHECK (most IS NULL OR most >= 0),
  at            INTEGER NOT NULL,
  session       TEXT CHECK (session IS NULL OR length(CAST(session AS BLOB)) <= 64),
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
  ref         TEXT NOT NULL CHECK (length(CAST(ref AS BLOB)) BETWEEN 1 AND 512),
  kind        TEXT NOT NULL CHECK (kind IN ('object', 'event')),
  object      TEXT,
  event_rowid INTEGER,
  bytes       INTEGER NOT NULL CHECK (bytes >= 0),
  at          INTEGER NOT NULL,
  dropped     INTEGER NOT NULL DEFAULT 0 CHECK (dropped IN (0, 1)),
  CHECK (CASE WHEN dropped = 1 THEN object IS NULL AND event_rowid IS NULL AND bytes = 0
              WHEN kind = 'object' THEN object IS NOT NULL AND event_rowid IS NULL
              ELSE event_rowid IS NOT NULL AND object IS NULL END)
) STRICT;
CREATE INDEX agent_fetched_by_ref ON agent_fetched (session_seq, ref, dropped, seq);
CREATE INDEX agent_fetched_kept ON agent_fetched (run_seq, seq) WHERE dropped = 0;
CREATE INDEX agent_fetched_dropped ON agent_fetched (run_seq, seq) WHERE dropped = 1;

CREATE TABLE triage_records (
  seq     INTEGER PRIMARY KEY,
  at      INTEGER NOT NULL,
  after   INTEGER NOT NULL,
  through INTEGER NOT NULL,
  events  TEXT NOT NULL,
  record  TEXT NOT NULL,
  CHECK (through > after)
) STRICT;
CREATE INDEX triage_records_by_time ON triage_records (at);

CREATE TABLE agent_intake (
  only   INTEGER PRIMARY KEY CHECK (only = 1),
  cursor INTEGER NOT NULL CHECK (cursor >= 0)
) STRICT;
"#;

/// Version 13 (M6-core-asks): what agents ask of you (I6), and the rules you made.
/// - `agent_asks`: each permission request and question (`ask_`), by its session's key for it,
///   in the run it was asked in. `what` is proto's `AskWhat` as JSON, `rule` the host's rule
///   that "Always allow in this workstream" would make (set exactly when `what` offers one).
///   It waits, then ends once: answered (`answer`, `answered_by` you or a rule), withdrawn,
///   or expired; what was asked never changes, and an ended ask never changes again.
///   `needs_you` is exactly while it waits, and `agent_asks_waiting` holds those, newest first.
/// - `agent_rules`: each rule you made with "Always allow in this workstream", for its
///   workstream and its session's role, from the ask it answered. Core keeps it as the host's
///   JSON; the host matches it.
/// - `agent_sessions_workstream`: a workstream's sessions, for its waiting asks.
const V13: &str = r#"
CREATE TABLE agent_asks (
  seq         INTEGER PRIMARY KEY,
  id          TEXT NOT NULL UNIQUE,
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  run_seq     INTEGER NOT NULL REFERENCES agent_runs (seq),
  ask_key     TEXT NOT NULL CHECK (length(CAST(ask_key AS BLOB)) BETWEEN 1 AND 256),
  kind        TEXT NOT NULL CHECK (kind IN ('permission', 'question')),
  what        TEXT NOT NULL CHECK (json_valid(what) AND json_extract(what, '$.ask') IS kind),
  rule        TEXT CHECK (rule IS NULL OR json_valid(rule)),
  asked_at    INTEGER NOT NULL,
  state_name  TEXT NOT NULL
              CHECK (state_name IN ('waiting', 'answered', 'withdrawn', 'expired')),
  answer      TEXT CHECK (answer IS NULL OR json_valid(answer)),
  answered_by TEXT CHECK (answered_by IN ('you', 'rule')),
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
CREATE INDEX agent_asks_waiting ON agent_asks (state_name, asked_at DESC, seq DESC)
  WHERE state_name = 'waiting';
CREATE INDEX agent_asks_of_session ON agent_asks (session_seq, state_name);
CREATE INDEX agent_asks_of_run ON agent_asks (run_seq, state_name);
CREATE TRIGGER agent_asks_never_change
BEFORE UPDATE OF seq, id, session_seq, run_seq, ask_key, kind, what, rule, asked_at ON agent_asks
BEGIN SELECT RAISE(ABORT, 'an ask is what was asked'); END;
CREATE TRIGGER agent_asks_end_once BEFORE UPDATE ON agent_asks WHEN OLD.state_name <> 'waiting'
BEGIN SELECT RAISE(ABORT, 'an ask ends once'); END;
CREATE TRIGGER agent_asks_stay BEFORE DELETE ON agent_asks
BEGIN SELECT RAISE(ABORT, 'an ask is kept'); END;

CREATE TABLE agent_rules (
  seq           INTEGER PRIMARY KEY,
  workstream_id TEXT NOT NULL REFERENCES workstreams (id),
  role          TEXT NOT NULL
                CHECK (role IN ('drafter', 'assistant', 'investigator', 'reviewer', 'coder')),
  rule          TEXT NOT NULL CHECK (json_valid(rule)),
  made_at       INTEGER NOT NULL,
  ask_seq       INTEGER NOT NULL UNIQUE REFERENCES agent_asks (seq)
) STRICT;
CREATE INDEX agent_rules_of ON agent_rules (workstream_id, role);
CREATE TRIGGER agent_rules_never_change BEFORE UPDATE ON agent_rules
BEGIN SELECT RAISE(ABORT, 'a rule is what it was made as'); END;

CREATE INDEX agent_sessions_workstream ON agent_sessions (workstream_id)
  WHERE workstream_id IS NOT NULL;
"#;

/// Version 14 (M6-core-propose): what the drafter flow needs, and the intake's change seq.
/// - `proposals.agent_session`: the session that made an agent's proposal, never changed; NULL
///   for yours, a playbook's and dev's. `proposals_by_agent` finds a session's open card of a
///   kind and target, which its next proposal revises.
/// - `revisions.agent_key`: the MCP call that made the revision; a repeat answers its proposal.
/// - `events.change_seq`: each insert and each new revision (an edit, a deletion) takes the next
///   value of `event_changes.last`, which only grows: kept apart from the events, so a seq never
///   comes again, even were the newest events dropped. The intake reads by it, so an edit after
///   it passed an event is read again. Existing events take their rowid, so the intake's cursor
///   (a rowid until now) stays where it was.
/// - `workstream_events_by_event`: an event's workstreams, for the intake.
/// - `agent_sessions_done_drafters`: a thread's Done drafters, newest first.
/// - `actions.orphaned_at`: when the action's bridge registration ended, NULL while it lasts;
///   set once, never changed or cleared. The daemon sets it as it forgets a bridge, and stops
///   every call about such an action: a bridge added back under the same id never saw it. The
///   history from before is marked here, at the migration's own time: an action whose bridge
///   has no row, or a row added after it was reserved.
const V14: &str = r#"
ALTER TABLE proposals ADD COLUMN agent_session INTEGER REFERENCES agent_sessions (seq);
CREATE INDEX proposals_by_agent ON proposals (agent_session, kind, target)
  WHERE agent_session IS NOT NULL;
CREATE TRIGGER proposals_agent_session_fixed BEFORE UPDATE OF agent_session ON proposals
BEGIN SELECT RAISE(ABORT, 'a proposal''s session never changes'); END;

ALTER TABLE revisions ADD COLUMN agent_key TEXT
  CHECK (agent_key IS NULL OR length(CAST(agent_key AS BLOB)) BETWEEN 1 AND 512);
CREATE UNIQUE INDEX revisions_by_agent_key ON revisions (agent_key) WHERE agent_key IS NOT NULL;

ALTER TABLE events ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;
UPDATE events SET change_seq = rowid;
CREATE UNIQUE INDEX events_by_change ON events (change_seq);
CREATE TABLE event_changes (
  only INTEGER PRIMARY KEY CHECK (only = 1),
  last INTEGER NOT NULL CHECK (last >= 0)
) STRICT;
INSERT INTO event_changes (only, last) VALUES (1, (SELECT coalesce(max(rowid), 0) FROM events));
CREATE TRIGGER event_changes_only_grow BEFORE UPDATE ON event_changes WHEN NEW.last <= OLD.last
BEGIN SELECT RAISE(ABORT, 'a change seq only grows'); END;
CREATE TRIGGER event_changes_stay BEFORE DELETE ON event_changes
BEGIN SELECT RAISE(ABORT, 'the change seq is kept'); END;

CREATE INDEX workstream_events_by_event ON workstream_events (event);
CREATE INDEX agent_sessions_done_drafters ON agent_sessions (thread, ended_at DESC, seq DESC)
  WHERE thread IS NOT NULL AND state_name = 'done';

ALTER TABLE actions ADD COLUMN orphaned_at INTEGER;
UPDATE actions SET orphaned_at = CAST(unixepoch('now', 'subsec') * 1000000000 AS INTEGER)
WHERE NOT EXISTS (SELECT 1 FROM bridges b
                  WHERE b.bridge_id = actions.bridge_id AND b.created_at <= actions.reserved_at);
CREATE TRIGGER actions_orphaned_once BEFORE UPDATE OF orphaned_at ON actions
WHEN OLD.orphaned_at IS NOT NULL AND NEW.orphaned_at IS NOT OLD.orphaned_at
BEGIN SELECT RAISE(ABORT, 'an action''s orphaning is never undone'); END;
"#;

/// Version 15 (M4-lapse-watch): `bridges.watched_since`, when the person last turned the bridge
/// on: its registration, then each turn of `enabled` from 0 to 1, never a daemon restart. A
/// scope's grace counts from the latest of its last complete report, its declaration and this,
/// so a source is never stale, nor a lapse begun, before it was watched; events from before it
/// are history. Existing bridges take their registration time. Keep each stored wake. If V14
/// counted from coverage ending before declaration, that early wake syncs the scope once
/// and schedules the rest of its grace.
const V15: &str = r#"
ALTER TABLE bridges ADD COLUMN watched_since INTEGER NOT NULL DEFAULT 0;
UPDATE bridges SET watched_since = created_at;
"#;

/// Version 16 (M6-core-wire). Settings start at the governor defaults. Removing even a
/// defaulted bridge invalidates old settings forms before another bridge can reuse its id.
/// The drafter reads one thread in ReplyRun order. Agent requests keep the host's wait key.
/// An expiry or delivery failure ends that wait permanently, even when a late bridge outcome
/// changes the public request (SPEC §13.3). Only those two ends need a separate snapshot.
const V16: &str = r#"
CREATE TABLE agent_settings (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  revision INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295),
  limits TEXT
) STRICT;
INSERT INTO agent_settings (singleton, revision) VALUES (1, 0);
CREATE TABLE agent_investigator_ask (
  bridge_id TEXT PRIMARY KEY REFERENCES bridges (bridge_id) ON DELETE CASCADE
) STRICT;
CREATE TRIGGER agent_settings_on_removal AFTER DELETE ON bridges
BEGIN
  -- At the maximum revision all puts already conflict. Removal must still work.
  UPDATE agent_settings SET revision = revision + 1 WHERE singleton = 1 AND revision < 4294967295;
END;

CREATE INDEX events_by_thread ON events (bridge_id, subject, occurred_at, id) WHERE deleted = 0;

ALTER TABLE requests ADD COLUMN agent_session TEXT REFERENCES agent_sessions (id);
ALTER TABLE requests ADD COLUMN agent_key TEXT
  CHECK ((agent_session IS NULL) = (agent_key IS NULL))
  CHECK (length(agent_key) = 64 AND agent_key NOT GLOB '*[^0-9a-f]*');
ALTER TABLE requests ADD COLUMN agent_ended_at INTEGER
  CHECK (agent_ended_at IS NULL OR agent_session IS NOT NULL);
ALTER TABLE requests ADD COLUMN agent_error TEXT
  CHECK (agent_error IS NULL OR agent_ended_at IS NOT NULL);
CREATE UNIQUE INDEX requests_agent_pending ON requests (agent_session, agent_key)
  WHERE agent_session IS NOT NULL AND state IN ('created', 'sent');
CREATE INDEX requests_agent_calls ON requests (agent_session, agent_key)
  WHERE agent_session IS NOT NULL;
CREATE TRIGGER requests_agent_binding BEFORE UPDATE OF agent_session, agent_key ON requests
WHEN NEW.agent_session IS NOT OLD.agent_session OR NEW.agent_key IS NOT OLD.agent_key
BEGIN SELECT RAISE(ABORT, 'a request keeps its session and key'); END;
CREATE TRIGGER requests_agent_end BEFORE UPDATE OF agent_ended_at, agent_error ON requests
WHEN OLD.agent_ended_at IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'a request keeps its first resolution'); END;
"#;

/// V17. A card belongs to the registration it was made for, before any attempt and
/// across every retry. Removal sets the mark once, regardless of the clock.
///
/// V16 kept only the current registration and the actions' marks. At upgrade an
/// orphaned action on any revision is conclusive. Otherwise require the card to
/// be strictly newer than the registration. A tie can retire a genuine card. A
/// replacement backdated by clock rollback to before an unattempted card cannot
/// be distinguished from its original registration.
const V17: &str = r#"
ALTER TABLE proposals ADD COLUMN orphaned INTEGER NOT NULL DEFAULT 0
  CHECK (orphaned = 0 OR (orphaned = 1 AND bridge_id IS NOT NULL));
UPDATE proposals SET orphaned = 1
 WHERE bridge_id IS NOT NULL AND (
   NOT EXISTS (SELECT 1 FROM bridges b WHERE b.bridge_id = proposals.bridge_id
               AND b.removing = 0 AND b.created_at < proposals.created_at)
   OR EXISTS (SELECT 1 FROM actions a WHERE a.proposal_id = proposals.id
              AND a.orphaned_at IS NOT NULL));
UPDATE actions SET orphaned_at = CAST(unixepoch('now', 'subsec') * 1000000000 AS INTEGER)
 WHERE orphaned_at IS NULL AND proposal_id IN (SELECT id FROM proposals WHERE orphaned = 1);

CREATE INDEX proposals_by_registration ON proposals (bridge_id, orphaned);
CREATE INDEX proposals_orphaned_waiting ON proposals (orphaned, seq)
  WHERE orphaned = 1 AND state_name IN
    ('pending', 'stale', 'deferred', 'hidden', 'counting_down', 'sending');
CREATE TRIGGER proposals_orphaned_once BEFORE UPDATE OF orphaned ON proposals
WHEN OLD.orphaned = 1 AND NEW.orphaned IS NOT 1
BEGIN SELECT RAISE(ABORT, 'a proposal stays with its original registration'); END;
CREATE TRIGGER approvals_require_registration BEFORE INSERT ON approvals
WHEN (SELECT orphaned FROM proposals WHERE id = NEW.proposal_id) = 1
BEGIN SELECT RAISE(ABORT, 'an orphaned proposal cannot be approved'); END;
CREATE TRIGGER actions_require_registration BEFORE INSERT ON actions
WHEN (SELECT orphaned FROM proposals WHERE id = NEW.proposal_id) = 1
BEGIN SELECT RAISE(ABORT, 'an orphaned proposal cannot be sent'); END;
"#;

/// V18. Attention settings, first run and one interval of Focus. The two eligibility
/// instants keep a change of schedule from inventing a briefing in the past.
/// People and context links leave with their source registration. Old events stay
/// searchable, so remember the last change at removal even across id reuse.
const V18: &str = r#"
CREATE TABLE attention (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  revision INTEGER NOT NULL DEFAULT 0 CHECK (revision BETWEEN 0 AND 4294967295),
  settings TEXT,
  settings_changed_at INTEGER,
  first_run_done_at INTEGER,
  morning_since INTEGER,
  evening_since INTEGER,
  focus_start INTEGER,
  focus_end INTEGER,
  CHECK ((focus_start IS NULL AND focus_end IS NULL) OR
         (focus_start IS NOT NULL AND focus_end IS NOT NULL AND focus_start < focus_end))
) STRICT;
INSERT INTO attention (singleton) VALUES (1);

CREATE TABLE attention_people (
  position INTEGER PRIMARY KEY,
  bridge_id TEXT NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  actor_id TEXT NOT NULL,
  actor TEXT NOT NULL,
  UNIQUE (bridge_id, actor_id)
) STRICT;

CREATE TABLE attention_sources (
  proposal_id TEXT NOT NULL REFERENCES proposals (id),
  position INTEGER NOT NULL,
  bridge_id TEXT NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  event_id TEXT NOT NULL,
  PRIMARY KEY (proposal_id, position)
) STRICT;
CREATE INDEX attention_by_bridge ON attention_sources (bridge_id);
CREATE INDEX commitments_by_due ON commitments (workstream_id, due) WHERE due IS NOT NULL;
CREATE TABLE attention_detached (
  bridge_id TEXT PRIMARY KEY,
  last_change INTEGER NOT NULL
) STRICT;
-- SPEC §10.2 refreshes metadata on a duplicate without taking a change
-- sequence. Remember only those old events seen again on this registration.
CREATE TABLE attention_refreshed (
  bridge_id TEXT NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  event_id TEXT NOT NULL,
  PRIMARY KEY (bridge_id, event_id)
) STRICT;
CREATE TRIGGER attention_duplicate AFTER UPDATE OF event ON events
WHEN NEW.change_seq = OLD.change_seq AND NEW.change_seq <=
  (SELECT last_change FROM attention_detached WHERE bridge_id = NEW.bridge_id)
BEGIN
  INSERT OR IGNORE INTO attention_refreshed (bridge_id, event_id)
    SELECT bridge_id, NEW.id FROM bridges WHERE bridge_id = NEW.bridge_id AND removing = 0;
END;
CREATE TRIGGER attention_on_removal AFTER DELETE ON bridges
BEGIN
  UPDATE attention SET revision = revision + 1 WHERE singleton = 1 AND revision < 4294967295;
  INSERT INTO attention_detached (bridge_id, last_change)
    VALUES (OLD.bridge_id, (SELECT last FROM event_changes WHERE only = 1))
    ON CONFLICT (bridge_id) DO UPDATE SET last_change = excluded.last_change;
END;

-- V17 retained events even when their registration was gone. Fence off all
-- such sequences, including for contexts created after a future re-add.
-- For a present registration we only know the clock. A revision strictly
-- before registration might have been refreshed later without a new seq.
INSERT INTO attention_detached (bridge_id, last_change)
SELECT e.bridge_id, max(e.change_seq) FROM events e
LEFT JOIN bridges b ON b.bridge_id = e.bridge_id AND b.removing = 0
WHERE b.bridge_id IS NULL OR e.revised_at < b.created_at
GROUP BY e.bridge_id;

-- Clock order need not match sequence order. Preserve current events below
-- the barrier as well as genuine duplicates reported by this registration.
INSERT INTO attention_refreshed (bridge_id, event_id)
SELECT e.bridge_id, e.id FROM attention_detached d
JOIN bridges b ON b.bridge_id = d.bridge_id AND b.removing = 0
JOIN events e ON e.bridge_id = d.bridge_id AND e.change_seq <= d.last_change
WHERE max(e.received_at, e.revised_at, e.seen_at) >= b.created_at;

-- As in proposals.get, a manual edit inherits the last revision with context.
-- Apply the same source test as a new packet, and never reattach a packet
-- that predates this registration. Future removals use the cascade and seq.
INSERT INTO attention_sources (proposal_id, position, bridge_id, event_id)
SELECT p.id, j.key, b.bridge_id, e.id FROM proposals p
JOIN revisions r ON r.proposal_id = p.id AND r.n =
  (SELECT n FROM revisions WHERE proposal_id = p.id AND n <= p.revision
     AND packet IS NOT NULL ORDER BY n DESC LIMIT 1)
JOIN json_each(r.context, '$.events') j
JOIN bridges b ON b.bridge_id = json_extract(j.value, '$.bridge') AND b.removing = 0
JOIN events e ON e.bridge_id = b.bridge_id AND e.id = json_extract(j.value, '$.event.id')
LEFT JOIN attention_detached d ON d.bridge_id = e.bridge_id
LEFT JOIN attention_refreshed f ON f.bridge_id = e.bridge_id AND f.event_id = e.id
WHERE p.orphaned = 0 AND r.created_at >= b.created_at
  AND (e.change_seq > coalesce(d.last_change, 0) OR f.event_id IS NOT NULL);
"#;

/// V19. A briefing keeps the period it started with. Its lists are read live.
/// An exact instant and a local date are separate guards against repeat display.
/// Keep app calls by instant so a later call cannot obscure the last before
/// midnight, even after a change of time zone.
const V19: &str = r#"
CREATE TABLE app_actions (at INTEGER PRIMARY KEY) STRICT;
CREATE TABLE briefing_slots (
  kind TEXT NOT NULL CHECK (kind IN ('morning', 'end_of_day')),
  at INTEGER NOT NULL,
  local_date TEXT NOT NULL,
  since INTEGER NOT NULL CHECK (since <= at),
  seen_at INTEGER,
  seen_on TEXT,
  PRIMARY KEY (kind, at),
  CHECK ((seen_at IS NULL) = (seen_on IS NULL))
) STRICT;
CREATE UNIQUE INDEX briefings_seen_day ON briefing_slots (kind, seen_on)
  WHERE seen_on IS NOT NULL;

-- Earlier closed watches cannot be recovered from the current scope list.
CREATE TABLE scope_watches (
  seq INTEGER PRIMARY KEY,
  bridge_id TEXT NOT NULL,
  scope TEXT NOT NULL,
  from_at INTEGER NOT NULL,
  fresh_at_close INTEGER,
  until INTEGER CHECK (until IS NULL OR until >= from_at)
) STRICT;
CREATE UNIQUE INDEX scope_watches_open ON scope_watches (bridge_id, scope) WHERE until IS NULL;
CREATE INDEX scope_watches_ended ON scope_watches (until) WHERE until IS NOT NULL;
INSERT INTO scope_watches (bridge_id, scope, from_at)
SELECT b.bridge_id, s.scope, max(b.watched_since, s.declared_at)
FROM bridges b JOIN scopes s ON s.bridge_id = b.bridge_id
WHERE b.enabled = 1 AND b.removing = 0;

CREATE INDEX briefing_needs ON proposals (created_at DESC, seq DESC) WHERE needs_you = 1;
-- Canonical UTC times sort chronologically without the final Z, including
-- a whole second just before its first fraction. state_at can be a restore.
CREATE INDEX briefing_sent ON proposals (rtrim(json_extract(state, '$.at'), 'Z'), seq)
  WHERE state_name = 'sent';
CREATE INDEX briefing_arrivals ON events (received_at) WHERE deleted = 0;
CREATE INDEX briefing_changes ON workstream_events (arrived_at, event, workstream_id);
CREATE INDEX briefing_promises ON commitments (due, created_at, id) WHERE due IS NOT NULL;
CREATE INDEX briefing_waits ON watches (created_at, id)
  WHERE ended IS NULL AND workstream_id IS NOT NULL AND json_type(watch, '$.by') = 'object';
CREATE INDEX briefing_coverage ON scan_reports (bridge_id, scope, window_to, window_from) WHERE status = 'complete';
CREATE INDEX briefing_lapses ON lapses (from_at, seq) WHERE scope IS NULL;
"#;

/// V20. Event revisions give a target's edits a strict order even when clock readings tie.
/// At creation the proposal already has its target and revision number, and the immutable
/// revision row follows inside the transaction. Later the revision row comes first and
/// the proposal adopts it together with any new target. The first observation of an
/// absent target is still revision 1. Only a replacement makes the card stale.
/// Existing current revisions are backfilled by `proposals::upgrade_targets`.
const V20: &str = r#"
CREATE TABLE proposal_targets (
  proposal_id    TEXT NOT NULL,
  n              INTEGER NOT NULL,
  target         TEXT NOT NULL,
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
"#;

/// V21. Scope membership can grant authority only for the registration
/// that observed it. V20 has no registration identity per membership.
/// Even a refreshed event cannot attest to every scope, subject or place
/// in its history. Keep that evidence only for restrictive decisions until
/// a report confirms the exact tuple. No clock comparison can do that.
/// A registration also starts clear of reports received while absent.
const V21: &str = r#"
ALTER TABLE target_scopes ADD COLUMN proven INTEGER NOT NULL DEFAULT 0 CHECK (proven IN (0,1));
CREATE INDEX proven_targets ON target_scopes (bridge_id, ref, role) WHERE proven=1;
CREATE TRIGGER clear_scopes_on_registration AFTER INSERT ON bridges
BEGIN
  DELETE FROM target_scopes WHERE bridge_id=NEW.bridge_id;
END;
"#;

/// V22. One opaque version for all of Settings → Autonomy. The prefix
/// belongs to this database, independent of credentials and wall time.
/// Rotate before the next increment could overflow. No registration or
/// rule write (including a legacy one) can commit without invalidating
/// the previous snapshot. Several increments in one transaction are fine.
const V22: &str = r#"
CREATE TABLE autonomy_revision (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  prefix BLOB NOT NULL CHECK (length(prefix) = 16),
  counter INTEGER NOT NULL CHECK (counter >= 0)
);
INSERT INTO autonomy_revision VALUES (1, randomblob(16), 0);
CREATE TRIGGER rotate_autonomy AFTER UPDATE OF counter ON autonomy_revision
WHEN NEW.counter >= 9223372036854775807
BEGIN
  UPDATE autonomy_revision SET prefix = randomblob(16), counter = 0;
END;

CREATE TRIGGER autonomy_registration_added AFTER INSERT ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_removed AFTER DELETE ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
-- update_bridge replaces the environment together with the command,
-- even if the command itself is identical. Heard times are unrelated.
CREATE TRIGGER autonomy_registration_edited
AFTER UPDATE OF name, mode, program, path, args, cwd, url ON bridges
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_registration_state AFTER UPDATE OF enabled, removing ON bridges
WHEN OLD.enabled <> NEW.enabled OR OLD.removing <> NEW.removing
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;

CREATE TRIGGER autonomy_hello_added AFTER INSERT ON hellos
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_hello_removed AFTER DELETE ON hellos
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
-- Compare the whole declarations, including labels, schemas and checks.
-- Status messages, heartbeats and request limits do not change consent.
CREATE TRIGGER autonomy_hello_changed AFTER UPDATE OF hello ON hellos
WHEN OLD.hello <> NEW.hello AND
  json_extract(OLD.hello, '$.protocol', '$.bridge', '$.base_url', '$.system',
               '$.account', '$.action_kinds', '$.scopes') IS NOT
  json_extract(NEW.hello, '$.protocol', '$.bridge', '$.base_url', '$.system',
               '$.account', '$.action_kinds', '$.scopes')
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
"#;

/// V23. Only item identities live here. A NULL generation on a registered
/// bridge denotes its legacy item. A registration epoch also distinguishes
/// two otherwise identical legacy rows and changes reversed during a prompt.
const V23: &str = r#"
ALTER TABLE bridges ADD COLUMN keyring_generation TEXT;
ALTER TABLE bridges ADD COLUMN keyring_epoch BLOB;
UPDATE bridges SET keyring_epoch = randomblob(16);

-- Allocation and retirement each own one journal row. Keep the high water
-- mark even after the last delete. The journal outlives its registration.
CREATE TABLE keyring_sequence (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  issued INTEGER NOT NULL CHECK (issued >= 0),
  pending INTEGER NOT NULL CHECK (pending BETWEEN 0 AND 1024)
) STRICT;
INSERT INTO keyring_sequence VALUES (1, 0, 0);
CREATE TABLE keyring_journal (
  seq INTEGER PRIMARY KEY,
  bridge_id TEXT NOT NULL,
  generation TEXT,
  state TEXT NOT NULL CHECK (state IN ('staged', 'lost', 'retired')),
  CHECK (generation IS NOT NULL OR state = 'retired')
) STRICT;
CREATE INDEX keyring_by_state ON keyring_journal (state, seq);
CREATE INDEX keyring_by_bridge ON keyring_journal (bridge_id, state);
CREATE TRIGGER keyring_drained AFTER DELETE ON keyring_journal
BEGIN UPDATE keyring_sequence SET pending = pending - 1; END;

-- A concurrent registration beats all other stages for this absent id.
-- Their writes might still be running, so don't retire them yet.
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
"#;

/// V24. V17 also fences off a previous sender on the same registration.
/// Preserve the reason for Restore, without storing any account details.
/// V23 has only the last hello. It is the baseline for future comparisons,
/// not evidence of who approved earlier work. Leave that work intact.
const V24: &str = r#"
-- An edit can invalidate the declaration without changing registration.
-- Keep just the previous identity until a fresh declaration, even across
-- several edits. A bridge with no previous hello needs no baseline.
CREATE TABLE awaiting_hello (
  bridge_id TEXT PRIMARY KEY REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  system TEXT NOT NULL,
  account TEXT
) STRICT;

ALTER TABLE proposals ADD COLUMN sender_changed INTEGER NOT NULL DEFAULT 0
  CHECK (sender_changed = 0 OR (sender_changed = 1 AND orphaned = 1));
CREATE TRIGGER proposals_sender_once BEFORE UPDATE OF sender_changed ON proposals
WHEN OLD.sender_changed = 1 AND NEW.sender_changed IS NOT 1
BEGIN SELECT RAISE(ABORT, 'a proposal cannot return to its old sender'); END;
"#;

/// V25. Only a database opened directly from before V24 needs the review.
/// The old rule remains as history after a decision. Empty scope denotes
/// the base rule (a ScopeId is never empty). No row here grants authority.
const V25: &str = r#"
CREATE TABLE autonomy_review (
  bridge_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  scope TEXT NOT NULL,
  level TEXT NOT NULL CHECK (level IN ('auto','countdown')),
  seconds INTEGER,
  confirmed INTEGER NOT NULL,
  set_at INTEGER NOT NULL,
  pending INTEGER NOT NULL CHECK (pending IN (0,1)),
  PRIMARY KEY (bridge_id, kind, scope)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER retire_autonomy_review AFTER DELETE ON bridges
BEGIN
  UPDATE autonomy_review SET pending = 0 WHERE bridge_id = OLD.bridge_id AND pending = 1;
END;
ALTER TABLE proposals ADD COLUMN upgrade_review INTEGER NOT NULL DEFAULT 0
  CHECK (upgrade_review = 0 OR (upgrade_review = 1 AND orphaned = 1 AND sender_changed = 0));
CREATE TRIGGER proposals_review_once BEFORE UPDATE OF upgrade_review ON proposals
WHEN OLD.upgrade_review = 1 AND NEW.upgrade_review IS NOT 1
BEGIN SELECT RAISE(ABORT, 'a proposal stays with its original approval'); END;
"#;

/// V26. Acknowledgment belongs to an arrival on one workstream. The old
/// looked_at cannot prove which rows were displayed, so leave every link
/// unread until explicitly acknowledged. Keep looked_at for display.
const V26: &str = r#"
ALTER TABLE workstream_events ADD COLUMN looked_revision INTEGER CHECK (looked_revision > 0);
DROP INDEX workstream_events_by_arrival;
CREATE INDEX workstream_events_unread
  ON workstream_events (workstream_id, arrived_at, occurred_at, event)
  WHERE looked_revision IS NULL;
"#;

/// V27. Only explicit creations have a replay key. Legacy links have no
/// selected source. Their event history and last-seen lookup are unchanged.
const V27: &str = r#"
ALTER TABLE workstreams ADD COLUMN goal TEXT;
ALTER TABLE workstreams ADD COLUMN priority TEXT CHECK (priority IN ('high','normal','low'));
ALTER TABLE workstreams ADD COLUMN create_key TEXT;
ALTER TABLE workstreams ADD COLUMN create_digest BLOB;
CREATE UNIQUE INDEX workstreams_by_create_key ON workstreams (create_key)
  WHERE create_key IS NOT NULL;

-- No clock comparisons. V26 uses the existing registration and V18
-- detachment barriers as a baseline. Subsequent registrations and sender
-- changes get a fresh identity, also stamped on duplicate observations.
ALTER TABLE bridges ADD COLUMN link_source BLOB NOT NULL DEFAULT X'';
CREATE TRIGGER workstream_registration AFTER INSERT ON bridges
BEGIN
  UPDATE bridges SET link_source=randomblob(16) WHERE bridge_id=NEW.bridge_id;
END;
ALTER TABLE events ADD COLUMN link_source BLOB DEFAULT X'';

-- Keep the selection even after deletion. Never take the replacement's
-- URL or fields for a historical chip.
ALTER TABLE workstream_links ADD COLUMN source_bridge TEXT;
ALTER TABLE workstream_links ADD COLUMN source_identity BLOB;
ALTER TABLE workstream_links ADD COLUMN source_label TEXT;
"#;

/// V28. The panel is one explicitly designated session. Neither role nor age identifies
/// it. Receipts survive transcript trimming. Only a pending turn needs its evidence table.
const V28: &str = r#"
CREATE TABLE assistant_panel (
  singleton INTEGER PRIMARY KEY CHECK(singleton=1),
  session_seq INTEGER NOT NULL UNIQUE REFERENCES agent_sessions(seq)
) STRICT;
CREATE TRIGGER assistant_panel_stays BEFORE DELETE ON assistant_panel
BEGIN SELECT RAISE(ABORT, 'the panel is permanent'); END;
CREATE TRIGGER assistant_panel_fixed BEFORE UPDATE ON assistant_panel
BEGIN SELECT RAISE(ABORT, 'the panel is fixed'); END;

CREATE TABLE assistant_receipts (
  key_hash BLOB PRIMARY KEY CHECK(length(key_hash)=32),
  digest BLOB NOT NULL CHECK(length(digest)=32),
  question_n INTEGER NOT NULL UNIQUE CHECK(question_n>0),
  accepted_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE TRIGGER assistant_receipt_fixed BEFORE UPDATE ON assistant_receipts
BEGIN SELECT RAISE(ABORT, 'an accepted turn is immutable'); END;
CREATE TRIGGER assistant_receipt_stays BEFORE DELETE ON assistant_receipts
BEGIN SELECT RAISE(ABORT, 'an accepted turn is kept'); END;

CREATE TABLE assistant_details (
  session_seq INTEGER NOT NULL REFERENCES assistant_panel(session_seq),
  n INTEGER NOT NULL,
  detail TEXT NOT NULL CHECK(json_extract(detail,'$.n') IS n),
  PRIMARY KEY(session_seq,n),
  FOREIGN KEY(session_seq,n) REFERENCES agent_entries(session_seq,n) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE assistant_pending (
  singleton INTEGER PRIMARY KEY CHECK(singleton=1) REFERENCES assistant_panel(singleton),
  question_n INTEGER NOT NULL REFERENCES assistant_receipts(question_n),
  mode TEXT NOT NULL CHECK(mode IN ('question','review','simple')),
  citations TEXT NOT NULL,
  run_seq INTEGER REFERENCES agent_runs(seq),
  words_n INTEGER CHECK(words_n IS NULL OR (words_n=question_n+1 AND run_seq IS NOT NULL))
) STRICT;
"#;

/// V29. Suggestions have no action revision. Even setting the same deferral twice
/// is two decisions, including on a clock tie. Neither Activity nor a transcript
/// entry owns a receipt.
const V29: &str = r#"
ALTER TABLE proposals ADD COLUMN suggestion_generation INTEGER NOT NULL DEFAULT 0
  CHECK(suggestion_generation>=0);
CREATE TRIGGER suggestion_decision AFTER UPDATE OF state, state_name, deferred_until,
  suggestion, suggestion_key ON proposals WHEN OLD.suggestion IS NOT NULL
BEGIN
  UPDATE proposals SET suggestion_generation=OLD.suggestion_generation+1 WHERE seq=OLD.seq;
END;
CREATE INDEX pending_suggestions ON proposals(state_name,seq) WHERE suggestion IS NOT NULL
  AND state_name='pending';

CREATE TABLE suggestion_deferrals (
  seq INTEGER PRIMARY KEY,
  id TEXT NOT NULL UNIQUE,
  key_hash BLOB NOT NULL UNIQUE CHECK(length(key_hash)=32),
  digest BLOB NOT NULL CHECK(length(digest)=32),
  at INTEGER NOT NULL,
  until INTEGER NOT NULL CHECK(until>at),
  members INTEGER NOT NULL CHECK(members BETWEEN 1 AND 50),
  status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','undone','expired'))
) STRICT;
CREATE TABLE suggestion_members (
  receipt INTEGER NOT NULL REFERENCES suggestion_deferrals(seq),
  position INTEGER NOT NULL CHECK(position BETWEEN 0 AND 49),
  proposal_id TEXT NOT NULL REFERENCES proposals(id),
  item TEXT NOT NULL CHECK(json_extract(item,'$.id') IS proposal_id),
  generation INTEGER NOT NULL CHECK(generation>0),
  PRIMARY KEY(receipt, position),
  UNIQUE(receipt, proposal_id)
) STRICT, WITHOUT ROWID;
"#;

/// V30. The newest source time of a head report on this registration.
/// A null SHA is a tie between different heads. Keep the first contrary
/// evidence on each affected revision even when the head later returns.
const V30: &str = r#"
CREATE TABLE change_heads (
  bridge_id   TEXT NOT NULL REFERENCES bridges(bridge_id) ON DELETE CASCADE,
  subject     TEXT NOT NULL,
  link_source BLOB NOT NULL,
  occurred_at INTEGER NOT NULL,
  sha         TEXT,
  seen_at     INTEGER NOT NULL,
  last_other_at INTEGER,
  PRIMARY KEY (bridge_id, subject)
) STRICT;
CREATE TABLE proposal_heads (
  proposal_id TEXT NOT NULL,
  n           INTEGER NOT NULL,
  sha         TEXT NOT NULL,
  fetched_at  INTEGER NOT NULL,
  changed_at  INTEGER,
  found       TEXT,
  stale_at    INTEGER,
  PRIMARY KEY (proposal_id,n),
  FOREIGN KEY (proposal_id,n) REFERENCES revisions(proposal_id,n)
) STRICT;
CREATE INDEX proposals_on_change ON proposals(bridge_id,target)
  WHERE kind IN ('change.comment','change.approve') AND orphaned=0;
"#;

/// V31. Only explicitly connected projects. The directory is visible
/// with Decide. The daemon's opaque local repository identity never is.
const V31: &str = r#"
CREATE TABLE review_projects (
  bridge_id   TEXT NOT NULL REFERENCES bridges(bridge_id) ON DELETE CASCADE,
  project     TEXT NOT NULL,
  link_source BLOB NOT NULL,
  id          TEXT NOT NULL UNIQUE,
  directory   TEXT NOT NULL,
  repository  BLOB NOT NULL CHECK(length(repository)=32),
  PRIMARY KEY (bridge_id, project)
) STRICT;

CREATE TRIGGER review_mapping_fixed BEFORE UPDATE ON review_projects
BEGIN SELECT RAISE(ABORT, 'disconnect before connecting again'); END;
CREATE TRIGGER review_sender_changed AFTER UPDATE OF link_source ON bridges
WHEN NEW.link_source IS NOT OLD.link_source
BEGIN DELETE FROM review_projects WHERE bridge_id=OLD.bridge_id; END;

CREATE TRIGGER review_connected AFTER INSERT ON review_projects
BEGIN UPDATE autonomy_revision SET counter=counter+1; END;
CREATE TRIGGER review_disconnected AFTER DELETE ON review_projects
BEGIN UPDATE autonomy_revision SET counter=counter+1; END;

-- Complements V22's action, scope and account declaration check.
CREATE TRIGGER autonomy_requests_changed AFTER UPDATE OF hello ON hellos
WHEN OLD.hello <> NEW.hello AND
  json_extract(OLD.hello, '$.request_kinds') IS NOT json_extract(NEW.hello, '$.request_kinds')
BEGIN UPDATE autonomy_revision SET counter=counter+1; END;
"#;

/// V32. No inferred grants from old events. Only a newly inserted review
/// request can be stamped for triage. Its change sequence names that
/// generation even if a subsequent edit gets a different sequence.
const V32: &str = r#"
ALTER TABLE review_projects ADD COLUMN connected_at INTEGER;

CREATE TABLE review_intake (
  seq INTEGER PRIMARY KEY,
  bridge_id TEXT NOT NULL,
  subject TEXT NOT NULL,
  link_source BLOB NOT NULL,
  mapping TEXT NOT NULL,
  event_id TEXT NOT NULL,
  revision INTEGER NOT NULL,
  scope TEXT NOT NULL,
  occurred_at INTEGER NOT NULL,
  sha TEXT,
  workstream TEXT,
  stage TEXT NOT NULL CHECK(stage IN
    ('intake','work','waiting','ready','stale','failed','expired')),
  object_id TEXT REFERENCES requests(request_id),
  diff_id TEXT REFERENCES requests(request_id),
  waiting TEXT UNIQUE REFERENCES requests(request_id),
  UNIQUE(bridge_id,subject),
  CHECK((stage='waiting')=(waiting IS NOT NULL))
) STRICT;
CREATE INDEX reviews_by_stage ON review_intake(stage,seq);
CREATE INDEX reviews_by_scope ON review_intake(bridge_id,scope);
CREATE INDEX reviews_by_mapping ON review_intake(mapping);
CREATE INDEX reviews_by_event ON review_intake(bridge_id,event_id);
CREATE INDEX review_answers ON events(bridge_id,subject,occurred_at)
  WHERE deleted=0 AND json_extract(event,'$.actor.is_me')=1;
CREATE INDEX review_capacity ON requests(bridge_id) WHERE state IN ('created','sent');

-- On any first settlement the sweeper / outcome writer makes work
-- discoverable. A later public correction never reopens that wait.
CREATE TRIGGER review_settlement AFTER UPDATE OF state ON requests
WHEN OLD.state IN ('created','sent') AND NEW.state NOT IN ('created','sent')
BEGIN
  UPDATE review_intake SET waiting=NULL,stage=CASE
    WHEN NEW.state='expired' OR NEW.finished_at>=NEW.deadline THEN 'expired'
    WHEN NEW.state='completed' AND NEW.result_valid=1 THEN 'work'
    ELSE 'failed' END WHERE waiting=NEW.request_id;
END;

-- Dropping a grant, even briefly, is final for this generation.
CREATE TRIGGER review_off AFTER UPDATE OF enabled,removing ON bridges
WHEN NEW.enabled=0 OR NEW.removing=1
BEGIN DELETE FROM review_intake WHERE bridge_id=OLD.bridge_id; END;
CREATE TRIGGER review_unmapped AFTER DELETE ON review_projects
BEGIN DELETE FROM review_intake WHERE mapping=OLD.id; END;
CREATE TRIGGER review_no_hello AFTER DELETE ON hellos
BEGIN DELETE FROM review_intake WHERE bridge_id=OLD.bridge_id; END;
CREATE TRIGGER review_no_scope AFTER DELETE ON scopes
BEGIN DELETE FROM review_intake WHERE bridge_id=OLD.bridge_id AND scope=OLD.scope; END;
-- A metadata refresh can move an event without changing its revision.
CREATE TRIGGER review_edited AFTER UPDATE OF event ON events
WHEN OLD.kind='change.review_requested' AND
 (NEW.change_seq<>OLD.change_seq OR NEW.subject<>OLD.subject
  OR NEW.scope IS NOT OLD.scope OR NEW.occurred_at<>OLD.occurred_at
  OR NEW.link_source IS NOT OLD.link_source
  OR json_extract(NEW.event,'$.actor.is_me')=1
  OR json_extract(NEW.event,'$.actor.id') IS NOT json_extract(OLD.event,'$.actor.id')
  OR json_extract(NEW.event,'$.fields.head_sha') IS NOT json_extract(OLD.event,'$.fields.head_sha'))
BEGIN UPDATE review_intake SET stage='stale',waiting=NULL
  WHERE bridge_id=OLD.bridge_id AND event_id=OLD.id; END;
"#;

/// V33. Intake follows the latest request. The receipt for each claimed
/// generation outlives the mapping, the intake row and checkout cleanup.
const V33: &str = r#"
ALTER TABLE review_intake ADD COLUMN claimed INTEGER NOT NULL DEFAULT 0 CHECK(claimed IN (0,1));
CREATE INDEX reviews_unclaimed ON review_intake(stage,seq) WHERE claimed=0;
CREATE INDEX agent_native ON agent_sessions(claude);
CREATE TABLE review_sessions (
 generation INTEGER PRIMARY KEY CHECK(generation>0),
 session_id TEXT NOT NULL UNIQUE REFERENCES agent_sessions(id),
 binding TEXT NOT NULL CHECK(json_valid(binding)),
 settings TEXT NOT NULL CHECK(json_valid(settings)),
 phase TEXT NOT NULL CHECK(phase IN ('preparing','creating','queued','started','cleanup','closed','uncertain')),
 owner BLOB CHECK(length(owner) BETWEEN 1 AND 16384),
 receipt BLOB CHECK(length(receipt) BETWEEN 1 AND 16384),
 run TEXT UNIQUE REFERENCES agent_runs(run_id),
 ledger TEXT UNIQUE REFERENCES agent_ledger(run_id),
 CHECK((run IS NULL)=(ledger IS NULL)),
 CHECK(receipt IS NULL OR owner IS NOT NULL),
 CHECK(phase NOT IN ('queued','started') OR receipt IS NOT NULL),
 CHECK(phase NOT IN ('creating','cleanup') OR owner IS NOT NULL),
 CHECK(phase NOT IN ('preparing','creating','queued') OR run IS NULL),
 CHECK(phase!='started' OR run IS NOT NULL)
) STRICT;
CREATE INDEX review_recovery ON review_sessions(session_id)
 WHERE phase IN ('preparing','creating','queued','started','cleanup');
CREATE TRIGGER review_native_reserved BEFORE INSERT ON agent_sessions
WHEN EXISTS(SELECT 1 FROM agent_sessions s JOIN review_sessions r ON s.id=r.session_id
            WHERE s.claude=NEW.claude)
BEGIN SELECT RAISE(ABORT,'reserved review identity'); END;
CREATE TRIGGER review_binding_fixed BEFORE UPDATE OF generation,session_id,binding,settings ON review_sessions
BEGIN SELECT RAISE(ABORT,'fixed review binding'); END;
"#;

/// V34. Completion identity must survive cleanup, transcript trimming
/// and changes to individual cards. No review is completed by migration.
const V34: &str = r#"
CREATE TABLE review_completions (
 generation INTEGER PRIMARY KEY REFERENCES review_sessions(generation),
 digest BLOB NOT NULL CHECK(length(digest)=32),
 proposals TEXT NOT NULL CHECK(json_valid(proposals) AND json_type(proposals)='array'
     AND json_array_length(proposals)<=20)
) STRICT;
CREATE INDEX review_closed ON events(bridge_id, subject, link_source, occurred_at)
 WHERE deleted=0 AND kind GLOB 'change.*' AND (kind IN ('change.closed','change.merged')
 OR json_extract(event,'$.fields.state') IN ('closed','merged'));
"#;

/// V35. One wait per automatic review. A POST may race a comment before
/// the bridge confirms delivery. Keep only the latest candidate's identity
/// for that call, never an event log. General watches have no review_bridge.
const V35: &str = r#"
ALTER TABLE watches ADD COLUMN review_bridge TEXT;
ALTER TABLE watches ADD COLUMN review_key TEXT REFERENCES actions(idempotency_key);
ALTER TABLE watches ADD COLUMN review_source BLOB;
ALTER TABLE watches ADD COLUMN review_posted INTEGER;
CREATE INDEX review_watching ON watches(review_bridge,subject,review_source)
 WHERE review_bridge IS NOT NULL AND ended IS NULL;

ALTER TABLE review_completions ADD COLUMN watch_key TEXT REFERENCES actions(idempotency_key);
-- A review which already posted before upgrade must not rearm on a later card.
UPDATE review_completions AS c SET watch_key=(
 SELECT a.idempotency_key FROM json_each(c.proposals) p
 CROSS JOIN actions a ON a.proposal_id=p.value
 JOIN revisions r ON r.proposal_id=a.proposal_id AND r.n=a.revision
 JOIN review_sessions j ON j.generation=c.generation
 WHERE a.state='succeeded' AND json_type(r.payload,'$.position')='object'
 AND json_extract(r.payload,'$.in_reply_to') IS NULL
 AND json_extract(r.payload,'$.change')=json_extract(j.binding,'$.key.change')
 ORDER BY a.rowid LIMIT 1);

CREATE TABLE review_posts (
 action_key TEXT PRIMARY KEY,
 call INTEGER NOT NULL,
 generation INTEGER NOT NULL REFERENCES review_sessions(generation),
 bridge_id TEXT NOT NULL,
 source BLOB NOT NULL,
 subject TEXT NOT NULL,
 posted_at INTEGER NOT NULL,
 through_seq INTEGER NOT NULL,
 candidate INTEGER REFERENCES events(rowid),
 candidate_seq INTEGER,
 FOREIGN KEY (action_key,call) REFERENCES action_calls(idempotency_key,n)
) STRICT;
CREATE INDEX review_posts_by_change ON review_posts(bridge_id,subject,source);
CREATE INDEX review_posts_by_generation ON review_posts(generation);
"#;

/// V36. A sent message may enter the queue only on first observation.
/// Existing messages remain history. No prompt or answer is journalled.
const V36: &str = r#"
-- V27 used the empty blob for registrations already present on upgrade.
-- Give each such registration its own stable private projection identity.
CREATE TABLE commitment_alias (
 bridge_id TEXT PRIMARY KEY REFERENCES bridges ON DELETE CASCADE,
 registration BLOB NOT NULL CHECK(length(registration)=16)
) STRICT;
INSERT INTO commitment_alias SELECT bridge_id,randomblob(16) FROM bridges WHERE length(link_source)=0;

-- Freeze legacy source-less links once. No replacement may inherit one.
CREATE INDEX commitment_system ON hellos(json_extract(hello,'$.system'));
CREATE TABLE commitment_legacy (
 ref TEXT NOT NULL,workstream_id TEXT NOT NULL,
 bridge_id TEXT NOT NULL REFERENCES bridges ON DELETE CASCADE,
 registration BLOB NOT NULL,system TEXT NOT NULL,
 PRIMARY KEY(ref,workstream_id),
 FOREIGN KEY(ref,workstream_id) REFERENCES workstream_links(ref,workstream_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX commitment_legacy_system ON commitment_legacy(system,bridge_id);
CREATE INDEX commitment_legacy_bridge ON commitment_legacy(bridge_id);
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
-- An older unqualified link also needs a surviving, unambiguous subject
-- observation and no recorded loss of sender continuity.
INSERT INTO commitment_legacy
 SELECT o.* FROM commitment_owners o JOIN bridges b ON b.bridge_id=o.bridge_id
 WHERE NOT EXISTS(SELECT 1 FROM attention_detached WHERE bridge_id=o.bridge_id)
  AND EXISTS(SELECT 1 FROM events e WHERE e.subject=o.ref AND e.deleted=0)
  AND NOT EXISTS(SELECT 1 FROM events e WHERE e.subject=o.ref
   AND (e.bridge_id<>b.bridge_id OR e.link_source IS NOT b.link_source));
CREATE TRIGGER commitment_link AFTER INSERT ON workstream_links WHEN NEW.source_bridge IS NULL
BEGIN
 INSERT INTO commitment_legacy SELECT * FROM commitment_owners WHERE ref=NEW.ref AND workstream_id=NEW.workstream_id;
END;
CREATE TRIGGER commitment_competitor AFTER INSERT ON hellos
BEGIN DELETE FROM commitment_legacy WHERE system=json_extract(NEW.hello,'$.system') AND bridge_id<>NEW.bridge_id; END;
CREATE TRIGGER commitment_switch AFTER UPDATE OF hello ON hellos
WHEN json_extract(NEW.hello,'$.system') IS NOT json_extract(OLD.hello,'$.system')
BEGIN DELETE FROM commitment_legacy WHERE system=json_extract(NEW.hello,'$.system') AND bridge_id<>NEW.bridge_id; END;

CREATE TABLE commitment_runs (
 run TEXT PRIMARY KEY REFERENCES agent_ledger(run_id),
 digest BLOB NOT NULL CHECK(length(digest)=32),settings TEXT NOT NULL,
 claimed_at INTEGER NOT NULL,members INTEGER NOT NULL CHECK(members BETWEEN 1 AND 25),
 state TEXT NOT NULL CHECK(state IN ('claimed','abandoned'))
) STRICT;
-- Once charged, the ledger itself blocks reuse of the reservation.
CREATE TRIGGER commitment_abandoned AFTER UPDATE OF charged_at ON agent_ledger
WHEN NEW.charged_at IS NOT NULL
BEGIN DELETE FROM commitment_runs WHERE run=NEW.run_id AND state='abandoned'; END;
CREATE INDEX commitment_open ON commitment_runs(run) WHERE state='claimed';
CREATE TABLE commitment_intake (
 seq INTEGER PRIMARY KEY CHECK(seq>0),
 event INTEGER NOT NULL UNIQUE REFERENCES events(rowid),
 bridge_id TEXT NOT NULL,event_id TEXT NOT NULL,scope TEXT NOT NULL,kind TEXT NOT NULL,
 registration BLOB NOT NULL CHECK(length(registration)=16),
 workstream TEXT NOT NULL REFERENCES workstreams(id),
 stage TEXT NOT NULL CHECK(stage IN ('intake','work','claimed','published')),
 commitment TEXT UNIQUE REFERENCES commitments(id),
 target INTEGER REFERENCES events(rowid),
 run TEXT REFERENCES commitment_runs(run),n INTEGER CHECK(n BETWEEN 0 AND 24),
 CHECK((stage='published')=(commitment IS NOT NULL)),
 CHECK((stage='claimed')=(run IS NOT NULL) AND (run IS NULL)=(n IS NULL)),
 UNIQUE(bridge_id,event_id),UNIQUE(run,n)
) STRICT;
CREATE INDEX commitment_target ON commitment_intake(target) WHERE target IS NOT NULL;
-- A source owns only the row it published. Report affected workstreams
-- even when the display clock and the public head both stay unchanged.
CREATE TABLE commitment_marks(workstream TEXT PRIMARY KEY) STRICT;
CREATE TRIGGER commitment_withdraw AFTER DELETE ON commitment_intake WHEN OLD.commitment IS NOT NULL
BEGIN
 INSERT INTO commitment_marks VALUES(OLD.workstream) ON CONFLICT DO NOTHING;
 DELETE FROM commitments WHERE id=OLD.commitment;
END;
CREATE TRIGGER commitment_lost_owner AFTER DELETE ON commitment_legacy
BEGIN
 DELETE FROM commitment_intake WHERE workstream=OLD.workstream_id AND stage='published'
  AND EXISTS (SELECT 1 FROM events WHERE rowid=commitment_intake.event AND subject=OLD.ref);
END;
CREATE TRIGGER commitment_target_changed AFTER UPDATE OF event ON events
WHEN EXISTS(SELECT 1 FROM commitment_intake WHERE target=OLD.rowid)
 AND (NEW.change_seq<>OLD.change_seq OR NEW.subject<>OLD.subject OR NEW.scope IS NOT OLD.scope
 OR NEW.occurred_at<>OLD.occurred_at OR NEW.request_id IS NOT OLD.request_id
 OR NEW.link_source IS NOT OLD.link_source
 OR json_extract(NEW.event,'$.actor','$.truncated') IS NOT json_extract(OLD.event,'$.actor','$.truncated'))
BEGIN
 INSERT INTO commitment_marks SELECT workstream FROM commitment_intake WHERE target=OLD.rowid ON CONFLICT DO NOTHING;
 UPDATE commitments SET to_actor=NULL WHERE id IN (SELECT commitment FROM commitment_intake WHERE target=OLD.rowid);
 UPDATE commitment_intake SET target=NULL WHERE target=OLD.rowid;
END;
CREATE INDEX commitment_page ON commitment_intake(stage,seq);
CREATE INDEX commitment_scope ON commitment_intake(bridge_id,scope);
CREATE INDEX commitment_stream ON commitment_intake(workstream);
CREATE TRIGGER commitment_cursor AFTER UPDATE OF cursor ON agent_intake
BEGIN DELETE FROM commitment_intake WHERE stage='intake' AND seq<=NEW.cursor; END;
CREATE TRIGGER commitment_off AFTER UPDATE OF enabled,removing,link_source ON bridges
WHEN NEW.enabled=0 OR NEW.removing=1 OR NEW.link_source IS NOT OLD.link_source
BEGIN
 DELETE FROM commitment_intake WHERE bridge_id=NEW.bridge_id;
 DELETE FROM commitment_legacy WHERE bridge_id=NEW.bridge_id AND NEW.link_source IS NOT OLD.link_source;
END;
CREATE TRIGGER commitment_undeclared AFTER DELETE ON hellos
BEGIN DELETE FROM commitment_intake WHERE bridge_id=OLD.bridge_id; END;
CREATE TRIGGER commitment_kinds AFTER UPDATE OF hello ON hellos
WHEN json_extract(OLD.hello,'$.event_kinds') IS NOT json_extract(NEW.hello,'$.event_kinds')
BEGIN DELETE FROM commitment_intake WHERE bridge_id=NEW.bridge_id
 AND kind NOT IN (SELECT value FROM json_each(NEW.hello,'$.event_kinds')); END;
CREATE TRIGGER commitment_unwatched AFTER DELETE ON scopes
BEGIN DELETE FROM commitment_intake WHERE bridge_id=OLD.bridge_id AND scope=OLD.scope; END;
-- Closing cancels extraction, but recorded promises remain part of
-- the history and still follow later source and recipient invalidation.
CREATE TRIGGER commitment_closed AFTER UPDATE OF state ON workstreams WHEN NEW.state IN ('done','archived')
BEGIN DELETE FROM commitment_intake WHERE workstream=NEW.id AND stage<>'published'; END;
CREATE TRIGGER commitment_overlap AFTER INSERT ON workstream_events
WHEN EXISTS(SELECT 1 FROM workstreams WHERE id=NEW.workstream_id AND state NOT IN ('done','archived'))
BEGIN DELETE FROM commitment_intake WHERE event=NEW.event AND workstream<>NEW.workstream_id; END;
CREATE TRIGGER commitment_edit AFTER UPDATE OF event ON events
WHEN EXISTS(SELECT 1 FROM commitment_intake WHERE event=OLD.rowid)
 AND (NEW.change_seq<>OLD.change_seq OR NEW.subject<>OLD.subject OR NEW.scope IS NOT OLD.scope
 OR NEW.occurred_at<>OLD.occurred_at OR NEW.request_id IS NOT OLD.request_id
 OR NEW.link_source IS NOT OLD.link_source
 OR json_extract(NEW.event,'$.actor.id','$.actor.is_me','$.actor.is_bot','$.truncated','$.text_format','$.edited_at')
 IS NOT json_extract(OLD.event,'$.actor.id','$.actor.is_me','$.actor.is_bot','$.truncated','$.text_format','$.edited_at'))
BEGIN DELETE FROM commitment_intake WHERE event=OLD.rowid; END;
"#;

/// V37. The latest pipeline observation is evidence, never a grant.
/// Keep one winner per source and MR, with a NULL winner on a tie.
/// A correction cannot restore an earlier winner. Only a strictly newer
/// report can resolve conflicting evidence. Seed no work on upgrade.
const V37: &str = r#"
CREATE TABLE fix_pipelines (
 gitlab TEXT NOT NULL REFERENCES bridges(bridge_id) ON DELETE CASCADE,
 change_ref TEXT NOT NULL,
 source BLOB NOT NULL,
 at INTEGER NOT NULL,
 winner INTEGER,
 PRIMARY KEY(gitlab,change_ref)
) STRICT, WITHOUT ROWID;
INSERT INTO fix_pipelines
 SELECT e.bridge_id,r.value,e.link_source,e.occurred_at,e.change_seq
 FROM events e JOIN bridges b ON b.bridge_id=e.bridge_id AND e.link_source=b.link_source
 JOIN json_each(e.event,'$.refs') r
 WHERE e.kind GLOB 'pipeline.*' AND e.deleted=0 AND r.value GLOB 'gitlab:mr:*'
 ON CONFLICT(gitlab,change_ref) DO UPDATE SET
 winner=CASE WHEN excluded.at>at THEN excluded.winner END,at=excluded.at
 WHERE excluded.at>at OR (excluded.at=at AND winner IS NOT excluded.winner);

CREATE INDEX fix_openings ON events(bridge_id,subject,link_source)
 WHERE deleted=0 AND kind='change.opened';
CREATE INDEX fix_tickets ON events(bridge_id,subject,link_source,occurred_at DESC,change_seq DESC)
 WHERE deleted=0 AND kind GLOB 'ticket.*' AND request_id IS NULL;

-- No cascading registration FK here. A proposed card and its evidence
-- outlive either sender. A stale row keeps its proposal and read ids.
CREATE TABLE fix_intake (
 seq INTEGER PRIMARY KEY CHECK(seq>0),
 gitlab TEXT NOT NULL, gitlab_source BLOB NOT NULL, gitlab_scope TEXT NOT NULL,
 jira TEXT NOT NULL, jira_source BLOB NOT NULL, jira_scope TEXT NOT NULL,
 change_ref TEXT NOT NULL, ticket TEXT NOT NULL, head TEXT NOT NULL,
 opening_seq INTEGER NOT NULL, ticket_seq INTEGER NOT NULL,
 workstream TEXT NOT NULL REFERENCES workstreams(id),
 stage TEXT NOT NULL CHECK(stage IN
  ('intake','work','waiting','ready','stale','failed','expired','proposed')),
 change_id TEXT REFERENCES requests(request_id),
 ticket_id TEXT REFERENCES requests(request_id),
 waiting TEXT UNIQUE REFERENCES requests(request_id),
 proposal TEXT UNIQUE REFERENCES proposals(id),
 UNIQUE(gitlab,gitlab_source,change_ref,jira,jira_source,ticket,head),
 CHECK((stage='waiting')=(waiting IS NOT NULL)),
 CHECK(waiting IS NULL OR waiting IS change_id OR waiting IS ticket_id)
) STRICT;
CREATE INDEX fix_stage ON fix_intake(stage,seq);
-- Ingestion visits only still-relevant rows for this MR or ticket.
CREATE INDEX fix_mr ON fix_intake(gitlab,change_ref)
 WHERE stage NOT IN ('stale','failed','expired');
CREATE INDEX fix_issue ON fix_intake(jira,ticket)
 WHERE stage NOT IN ('stale','failed','expired');
CREATE INDEX fix_stream ON fix_intake(workstream);
CREATE INDEX fix_opened ON fix_intake(opening_seq);
CREATE INDEX fix_observed ON fix_intake(ticket_seq);
CREATE TRIGGER fix_binding BEFORE UPDATE OF proposal ON fix_intake
WHEN OLD.proposal IS NOT NULL AND OLD.proposal IS NOT NEW.proposal
BEGIN SELECT RAISE(ABORT,'a proposed move keeps its original card'); END;

-- Only a move which already has a card needs an Inbox update. Keep the
-- mark in the invalidating transaction until its consumer takes it.
CREATE TABLE fix_invalidations (
 proposal TEXT PRIMARY KEY REFERENCES proposals(id)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER fix_invalidated AFTER UPDATE OF stage ON fix_intake
WHEN OLD.stage='proposed' AND NEW.stage='stale' AND OLD.proposal IS NOT NULL
BEGIN
 INSERT OR IGNORE INTO fix_invalidations(proposal) VALUES(OLD.proposal);
END;

-- Revalidate the committed result before either next step. Never
-- reschedule a settled request on a correction or late success.
CREATE TRIGGER fix_settlement AFTER UPDATE OF state ON requests
WHEN OLD.state IN ('created','sent') AND NEW.state NOT IN ('created','sent')
BEGIN
 UPDATE fix_intake SET waiting=NULL,stage=CASE
  WHEN NEW.state='expired' OR NEW.finished_at>=NEW.deadline THEN 'expired'
  WHEN NEW.state='completed' AND NEW.result_valid=1 THEN 'work'
  ELSE 'failed' END WHERE waiting=NEW.request_id;
END;
CREATE TRIGGER fix_cursor AFTER UPDATE OF cursor ON agent_intake
BEGIN UPDATE fix_intake SET stage='stale' WHERE stage='intake' AND seq<=NEW.cursor; END;

-- A brief loss of permission or ownership is final, even on clock ties.
CREATE TRIGGER fix_off AFTER UPDATE OF enabled,removing,link_source ON bridges
WHEN NEW.enabled=0 OR NEW.removing=1 OR NEW.link_source IS NOT OLD.link_source
BEGIN UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE (gitlab=NEW.bridge_id OR jira=NEW.bridge_id) AND stage NOT IN ('stale','failed','expired'); END;
CREATE TRIGGER fix_ask AFTER INSERT ON agent_investigator_ask
BEGIN UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE (gitlab=NEW.bridge_id OR jira=NEW.bridge_id) AND stage NOT IN ('stale','failed','expired'); END;
CREATE TRIGGER fix_no_hello AFTER DELETE ON hellos
BEGIN UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE (gitlab=OLD.bridge_id OR jira=OLD.bridge_id) AND stage NOT IN ('stale','failed','expired'); END;
CREATE TRIGGER fix_scope AFTER DELETE ON scopes
BEGIN UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE ((gitlab=OLD.bridge_id AND gitlab_scope=OLD.scope) OR (jira=OLD.bridge_id AND jira_scope=OLD.scope))
 AND stage NOT IN ('stale','failed','expired'); END;

CREATE TRIGGER fix_declaration AFTER UPDATE OF hello ON hellos
WHEN json_extract(OLD.hello,'$.state','$.event_kinds','$.action_kinds','$.request_kinds')
 IS NOT json_extract(NEW.hello,'$.state','$.event_kinds','$.action_kinds','$.request_kinds')
BEGIN
 UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE (gitlab=NEW.bridge_id OR jira=NEW.bridge_id) AND stage NOT IN ('stale','failed','expired')
 AND (json_extract(NEW.hello,'$.state') NOT IN ('ok','degraded')
 OR NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.request_kinds') WHERE json_extract(value,'$.kind')='object')
 OR (gitlab=NEW.bridge_id AND
     (SELECT count(DISTINCT value) FROM json_each(NEW.hello,'$.event_kinds')
       WHERE value IN ('pipeline.succeeded','change.opened'))<>2)
 OR (jira=NEW.bridge_id AND (
     NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.action_kinds') a
       WHERE json_extract(a.value,'$.kind')='ticket.transition'
       AND (SELECT count(DISTINCT value) FROM json_each(a.value,'$.preconditions')
            WHERE value IN ('exists','ticket_status'))=2)
     OR (SELECT kind FROM events WHERE change_seq=ticket_seq)
        NOT IN (SELECT value FROM json_each(NEW.hello,'$.event_kinds')))));
END;

-- Latch exact evidence changes, including metadata-only refreshes.
CREATE TRIGGER fix_refresh AFTER UPDATE OF event ON events
WHEN (OLD.kind IN ('pipeline.succeeded','change.opened') OR OLD.kind GLOB 'ticket.*')
 AND (NEW.change_seq<>OLD.change_seq OR NEW.link_source IS NOT OLD.link_source
  OR NEW.subject<>OLD.subject OR NEW.scope IS NOT OLD.scope OR NEW.occurred_at<>OLD.occurred_at
  OR NEW.request_id IS NOT OLD.request_id
  OR json_extract(NEW.event,'$.refs','$.fields','$.truncated','$.actor.id','$.actor.is_me','$.actor.is_bot','$.edited_at')
   IS NOT json_extract(OLD.event,'$.refs','$.fields','$.truncated','$.actor.id','$.actor.is_me','$.actor.is_bot','$.edited_at'))
BEGIN
 UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE (seq=OLD.change_seq OR opening_seq=OLD.change_seq OR ticket_seq=OLD.change_seq)
 AND stage NOT IN ('stale','failed','expired');
END;

-- At most one active explicitly selected pair. Both link insertion
-- orders and an archived competitor returning can introduce ambiguity.
CREATE TRIGGER fix_pair_link AFTER INSERT ON workstream_links
WHEN NEW.source_bridge IS NOT NULL AND EXISTS
 (SELECT 1 FROM workstreams WHERE id=NEW.workstream_id AND state NOT IN ('done','archived'))
BEGIN
 UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE seq IN (
   SELECT f.seq FROM workstream_links g JOIN fix_intake f ON f.gitlab=g.source_bridge AND f.change_ref=g.ref
    JOIN workstream_links j ON j.workstream_id=g.workstream_id AND j.ref=f.ticket
   WHERE g.workstream_id=NEW.workstream_id AND g.source_identity=f.gitlab_source AND j.source_bridge IS NOT NULL
    AND f.stage NOT IN ('stale','failed','expired') AND (g.ref=NEW.ref OR j.ref=NEW.ref) AND f.workstream<>g.workstream_id)
 AND stage NOT IN ('stale','failed','expired');
END;
CREATE TRIGGER fix_pair_state AFTER UPDATE OF state ON workstreams
WHEN (NEW.state IN ('done','archived'))<>(OLD.state IN ('done','archived'))
BEGIN
 UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE workstream=NEW.id AND NEW.state IN ('done','archived') AND stage NOT IN ('stale','failed','expired');
 UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE NEW.state NOT IN ('done','archived') AND seq IN (
   SELECT f.seq FROM workstream_links g JOIN fix_intake f ON f.gitlab=g.source_bridge AND f.change_ref=g.ref
    JOIN workstream_links j ON j.workstream_id=g.workstream_id AND j.ref=f.ticket
   WHERE g.workstream_id=NEW.id AND g.source_identity=f.gitlab_source AND j.source_bridge IS NOT NULL
     AND f.stage NOT IN ('stale','failed','expired') AND f.workstream<>g.workstream_id)
 AND stage NOT IN ('stale','failed','expired');
END;
"#;

/// V38. Settings only. No event, scope label or old query can create a
/// mapping. A retired mapping is still editable by its exact id. Only a
/// new Set can create another live generation, even on a clock tie.
const V38: &str = r#"
CREATE TABLE incident_epoch (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
 generation INTEGER NOT NULL CHECK(generation>=0)
) STRICT;
INSERT INTO incident_epoch VALUES(1,0);
CREATE TABLE incident_searches (
 bridge_id TEXT PRIMARY KEY REFERENCES bridges ON DELETE CASCADE,
 id TEXT NOT NULL UNIQUE,
 generation INTEGER NOT NULL UNIQUE CHECK(generation>0),
 saved_at INTEGER NOT NULL,
 registration BLOB NOT NULL CHECK(length(registration)=16),
 config TEXT NOT NULL CHECK(json_valid(config)),
 channel_registration BLOB CHECK(length(channel_registration)=16),
 retired TEXT CHECK(retired IN ('source','channel')),
 CHECK((channel_registration IS NULL)=(json_extract(config,'$.channel.bridge') IS NULL))
) STRICT;
CREATE INDEX incident_destination ON incident_searches(json_extract(config,'$.channel.bridge'));

-- A replaced registration cannot inherit a sender's settings. Keep a
-- missing channel as a visible problem on the original Splunk mapping.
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
CREATE TRIGGER incident_undeclared AFTER DELETE ON hellos
BEGIN
 UPDATE incident_searches SET retired='source' WHERE bridge_id=OLD.bridge_id AND retired IS NULL;
 UPDATE incident_searches SET retired='channel'
  WHERE json_extract(config,'$.channel.bridge')=OLD.bridge_id AND retired IS NULL;
END;
CREATE TRIGGER incident_unwatched AFTER DELETE ON scopes
BEGIN
 UPDATE incident_searches SET retired='source' WHERE bridge_id=OLD.bridge_id
  AND json_extract(config,'$.scope')=OLD.scope AND retired IS NULL;
 UPDATE incident_searches SET retired='channel' WHERE json_extract(config,'$.channel.bridge')=OLD.bridge_id
  AND json_extract(config,'$.channel.scope')=OLD.scope AND retired IS NULL;
END;
CREATE TRIGGER incident_channel_kind AFTER UPDATE OF kind ON scopes
WHEN OLD.kind='channel' AND NEW.kind<>'channel'
BEGIN
 UPDATE incident_searches SET retired='channel' WHERE json_extract(config,'$.channel.bridge')=OLD.bridge_id
  AND json_extract(config,'$.channel.scope')=OLD.scope AND retired IS NULL;
END;

-- V22 and V31 already version sender, scopes, actions and requests.
-- Also guard the event declarations and availability in this snapshot.
CREATE TRIGGER incident_declaration AFTER UPDATE OF hello ON hellos
WHEN json_extract(OLD.hello,'$.event_kinds','$.state','$.request_kinds','$.action_kinds') IS NOT
     json_extract(NEW.hello,'$.event_kinds','$.state','$.request_kinds','$.action_kinds')
BEGIN
 UPDATE incident_epoch SET generation=generation+1;
 UPDATE incident_searches SET retired='source' WHERE bridge_id=NEW.bridge_id AND retired IS NULL
  AND (NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.request_kinds')
       WHERE json_extract(value,'$.kind')='search')
   OR NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.event_kinds')
       WHERE value IN ('alert.fired','query.threshold_breached')));
 UPDATE incident_searches SET retired='channel'
  WHERE json_extract(config,'$.channel.bridge')=NEW.bridge_id AND retired IS NULL
  AND NOT EXISTS(SELECT 1 FROM json_each(NEW.hello,'$.action_kinds')
       WHERE json_extract(value,'$.kind')='message.send');
END;
CREATE TRIGGER incident_saved AFTER INSERT ON incident_searches
BEGIN UPDATE incident_epoch SET generation=generation+1; END;
CREATE TRIGGER incident_forgotten AFTER DELETE ON incident_searches
BEGIN UPDATE incident_epoch SET generation=generation+1; END;
CREATE TRIGGER incident_retired AFTER UPDATE OF retired ON incident_searches
WHEN OLD.retired IS NOT NEW.retired
BEGIN UPDATE incident_epoch SET generation=generation+1; END;
"#;

/// V39. A first observation, the cursor's decision and a scan report
/// can arrive in either order after ingest. Only their intersection
/// is runnable. Existing watches start with no attributable scans.
const V39: &str = r#"
CREATE TABLE incident_watches (
 bridge_id TEXT NOT NULL, scope TEXT NOT NULL, since INTEGER, after_scan INTEGER NOT NULL, complete_until INTEGER,
 PRIMARY KEY(bridge_id,scope)
) STRICT, WITHOUT ROWID;
INSERT INTO incident_watches
 SELECT bridge_id,scope,declared_at,(SELECT coalesce(max(seq),0) FROM scan_reports),NULL FROM scopes;

CREATE TABLE incident_intake (
 seq INTEGER PRIMARY KEY CHECK(seq>0),
 bridge_id TEXT NOT NULL, registration BLOB NOT NULL CHECK(length(registration)=16),
 subject TEXT NOT NULL, scope TEXT NOT NULL, event_id TEXT NOT NULL,
 revision INTEGER NOT NULL CHECK(revision=1), occurred_at INTEGER NOT NULL,
 watched_since INTEGER NOT NULL, settings_revision INTEGER NOT NULL,
 mapping TEXT, generation INTEGER CHECK(generation>0),
 scan_id TEXT, after_scan INTEGER NOT NULL, confirmed INTEGER REFERENCES scan_reports(seq),
 expires INTEGER NOT NULL, workstream TEXT REFERENCES workstreams(id),
 stage TEXT NOT NULL CHECK(stage IN ('intake','waiting','ready','stale','superseded','resolved','expired')),
 CHECK((mapping IS NULL)=(generation IS NULL)),
 CHECK(stage<>'ready' OR (confirmed IS NOT NULL AND workstream IS NOT NULL)),
 UNIQUE(bridge_id,event_id)
) STRICT;
CREATE INDEX incident_waiting ON incident_intake(bridge_id,scope,scan_id)
 WHERE stage='waiting';
CREATE INDEX incident_confirmed ON incident_intake(confirmed) WHERE confirmed IS NOT NULL;
CREATE INDEX incident_stage ON incident_intake(stage,seq);
CREATE INDEX incident_active ON incident_intake(bridge_id,subject,scope)
 WHERE stage IN ('intake','waiting','ready');
CREATE INDEX incident_expiry ON incident_intake(expires)
 WHERE stage IN ('intake','waiting','ready');
CREATE INDEX incident_by_mapping ON incident_intake(mapping) WHERE mapping IS NOT NULL;
CREATE INDEX incident_stream ON incident_intake(workstream) WHERE stage IN ('intake','waiting','ready');
CREATE INDEX incident_links ON incident_intake(subject,workstream)
 WHERE stage IN ('intake','waiting','ready');
CREATE INDEX incident_transitions ON events(bridge_id,link_source,subject,occurred_at)
 WHERE kind IN ('alert.fired','query.threshold_breached','alert.resolved');
CREATE INDEX incident_latest ON scan_reports(bridge_id,scope,seq) WHERE request_id IS NULL;

CREATE INDEX incident_reports ON scan_reports(bridge_id,scope,window_to,seq) WHERE request_id IS NULL;

CREATE TRIGGER incident_watch AFTER INSERT ON scopes
BEGIN
 INSERT INTO incident_watches VALUES(NEW.bridge_id,NEW.scope,NEW.declared_at,(SELECT coalesce(max(seq),0) FROM scan_reports),NULL);
END;
CREATE TRIGGER incident_drop AFTER DELETE ON scopes
BEGIN
 DELETE FROM incident_watches WHERE bridge_id=OLD.bridge_id AND scope=OLD.scope;
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND scope=OLD.scope
 AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_reset AFTER UPDATE OF enabled,removing,link_source ON bridges
WHEN NEW.enabled<>OLD.enabled OR NEW.removing<>OLD.removing OR NEW.link_source IS NOT OLD.link_source
BEGIN
 UPDATE incident_watches SET complete_until=NULL,after_scan=(SELECT coalesce(max(seq),0) FROM scan_reports),
   since=CASE WHEN NEW.link_source IS NOT OLD.link_source THEN NULL ELSE since END
 WHERE bridge_id=NEW.bridge_id;
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=NEW.bridge_id AND stage IN ('intake','waiting','ready');
END;
-- set_hello replaces the private source identity before upserting
-- the declaration. A retained scope may predate this sender.
CREATE TRIGGER incident_sender AFTER UPDATE OF hello ON hellos
BEGIN
 UPDATE incident_watches SET since=NEW.received_at WHERE bridge_id=NEW.bridge_id AND since IS NULL;
END;
CREATE TRIGGER incident_sender_insert AFTER INSERT ON hellos
BEGIN
 UPDATE incident_watches SET since=NEW.received_at WHERE bridge_id=NEW.bridge_id AND since IS NULL;
END;
CREATE TRIGGER incident_no_hello AFTER DELETE ON hellos
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_unavailable AFTER UPDATE OF hello ON hellos
WHEN json_extract(NEW.hello,'$.state') IS NOT 'ok'
 OR json_extract(OLD.hello,'$.event_kinds','$.request_kinds') IS NOT json_extract(NEW.hello,'$.event_kinds','$.request_kinds')
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=NEW.bridge_id AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_route AFTER UPDATE OF hello ON hellos
WHEN json_extract(NEW.hello,'$.state') IS NOT 'ok'
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE stage IN ('intake','waiting','ready')
 AND mapping IN (SELECT id FROM incident_searches WHERE json_extract(config,'$.channel.bridge')=NEW.bridge_id);
END;
CREATE TRIGGER incident_policy AFTER UPDATE OF revision ON agent_settings
WHEN NEW.revision<>OLD.revision
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_configured AFTER INSERT ON incident_searches
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=NEW.bridge_id
 AND subject=json_extract(NEW.config,'$.subject') AND scope=json_extract(NEW.config,'$.scope')
 AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_disconnected AFTER DELETE ON incident_searches
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND mapping=OLD.id
 AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_invalid AFTER UPDATE OF retired ON incident_searches
WHEN NEW.retired IS NOT NULL
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND mapping=OLD.id
 AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_closed AFTER UPDATE OF state ON workstreams
WHEN NEW.state IN ('done','archived')
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE workstream=NEW.id AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_linked AFTER INSERT ON workstream_links
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE subject=NEW.ref AND workstream<>NEW.workstream_id
 AND stage IN ('intake','waiting','ready');
END;

-- A metadata refresh can change the observation without changing its seq.
CREATE TRIGGER incident_edited AFTER UPDATE OF event ON events
WHEN OLD.kind IN ('alert.fired','query.threshold_breached') AND (
  OLD.link_source IS NOT NEW.link_source OR OLD.change_seq<>NEW.change_seq OR
  json_remove(OLD.event,'$.observed_at','$.scan_id','$.raw') IS NOT
  json_remove(NEW.event,'$.observed_at','$.scan_id','$.raw'))
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND event_id=OLD.id
 AND stage IN ('intake','waiting','ready');
END;
CREATE TRIGGER incident_cursor AFTER UPDATE OF cursor ON agent_intake
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE stage='intake' AND seq<=NEW.cursor;
END;

-- SPEC §11.2 and §21. A named scan or the first subsequent scope report
-- owns the event. No later backfill can repair a failed confirmation.
CREATE TRIGGER incident_scan AFTER INSERT ON scan_reports
BEGIN
 UPDATE incident_watches SET complete_until=NEW.window_to
 WHERE bridge_id=NEW.bridge_id AND scope=NEW.scope AND NEW.status='complete' AND NEW.request_id IS NULL
 AND (complete_until IS NULL OR NEW.window_to>complete_until);
 -- Only already-triaged waits (at most 256). Earlier reports are
 -- found by sequence or scan id when triage reaches the observation.
 UPDATE incident_intake SET confirmed=NEW.seq
 WHERE bridge_id=NEW.bridge_id AND scope=NEW.scope AND (scan_id IS NULL OR scan_id=NEW.scan_id)
 AND stage='waiting';
END;
CREATE TRIGGER incident_confirm AFTER UPDATE OF confirmed ON incident_intake
WHEN NEW.confirmed IS NOT NULL AND OLD.confirmed IS NULL
BEGIN
 UPDATE incident_intake SET stage=(
    SELECT CASE WHEN r.received_at>=NEW.expires THEN 'expired'
                WHEN r.request_id IS NOT NULL OR r.status='failed'
                  OR r.scope<>NEW.scope OR r.window_from>NEW.occurred_at OR r.window_to<=NEW.occurred_at THEN 'stale'
                WHEN NEW.stage='waiting' THEN 'ready' ELSE NEW.stage END
    FROM scan_reports r WHERE r.seq=NEW.confirmed)
 WHERE seq=NEW.seq;
END;
"#;

/// V40. Ownership survives edits, expiry, terminal closure and removal.
/// Keep V39 in charge of eligibility even while a session owns the row.
const V40: &str = r#"
ALTER TABLE incident_intake ADD COLUMN owner_digest BLOB CHECK(length(owner_digest)=32);
CREATE INDEX incident_unclaimed ON incident_intake(seq) WHERE stage='ready' AND owner_digest IS NULL;
CREATE INDEX incident_ledger ON agent_ledger(session) WHERE session IS NOT NULL;
CREATE TABLE incident_sessions (
 generation INTEGER PRIMARY KEY REFERENCES incident_intake(seq),
 session_id TEXT NOT NULL UNIQUE REFERENCES agent_sessions(id),
 binding TEXT NOT NULL CHECK(json_valid(binding)),
 run TEXT UNIQUE REFERENCES agent_runs(run_id),
 ledger TEXT UNIQUE REFERENCES agent_ledger(run_id),
 as_of INTEGER,
 request TEXT UNIQUE,
 deadline INTEGER,
 search_key TEXT,
 window_from INTEGER,
 window_to INTEGER,
 ask TEXT UNIQUE REFERENCES agent_asks(id),
 terminal BLOB CHECK(length(terminal)=32),
 CHECK ((run IS NULL)=(ledger IS NULL) AND (run IS NULL)=(as_of IS NULL)),
 CHECK ((request IS NULL)=(deadline IS NULL) AND (request IS NULL)=(search_key IS NULL)),
 CHECK ((request IS NULL)=(window_from IS NULL) AND (request IS NULL)=(window_to IS NULL)),
 CHECK (request IS NULL OR (run IS NOT NULL AND deadline>as_of)),
 CHECK (ask IS NULL OR request IS NOT NULL)
) STRICT;
CREATE INDEX incident_pending ON incident_sessions(session_id) WHERE terminal IS NULL;
CREATE TRIGGER incident_native_reserved BEFORE INSERT ON agent_sessions
WHEN EXISTS(SELECT 1 FROM agent_sessions s JOIN incident_sessions i ON s.id=i.session_id
            WHERE s.claude=NEW.claude)
BEGIN SELECT RAISE(ABORT,'reserved incident identity'); END;
CREATE TRIGGER incident_owner_fixed BEFORE UPDATE OF owner_digest ON incident_intake
WHEN OLD.owner_digest IS NOT NULL
BEGIN SELECT RAISE(ABORT,'fixed incident owner'); END;
CREATE TRIGGER incident_binding_fixed BEFORE UPDATE OF generation,session_id,binding ON incident_sessions
BEGIN SELECT RAISE(ABORT,'fixed incident binding'); END;
CREATE TRIGGER incident_plan_fixed BEFORE UPDATE OF run,ledger,as_of,request,deadline,
 search_key,window_from,window_to ON incident_sessions WHEN OLD.run IS NOT NULL
BEGIN SELECT RAISE(ABORT,'fixed incident plan'); END;
CREATE TRIGGER incident_ask_fixed BEFORE UPDATE OF ask ON incident_sessions WHEN OLD.ask IS NOT NULL
BEGIN SELECT RAISE(ABORT,'fixed incident permission'); END;
CREATE TRIGGER incident_closed_once BEFORE UPDATE ON incident_sessions WHEN OLD.terminal IS NOT NULL
BEGIN SELECT RAISE(ABORT,'closed incident session'); END;
"#;

/// V41. One dispatch belongs to one live writer. Private receipt state is
/// independent of the public queue, which continues accepting late finals.
const V41: &str = r#"
ALTER TABLE incident_sessions ADD COLUMN writer BLOB CHECK(length(writer)=16);
CREATE TRIGGER incident_writer_fixed BEFORE UPDATE OF writer ON incident_sessions
WHEN OLD.run IS NOT NULL
BEGIN SELECT RAISE(ABORT,'fixed incident writer'); END;
CREATE TABLE incident_reads (
 request TEXT PRIMARY KEY REFERENCES requests(request_id),
 session_id TEXT NOT NULL UNIQUE REFERENCES incident_sessions(session_id),
 started INTEGER NOT NULL,
 attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts BETWEEN 0 AND 4),
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','ready','stale','failed','expired')),
 received INTEGER, outcome TEXT CHECK(json_valid(outcome)),
 CHECK ((state='ready')=(received IS NOT NULL) AND (state='ready')=(outcome IS NOT NULL))
) STRICT, WITHOUT ROWID;
CREATE TABLE incident_hits (
 request TEXT NOT NULL REFERENCES incident_reads(request),
 event_id TEXT NOT NULL, body TEXT NOT NULL CHECK(json_valid(body)), pending_row INTEGER,
 PRIMARY KEY(request,event_id)
) STRICT, WITHOUT ROWID;
-- Only unresolved deliveries need to see corrections. Expiry and
-- failure discard them. A successful receipt keeps its original samples.
CREATE INDEX incident_pending_hit ON incident_hits(pending_row) WHERE pending_row IS NOT NULL;
CREATE TRIGGER incident_frozen AFTER UPDATE OF state ON incident_reads WHEN NEW.state='ready'
BEGIN UPDATE incident_hits SET pending_row=NULL WHERE request=NEW.request; END;
CREATE TRIGGER incident_corrected AFTER UPDATE OF event ON events
WHEN EXISTS(SELECT 1 FROM incident_hits WHERE pending_row=OLD.rowid)
 AND (OLD.link_source IS NOT NEW.link_source OR OLD.change_seq<>NEW.change_seq OR
  json_remove(OLD.event,'$.observed_at','$.scan_id','$.raw','$.request_id') IS NOT
  json_remove(NEW.event,'$.observed_at','$.scan_id','$.raw','$.request_id'))
BEGIN
 UPDATE incident_reads SET state='stale' WHERE request IN
  (SELECT request FROM incident_hits WHERE pending_row=OLD.rowid) AND state='pending';
END;
CREATE TRIGGER incident_read_fixed BEFORE UPDATE ON incident_reads
WHEN OLD.state<>'pending' OR OLD.request<>NEW.request OR OLD.session_id<>NEW.session_id
 OR OLD.started<>NEW.started OR OLD.attempts>NEW.attempts
BEGIN SELECT RAISE(ABORT,'fixed incident read'); END;
CREATE TRIGGER incident_read_closed AFTER UPDATE OF terminal ON incident_sessions
WHEN NEW.terminal IS NOT NULL
BEGIN
 UPDATE incident_reads SET state='stale' WHERE session_id=NEW.session_id AND state='pending';
END;
CREATE TRIGGER incident_discard AFTER UPDATE OF state ON incident_reads
WHEN NEW.state IN ('stale','failed','expired')
BEGIN DELETE FROM incident_hits WHERE request=NEW.request; END;

-- A search may repeat the very alert that prompted it. Only the
-- transport tag for this generation's own read can come or go.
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
"#;

/// V42. Only a successful publication binds a post. V39 already latches
/// source, role, mapping, workstream and alert changes. Reuse the indexed
/// invalidations queue for bounded Inbox refreshes across both playbooks.
const V42: &str = r#"
CREATE TABLE incident_posts (
 generation INTEGER PRIMARY KEY REFERENCES incident_sessions(generation),
 proposal TEXT NOT NULL UNIQUE REFERENCES proposals(id),
 bridge TEXT NOT NULL, scope TEXT NOT NULL, target TEXT NOT NULL
) STRICT;
CREATE TRIGGER incident_post_fixed BEFORE UPDATE ON incident_posts
BEGIN SELECT RAISE(ABORT,'fixed incident post'); END;
CREATE TRIGGER incident_post_ended AFTER UPDATE OF stage ON incident_intake
WHEN OLD.stage='ready' AND NEW.stage<>'ready'
BEGIN
 INSERT OR IGNORE INTO fix_invalidations(proposal)
 SELECT proposal FROM incident_posts WHERE generation=OLD.seq;
END;
-- A late echo of our own attempted request remains transport metadata
-- after the session ends. Never ignore a change to the actual observation.
DROP TRIGGER incident_edited;
CREATE TRIGGER incident_edited AFTER UPDATE OF event ON events
WHEN OLD.kind IN ('alert.fired','query.threshold_breached') AND (
  OLD.link_source IS NOT NEW.link_source OR OLD.change_seq<>NEW.change_seq OR
  json_remove(OLD.event,'$.observed_at','$.scan_id','$.raw','$.request_id') IS NOT
  json_remove(NEW.event,'$.observed_at','$.scan_id','$.raw','$.request_id') OR
  (OLD.request_id IS NOT NEW.request_id AND NOT EXISTS(
    SELECT 1 FROM incident_sessions i JOIN incident_reads d ON d.session_id=i.session_id
    WHERE i.generation=OLD.change_seq AND d.request=i.request AND d.attempts>0
    AND d.state IN ('pending','ready')
    AND (OLD.request_id IS NULL OR OLD.request_id=d.request)
    AND (NEW.request_id IS NULL OR NEW.request_id=d.request))))
BEGIN
 UPDATE incident_intake SET stage='stale' WHERE bridge_id=OLD.bridge_id AND event_id=OLD.id
 AND stage IN ('intake','waiting','ready');
END;
"#;

/// V43. The search and its report need no Slack. An unavailable route only
/// withholds the post. Its registration, account, scope and `message.send`
/// declaration are already latched by V38's retirement and V39's
/// invalidation, so only the availability trigger goes.
const V43: &str = r#"
DROP TRIGGER incident_route;
"#;

/// V44. Consent for local Coder fixes, independent of review projects. One
/// selection binds the exact registration, confirmed account, watched
/// project and checked bare repository. A latched problem keeps it visible
/// until it is disabled by its id. Nothing here is inferred from events.
const V44: &str = r#"
CREATE TABLE coder_epoch (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
 prefix BLOB NOT NULL CHECK(length(prefix)=16),
 counter INTEGER NOT NULL CHECK(counter>=0)
) STRICT;
INSERT INTO coder_epoch VALUES(1,randomblob(16),0);
CREATE TRIGGER rotate_coder AFTER UPDATE OF counter ON coder_epoch
WHEN NEW.counter>=9223372036854775807
BEGIN UPDATE coder_epoch SET prefix=randomblob(16),counter=0; END;

CREATE TABLE coder_projects (
 bridge_id TEXT NOT NULL REFERENCES bridges(bridge_id) ON DELETE CASCADE,
 project TEXT NOT NULL,
 scope TEXT NOT NULL,
 id TEXT NOT NULL UNIQUE,
 selection BLOB NOT NULL UNIQUE CHECK(length(selection)=16),
 registration BLOB NOT NULL CHECK(length(registration)=16),
 account TEXT NOT NULL,
 directory TEXT NOT NULL,
 repository BLOB NOT NULL CHECK(length(repository)=32),
 enabled_at INTEGER NOT NULL,
 problem TEXT CHECK(problem IN
  ('registration_changed','account_changed','missing_scope','missing_declaration')),
 PRIMARY KEY(bridge_id,project)
) STRICT;
CREATE INDEX coder_by_scope ON coder_projects(bridge_id,scope);

-- Only a first problem can be written. Everything else needs Disable.
CREATE TRIGGER coder_fixed BEFORE UPDATE ON coder_projects
WHEN OLD.problem IS NOT NULL OR NEW.problem IS NULL
 OR NEW.bridge_id IS NOT OLD.bridge_id OR NEW.project IS NOT OLD.project
 OR NEW.scope IS NOT OLD.scope OR NEW.id IS NOT OLD.id OR NEW.selection IS NOT OLD.selection
 OR NEW.registration IS NOT OLD.registration OR NEW.account IS NOT OLD.account
 OR NEW.directory IS NOT OLD.directory OR NEW.repository IS NOT OLD.repository
 OR NEW.enabled_at IS NOT OLD.enabled_at
BEGIN SELECT RAISE(ABORT,'disable before enabling again'); END;

-- V22 and V31 version registrations, senders (system and account), scopes,
-- actions and requests. Also version selections and event declarations.
CREATE TRIGGER coder_enabled AFTER INSERT ON coder_projects
BEGIN UPDATE coder_epoch SET counter=counter+1; END;
CREATE TRIGGER coder_disabled AFTER DELETE ON coder_projects
BEGIN UPDATE coder_epoch SET counter=counter+1; END;
CREATE TRIGGER coder_latched AFTER UPDATE OF problem ON coder_projects
BEGIN UPDATE coder_epoch SET counter=counter+1; END;
CREATE TRIGGER coder_events AFTER UPDATE OF hello ON hellos
WHEN json_extract(OLD.hello,'$.event_kinds') IS NOT json_extract(NEW.hello,'$.event_kinds')
BEGIN UPDATE coder_epoch SET counter=counter+1; END;

-- set_hello rotates link_source on a new sender before it writes the
-- declaration, so every sender change reaches these two triggers. Consent
-- was for one account: a later return to it never clears the problem.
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
CREATE TRIGGER coder_unwatched AFTER DELETE ON scopes
BEGIN
 UPDATE coder_projects SET problem='missing_scope'
 WHERE bridge_id=OLD.bridge_id AND scope=OLD.scope AND problem IS NULL;
END;
"#;

/// V45. A Coder fix is published by two approvals. `git.push` is an ordinary
/// proposal and action of the coder project's bridge, never sent to it: the
/// executor runs its local calls from `local_calls`. A Push is started once per
/// approval. Only a read of the remote's ref settles a lost answer.
/// A push adds one commit to its merge request's source branch, under a lease
/// at its parent: a moved head stales it as it stales a review card.
const V45: &str = r#"
ALTER TABLE actions ADD COLUMN local INTEGER NOT NULL DEFAULT 0 CHECK(local IN (0,1));
CREATE TRIGGER actions_local BEFORE INSERT ON actions
WHEN NEW.local IS NOT ((SELECT kind FROM proposals WHERE id=NEW.proposal_id)='git.push')
BEGIN SELECT RAISE(ABORT,'only git.push is a local action'); END;
CREATE TRIGGER actions_local_fixed BEFORE UPDATE OF local ON actions
BEGIN SELECT RAISE(ABORT,'a reserved action is never changed'); END;

CREATE TABLE pushes (
 proposal_id TEXT PRIMARY KEY REFERENCES proposals(id),
 bridge_id TEXT NOT NULL,
 coder_id TEXT NOT NULL,
 session TEXT NOT NULL,
 project TEXT NOT NULL,
 change TEXT NOT NULL,
 pipeline TEXT NOT NULL,
 base TEXT NOT NULL,
 new TEXT NOT NULL,
 branch TEXT NOT NULL,
 remote TEXT NOT NULL,
 evidence_at INTEGER NOT NULL,
 created_at INTEGER NOT NULL,
 stale_at INTEGER,
 stale_why TEXT CHECK(stale_why IN
  ('pipeline','closed','merged','disabled','problem','checkout')),
 CHECK((stale_at IS NULL)=(stale_why IS NULL))
) STRICT;
CREATE INDEX pushes_by_change ON pushes(bridge_id,change) WHERE stale_at IS NULL;
CREATE INDEX pushes_by_session ON pushes(session);
CREATE INDEX pushes_by_coder ON pushes(coder_id) WHERE stale_at IS NULL;
CREATE TRIGGER pushes_of_git_push BEFORE INSERT ON pushes
WHEN NOT EXISTS(SELECT 1 FROM proposals WHERE id=NEW.proposal_id
 AND kind='git.push' AND bridge_id=NEW.bridge_id)
BEGIN SELECT RAISE(ABORT,'a push is its own git.push proposal'); END;
-- Only the first cause is kept.
CREATE TRIGGER pushes_fixed BEFORE UPDATE ON pushes
WHEN OLD.stale_at IS NOT NULL OR NEW.stale_at IS NULL
 OR NEW.proposal_id IS NOT OLD.proposal_id OR NEW.bridge_id IS NOT OLD.bridge_id
 OR NEW.coder_id IS NOT OLD.coder_id
 OR NEW.session IS NOT OLD.session OR NEW.project IS NOT OLD.project
 OR NEW.change IS NOT OLD.change OR NEW.pipeline IS NOT OLD.pipeline
 OR NEW.base IS NOT OLD.base OR NEW.new IS NOT OLD.new OR NEW.branch IS NOT OLD.branch
 OR NEW.remote IS NOT OLD.remote OR NEW.evidence_at IS NOT OLD.evidence_at
 OR NEW.created_at IS NOT OLD.created_at
BEGIN SELECT RAISE(ABORT,'a push is what it was drafted as'); END;
CREATE TRIGGER pushes_stay BEFORE DELETE ON pushes
BEGIN SELECT RAISE(ABORT,'a push is kept'); END;

CREATE TABLE local_calls (
 idempotency_key TEXT PRIMARY KEY REFERENCES actions(idempotency_key),
 n INTEGER NOT NULL DEFAULT 0 CHECK(n>=0),
 calling TEXT CHECK(calling IN ('push','remote_ref')),
 wake_at INTEGER,
 misses INTEGER NOT NULL DEFAULT 0,
 reads INTEGER NOT NULL DEFAULT 0,
 pushed_at INTEGER,
 answer TEXT CHECK(answer IN ('pushed','stale_lease','refused','lost','not_run')),
 found TEXT,
 text TEXT,
 CHECK(calling IS NOT 'push' OR pushed_at IS NOT NULL)
) STRICT;
CREATE INDEX local_wakes ON local_calls(wake_at) WHERE wake_at IS NOT NULL AND calling IS NULL;
-- One Push per approval, ever, and one answer to it.
CREATE TRIGGER local_pushed_once BEFORE UPDATE OF pushed_at ON local_calls
WHEN OLD.pushed_at IS NOT NULL
BEGIN SELECT RAISE(ABORT,'an approval is pushed once'); END;
CREATE TRIGGER local_answered_once BEFORE UPDATE OF answer ON local_calls
WHEN OLD.answer IS NOT NULL
BEGIN SELECT RAISE(ABORT,'a push is answered once'); END;
CREATE TRIGGER local_push_is_local BEFORE INSERT ON local_calls
WHEN NEW.pushed_at IS NOT NULL
 AND NOT EXISTS(SELECT 1 FROM actions WHERE idempotency_key=NEW.idempotency_key AND local=1)
BEGIN SELECT RAISE(ABORT,'only git.push pushes'); END;
CREATE TRIGGER local_push_kept_local BEFORE UPDATE OF pushed_at ON local_calls
WHEN NOT EXISTS(SELECT 1 FROM actions WHERE idempotency_key=NEW.idempotency_key AND local=1)
BEGIN SELECT RAISE(ABORT,'only git.push pushes'); END;
CREATE TRIGGER local_calls_stay BEFORE DELETE ON local_calls
BEGIN SELECT RAISE(ABORT,'a local call is kept'); END;

-- The consent behind a push went: its card needs an update.
CREATE TABLE push_invalidations (
 proposal TEXT PRIMARY KEY REFERENCES proposals(id),
 why TEXT NOT NULL CHECK(why IN ('disabled','problem'))
) STRICT, WITHOUT ROWID;
CREATE TRIGGER push_disabled AFTER DELETE ON coder_projects
BEGIN INSERT OR IGNORE INTO push_invalidations
 SELECT proposal_id,'disabled' FROM pushes WHERE coder_id=OLD.id AND stale_at IS NULL; END;
CREATE TRIGGER push_problem AFTER UPDATE OF problem ON coder_projects
WHEN NEW.problem IS NOT NULL
BEGIN INSERT OR IGNORE INTO push_invalidations
 SELECT proposal_id,'problem' FROM pushes WHERE coder_id=NEW.id AND stale_at IS NULL; END;

-- git.push is listed in Settings → Autonomy while its bridge has a coder project.
CREATE TRIGGER autonomy_coder_added AFTER INSERT ON coder_projects
BEGIN UPDATE autonomy_revision SET counter=counter+1; END;
CREATE TRIGGER autonomy_coder_removed AFTER DELETE ON coder_projects
BEGIN UPDATE autonomy_revision SET counter=counter+1; END;
"#;

/// V46. The board's foot: the workstreams done this week. `done_at` is when a workstream last
/// entered `done`. It is kept when the workstream is archived afterwards, and cleared when it
/// goes back to next, doing or waiting: one archived straight from doing was never done and
/// has none. `done_week` holds the Monday 00:00 the board counts from, which the store moves
/// forward at its start and on its wakes, never back. `proposals_started` serves the board's
/// started line.
const V46: &str = r#"
ALTER TABLE workstreams ADD COLUMN done_at INTEGER;
UPDATE workstreams SET done_at=updated_at WHERE state='done';
CREATE INDEX workstreams_done ON workstreams(done_at) WHERE done_at IS NOT NULL;
-- Both state writers set updated_at to the moment of the change.
CREATE TRIGGER workstream_done AFTER UPDATE OF state ON workstreams
WHEN NEW.state='done' AND OLD.state<>'done'
BEGIN UPDATE workstreams SET done_at=NEW.updated_at WHERE id=NEW.id; END;
CREATE TRIGGER workstream_reopened AFTER UPDATE OF state ON workstreams
WHEN NEW.state IN ('next','doing','waiting')
BEGIN UPDATE workstreams SET done_at=NULL WHERE id=NEW.id AND done_at IS NOT NULL; END;
CREATE TRIGGER workstream_made_done AFTER INSERT ON workstreams WHEN NEW.state='done'
BEGIN UPDATE workstreams SET done_at=NEW.updated_at WHERE id=NEW.id; END;
CREATE TABLE done_week (
 one INTEGER PRIMARY KEY CHECK(one=1),
 since INTEGER NOT NULL
) STRICT;
CREATE INDEX proposals_started ON proposals (json_extract(state, '$.workstream'))
  WHERE state_name = 'accepted';
"#;

/// V47. The Coder's jobs. `coder_intake` is one observed failure of one MR's pipeline on one
/// coder project, with its two reads: written once, then made stale at most once, by its first
/// cause, and kept. Its key is the `pipeline.failed` event's `change_seq`, never reused.
/// `coder_invalidations` holds the open failures whose consent went (the coder project disabled
/// or latched with a problem) for that writer to stale in its own transaction, as
/// `push_invalidations` does. `coder_jobs` is one Coder job per failure: its reserved session
/// and native id, fixed; its owner, checkout receipt, run and editor, each written once; its
/// phase, only forward; its outcome, time and result, written together once; and `settled`,
/// the proof an uncertain end's editor is gone; and its draft, the push card it made or a final
/// refusal's words, once. A push is a finished Unverified job's.
const V47: &str = r#"
CREATE TABLE coder_intake (
 generation INTEGER PRIMARY KEY CHECK(generation>0),
 bridge_id TEXT NOT NULL,
 registration BLOB NOT NULL CHECK(length(registration)=16),
 coder_id TEXT NOT NULL,
 project TEXT NOT NULL,
 scope TEXT NOT NULL,
 change TEXT NOT NULL,
 pipeline TEXT NOT NULL,
 head TEXT NOT NULL,
 workstream TEXT NOT NULL REFERENCES workstreams(id),
 failed TEXT NOT NULL CHECK(length(failed) BETWEEN 1 AND 480),
 observed_at INTEGER NOT NULL,
 change_read TEXT NOT NULL UNIQUE REFERENCES requests(request_id),
 pipeline_read TEXT NOT NULL UNIQUE REFERENCES requests(request_id),
 stale_at INTEGER,
 stale_why TEXT CHECK(stale_why IN ('pipeline','closed','merged','disabled','problem','workstream')),
 CHECK((stale_at IS NULL)=(stale_why IS NULL))
) STRICT;
CREATE INDEX coder_intake_by_change ON coder_intake(bridge_id,change) WHERE stale_at IS NULL;
CREATE INDEX coder_intake_by_coder ON coder_intake(coder_id) WHERE stale_at IS NULL;
CREATE INDEX coder_intake_by_workstream ON coder_intake(workstream);
-- Only the first cause is kept, and nothing else ever changes.
CREATE TRIGGER coder_intake_fixed BEFORE UPDATE ON coder_intake
WHEN OLD.stale_at IS NOT NULL OR NEW.stale_at IS NULL
 OR NEW.generation IS NOT OLD.generation OR NEW.bridge_id IS NOT OLD.bridge_id
 OR NEW.registration IS NOT OLD.registration OR NEW.coder_id IS NOT OLD.coder_id
 OR NEW.project IS NOT OLD.project OR NEW.scope IS NOT OLD.scope OR NEW.change IS NOT OLD.change
 OR NEW.pipeline IS NOT OLD.pipeline OR NEW.head IS NOT OLD.head
 OR NEW.workstream IS NOT OLD.workstream OR NEW.failed IS NOT OLD.failed
 OR NEW.observed_at IS NOT OLD.observed_at
 OR NEW.change_read IS NOT OLD.change_read OR NEW.pipeline_read IS NOT OLD.pipeline_read
BEGIN SELECT RAISE(ABORT,'an observed failure is what it was'); END;
CREATE TRIGGER coder_intake_stay BEFORE DELETE ON coder_intake
BEGIN SELECT RAISE(ABORT,'an observed failure is kept'); END;
-- Consent went: the coder project's writer stales these in the same transaction.
CREATE TABLE coder_invalidations (
 generation INTEGER PRIMARY KEY REFERENCES coder_intake(generation),
 why TEXT NOT NULL CHECK(why IN ('disabled','problem'))
) STRICT, WITHOUT ROWID;
CREATE TRIGGER coder_intake_disabled AFTER DELETE ON coder_projects
BEGIN INSERT OR IGNORE INTO coder_invalidations
 SELECT generation,'disabled' FROM coder_intake WHERE coder_id=OLD.id AND stale_at IS NULL; END;
CREATE TRIGGER coder_intake_problem AFTER UPDATE OF problem ON coder_projects
WHEN NEW.problem IS NOT NULL
BEGIN INSERT OR IGNORE INTO coder_invalidations
 SELECT generation,'problem' FROM coder_intake WHERE coder_id=NEW.id AND stale_at IS NULL; END;

CREATE TABLE coder_jobs (
 generation INTEGER PRIMARY KEY REFERENCES coder_intake(generation),
 session_id TEXT NOT NULL UNIQUE REFERENCES agent_sessions(id),
 claude TEXT NOT NULL UNIQUE,
 binding TEXT NOT NULL CHECK(json_valid(binding)),
 claimed_at INTEGER NOT NULL,
 phase TEXT NOT NULL CHECK(phase IN
  ('claimed','creating','prepared','started','finished','cleanup','closed')),
 owner BLOB CHECK(length(owner) BETWEEN 1 AND 16384),
 receipt BLOB CHECK(length(receipt) BETWEEN 1 AND 16384),
 run TEXT UNIQUE REFERENCES agent_ledger(run_id),
 editor_boot BLOB CHECK(length(editor_boot)=16),
 editor_pid INTEGER CHECK(editor_pid>0),
 editor_started INTEGER,
 cancelled INTEGER NOT NULL DEFAULT 0 CHECK(cancelled IN (0,1)),
 outcome TEXT CHECK(outcome IN ('unverified','failed','sandbox_unavailable','stale','stopped',
  'unsettled','uncertain_exit','interrupted')),
 finished_at INTEGER,
 result TEXT CHECK(json_valid(result)),
 settled INTEGER NOT NULL DEFAULT 0 CHECK(settled IN (0,1)),
 draft TEXT REFERENCES pushes(proposal_id),
 draft_refused TEXT CHECK(draft_refused IS NULL OR length(draft_refused) BETWEEN 1 AND 300),
 cleaned INTEGER NOT NULL DEFAULT 0 CHECK(cleaned IN (0,1)),
 CHECK(receipt IS NULL OR owner IS NOT NULL),
 CHECK(phase NOT IN ('creating','prepared','started') OR owner IS NOT NULL),
 CHECK(phase NOT IN ('prepared','started') OR receipt IS NOT NULL),
 CHECK(phase NOT IN ('claimed','creating','prepared') OR run IS NULL),
 CHECK(phase!='started' OR run IS NOT NULL),
 CHECK((editor_boot IS NULL)=(editor_pid IS NULL) AND (editor_pid IS NULL)=(editor_started IS NULL)),
 CHECK(editor_pid IS NULL OR run IS NOT NULL),
 CHECK((outcome IS NULL)=(finished_at IS NULL)),
 CHECK(phase IN ('claimed','creating','prepared','started') OR outcome IS NOT NULL),
 CHECK(outcome IS NULL OR phase IN ('finished','cleanup','closed')),
 CHECK(result IS NULL OR outcome IS 'unverified'),
 CHECK(settled=0 OR outcome IS 'unsettled' OR outcome IS 'uncertain_exit'),
 CHECK(draft IS NULL OR draft_refused IS NULL),
 CHECK((draft IS NULL AND draft_refused IS NULL) OR outcome IS 'unverified'),
 CHECK((phase='closed')=(cleaned=1))
) STRICT;
CREATE INDEX coder_kept ON coder_jobs(session_id) WHERE cleaned=0;
-- A job's session is a Coder's, under the job's native id.
CREATE TRIGGER coder_job_session BEFORE INSERT ON coder_jobs
WHEN NOT EXISTS(SELECT 1 FROM agent_sessions
                WHERE id=NEW.session_id AND role='coder' AND claude=NEW.claude)
BEGIN SELECT RAISE(ABORT,'a coder job is its coder session''s'); END;
-- A Coder's native id is never an ordinary session's (as review_native_reserved).
CREATE TRIGGER coder_native_reserved BEFORE INSERT ON agent_sessions
WHEN EXISTS(SELECT 1 FROM coder_jobs WHERE claude=NEW.claude)
BEGIN SELECT RAISE(ABORT,'reserved coder identity'); END;
-- What a job is never changes.
CREATE TRIGGER coder_binding_fixed BEFORE UPDATE OF generation,session_id,claude,binding,claimed_at
 ON coder_jobs
BEGIN SELECT RAISE(ABORT,'fixed coder binding'); END;
-- Written once: owner, receipt, run, the editor (all three), the cancel bit, the outcome with
-- its time and result, settled, cleaned, and the draft or its refusal, never one for the other.
CREATE TRIGGER coder_once BEFORE UPDATE ON coder_jobs
WHEN (OLD.owner IS NOT NULL AND NEW.owner IS NOT OLD.owner)
 OR (OLD.receipt IS NOT NULL AND NEW.receipt IS NOT OLD.receipt)
 OR (OLD.run IS NOT NULL AND NEW.run IS NOT OLD.run)
 OR (OLD.editor_pid IS NOT NULL AND (NEW.editor_boot IS NOT OLD.editor_boot
     OR NEW.editor_pid IS NOT OLD.editor_pid OR NEW.editor_started IS NOT OLD.editor_started))
 OR (OLD.cancelled=1 AND NEW.cancelled=0)
 OR (OLD.outcome IS NOT NULL AND (NEW.outcome IS NOT OLD.outcome
     OR NEW.finished_at IS NOT OLD.finished_at OR NEW.result IS NOT OLD.result))
 OR (OLD.settled=1 AND NEW.settled=0)
 OR (OLD.cleaned=1 AND NEW.cleaned=0)
 OR (OLD.draft IS NOT NULL AND NEW.draft IS NOT OLD.draft)
 OR (OLD.draft_refused IS NOT NULL AND NEW.draft_refused IS NOT OLD.draft_refused)
BEGIN SELECT RAISE(ABORT,'a coder job is written once'); END;
-- A draft, the card propose_push made or a final refusal's words, is written only while the
-- job is finished and keeps its checkout, and its card is this job's own session's push.
CREATE TRIGGER coder_draft BEFORE UPDATE OF draft, draft_refused ON coder_jobs
WHEN (NEW.draft IS NOT OLD.draft OR NEW.draft_refused IS NOT OLD.draft_refused)
 AND (OLD.phase IS NOT 'finished' OR NEW.phase IS NOT 'finished'
  OR (NEW.draft IS NOT NULL AND NOT EXISTS(SELECT 1 FROM pushes p
      WHERE p.proposal_id = NEW.draft AND p.session = NEW.session_id)))
BEGIN SELECT RAISE(ABORT,'a coder draft is its own finished fix''s'); END;
-- Phases only move forward: claimed→creating→prepared→started→finished→cleanup→closed,
-- with finished reachable from any open phase (stale, stopped, interrupted).
CREATE TRIGGER coder_phase BEFORE UPDATE OF phase ON coder_jobs
WHEN NEW.phase IS NOT OLD.phase AND NOT (
 (OLD.phase='claimed' AND NEW.phase IN ('creating','finished')) OR
 (OLD.phase='creating' AND NEW.phase IN ('prepared','finished')) OR
 (OLD.phase='prepared' AND NEW.phase IN ('started','finished')) OR
 (OLD.phase='started' AND NEW.phase='finished') OR
 (OLD.phase='finished' AND NEW.phase='cleanup') OR
 (OLD.phase='cleanup' AND NEW.phase='closed'))
BEGIN SELECT RAISE(ABORT,'a coder job only moves forward'); END;
CREATE TRIGGER coder_jobs_stay BEFORE DELETE ON coder_jobs
BEGIN SELECT RAISE(ABORT,'a coder job is kept'); END;
-- pushes.session is a finished Unverified Coder job's session.
CREATE TRIGGER pushes_of_coder BEFORE INSERT ON pushes
WHEN NOT EXISTS(SELECT 1 FROM coder_jobs WHERE session_id=NEW.session AND outcome='unverified')
BEGIN SELECT RAISE(ABORT,'a push is a finished coder job''s'); END;
"#;

/// V48. The Pins page's pins. An agent's pin is its session's, by the agent's own key, and a
/// new version each time it is set or pressed. The person's answers live in its blocks;
/// `ticked` holds the ticks pressed since its agent last set it, which the next set keeps. Its
/// owner having ended is read from `agent_sessions` each time, never written on the pin. A pin
/// that leaves the page stays as a marker: unpinned by the person (never set again), expired at
/// its `until`, or evicted to make room while its owner had ended (both may be set again). An
/// agent session shows at most 4 pins, agents 28 in all, and the page 32, leaving the
/// built-in pins their room. `pin_presses` keeps each press for its owner until it is told.
const V48: &str = r#"
CREATE TABLE pins (
 seq INTEGER PRIMARY KEY,
 id TEXT NOT NULL UNIQUE,
 kind TEXT NOT NULL,
 session TEXT REFERENCES agent_sessions(id),
 key TEXT,
 by TEXT CHECK(by IS NULL OR json_valid(by)),
 title TEXT NOT NULL,
 workstream_id TEXT REFERENCES workstreams(id),
 workstream TEXT,
 bridge_id TEXT,
 wide INTEGER NOT NULL CHECK(wide IN (0,1)),
 version INTEGER NOT NULL CHECK(version BETWEEN 1 AND 4294967295),
 updated_at INTEGER NOT NULL,
 until INTEGER,
 blocks TEXT NOT NULL CHECK(json_valid(blocks) AND length(CAST(blocks AS BLOB)) <= 65536),
 ticked TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(ticked)),
 gone TEXT CHECK(gone IN ('unpinned','expired','evicted')),
 gone_at INTEGER,
 CHECK((gone IS NULL)=(gone_at IS NULL)),
 CHECK((kind IS 'agent')=(session IS NOT NULL)),
 CHECK((session IS NULL)=(key IS NULL)),
 CHECK((session IS NULL)=(by IS NOT NULL)),
 CHECK((workstream_id IS NULL)=(workstream IS NULL)),
 UNIQUE(session,key)
) STRICT;
CREATE INDEX pins_shown ON pins(seq) WHERE gone IS NULL;
CREATE INDEX pins_until ON pins(until) WHERE gone IS NULL AND until IS NOT NULL;
CREATE INDEX pins_of_session ON pins(session) WHERE gone IS NULL;
-- What a pin is never changes.
CREATE TRIGGER pins_fixed BEFORE UPDATE OF seq,id,kind,session,key,by ON pins
BEGIN SELECT RAISE(ABORT,'a pin is what it was made as'); END;
CREATE TRIGGER pins_stay BEFORE DELETE ON pins
BEGIN SELECT RAISE(ABORT,'a pin is kept'); END;
-- Every set and press is the next version, and nothing shown changes without one. Leaving the
-- page empties it with no new version.
CREATE TRIGGER pins_version BEFORE UPDATE ON pins
WHEN NEW.version < OLD.version OR NEW.version > OLD.version + 1
 OR (NEW.version IS OLD.version AND NEW.gone IS NULL AND (NEW.title IS NOT OLD.title
  OR NEW.workstream_id IS NOT OLD.workstream_id OR NEW.workstream IS NOT OLD.workstream
  OR NEW.bridge_id IS NOT OLD.bridge_id OR NEW.wide IS NOT OLD.wide
  OR NEW.until IS NOT OLD.until OR NEW.blocks IS NOT OLD.blocks
  OR NEW.ticked IS NOT OLD.ticked OR NEW.updated_at IS NOT OLD.updated_at))
BEGIN SELECT RAISE(ABORT,'a pin changes only by its next version'); END;
-- Gone: unpinned is final; expired or evicted comes back only by a set, the next version.
CREATE TRIGGER pins_gone BEFORE UPDATE ON pins
WHEN OLD.gone IS NOT NULL AND (OLD.gone IS 'unpinned' OR NEW.gone IS NOT NULL
 OR NEW.version IS NOT OLD.version + 1)
BEGIN SELECT RAISE(ABORT,'a pin that left comes back only by a set, unless you unpinned it'); END;
-- An owner that has ended neither sets nor takes a press.
CREATE TRIGGER pins_owner_ended BEFORE UPDATE OF version ON pins
WHEN NEW.version IS NOT OLD.version
 AND EXISTS(SELECT 1 FROM agent_sessions WHERE id=OLD.session AND ended_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT,'its owner has ended'); END;
CREATE TRIGGER pins_owner_ended_new BEFORE INSERT ON pins
WHEN EXISTS(SELECT 1 FROM agent_sessions WHERE id=NEW.session AND ended_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT,'its owner has ended'); END;
-- Room: 4 a session, 28 for agents, 32 on the page.
CREATE TRIGGER pins_room BEFORE INSERT ON pins
WHEN NEW.gone IS NULL AND (
 (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session=NEW.session AND gone IS NULL) >= 4)
 OR (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session IS NOT NULL AND gone IS NULL) >= 28)
 OR (SELECT count(*) FROM pins WHERE gone IS NULL) >= 32)
BEGIN SELECT RAISE(ABORT,'no room for this pin'); END;
CREATE TRIGGER pins_room_back BEFORE UPDATE OF gone ON pins
WHEN OLD.gone IS NOT NULL AND NEW.gone IS NULL AND (
 (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session=NEW.session AND gone IS NULL) >= 4)
 OR (NEW.session IS NOT NULL
  AND (SELECT count(*) FROM pins WHERE session IS NOT NULL AND gone IS NULL) >= 28)
 OR (SELECT count(*) FROM pins WHERE gone IS NULL) >= 32)
BEGIN SELECT RAISE(ABORT,'no room for this pin'); END;

-- Each press, kept for its owner until it is told: the PinPressed as it is delivered.
CREATE TABLE pin_presses (
 seq INTEGER PRIMARY KEY,
 pin_id TEXT NOT NULL REFERENCES pins(id),
 session TEXT NOT NULL REFERENCES agent_sessions(id),
 version INTEGER NOT NULL,
 pressed TEXT NOT NULL CHECK(json_valid(pressed)),
 UNIQUE(pin_id, version)
) STRICT;
CREATE INDEX pin_presses_of ON pin_presses(session, seq);
CREATE TRIGGER pin_presses_owner BEFORE INSERT ON pin_presses
WHEN NOT EXISTS(SELECT 1 FROM pins WHERE id=NEW.pin_id AND session=NEW.session)
BEGIN SELECT RAISE(ABORT,'a press is told to its pin''s owner'); END;
CREATE TRIGGER pin_presses_fixed BEFORE UPDATE ON pin_presses
BEGIN SELECT RAISE(ABORT,'a press is what it was'); END;
"#;

/// V49. The person's rules and memories, each with its versions. The row is the current
/// version; `rule_versions` and `memory_versions` are written by trigger from it, at its first
/// version and at each next one, so history can never disagree with what is shown. A version
/// moves only by one, and only `applied` changes without one, never down. Nothing is deleted:
/// a removed rule or memory stays, `removed`, for its undo. At most 100 of each aren't removed.
const V49: &str = r#"
CREATE TABLE rules (
 seq INTEGER PRIMARY KEY,
 id TEXT NOT NULL UNIQUE,
 version INTEGER NOT NULL,
 name TEXT NOT NULL,
 does TEXT NOT NULL CHECK(json_valid(does) AND json_type(does,'$.does') IS 'text'),
 origin TEXT NOT NULL CHECK(json_valid(origin) AND json_type(origin,'$.origin') IS 'text'),
 enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
 removed INTEGER NOT NULL CHECK(removed IN (0,1)),
 applied INTEGER NOT NULL DEFAULT 0 CHECK(applied BETWEEN 0 AND 4294967295),
 change TEXT NOT NULL CHECK(json_valid(change)
  AND json_extract(change,'$.change') IN
   ('added','edited','enabled','disabled','removed','undone','accepted')
  AND (json_extract(change,'$.change') IS 'undone') IS (json_type(change,'$.to') IS NOT NULL)
  AND (json_type(change,'$.to') IS NULL OR (json_type(change,'$.to') IS 'integer'
   AND json_extract(change,'$.to') BETWEEN 1 AND version - 1))
  AND (json_extract(change,'$.change') IS 'accepted')
   IS (json_type(change,'$.proposal') IS NOT NULL)
  AND (json_type(change,'$.proposal') IS NULL OR json_type(change,'$.proposal') IS 'text')),
 updated_at INTEGER NOT NULL
) STRICT;
CREATE TABLE rule_versions (
 rule INTEGER NOT NULL REFERENCES rules(seq),
 version INTEGER NOT NULL,
 name TEXT NOT NULL,
 does TEXT NOT NULL,
 enabled INTEGER NOT NULL,
 removed INTEGER NOT NULL,
 change TEXT NOT NULL,
 at INTEGER NOT NULL,
 PRIMARY KEY(rule, version)
) STRICT, WITHOUT ROWID;

-- A rule starts at version 1, not removed, added by you or accepted from its card.
CREATE TRIGGER rules_first BEFORE INSERT ON rules
WHEN NEW.version IS NOT 1 OR NEW.removed IS NOT 0
 OR json_extract(NEW.change,'$.change') NOT IN ('added','accepted')
BEGIN SELECT RAISE(ABORT,'a rule starts at its first version'); END;
CREATE TRIGGER rules_fixed BEFORE UPDATE OF seq, id, origin ON rules
WHEN NEW.seq IS NOT OLD.seq OR NEW.id IS NOT OLD.id OR NEW.origin IS NOT OLD.origin
BEGIN SELECT RAISE(ABORT,'a rule is the one it was'); END;
-- The next version, or none: then only `applied` changes. Added and accepted are first only.
CREATE TRIGGER rules_version BEFORE UPDATE ON rules
WHEN (NEW.version IS NOT OLD.version AND NEW.version IS NOT OLD.version + 1)
 OR (NEW.version IS OLD.version AND (NEW.name IS NOT OLD.name OR NEW.does IS NOT OLD.does
  OR NEW.enabled IS NOT OLD.enabled OR NEW.removed IS NOT OLD.removed
  OR NEW.change IS NOT OLD.change OR NEW.updated_at IS NOT OLD.updated_at))
 OR (NEW.version IS NOT OLD.version
  AND json_extract(NEW.change,'$.change') IN ('added','accepted'))
BEGIN SELECT RAISE(ABORT,'a rule changes by its next version'); END;
CREATE TRIGGER rules_applied BEFORE UPDATE OF applied ON rules
WHEN NEW.applied < OLD.applied
BEGIN SELECT RAISE(ABORT,'applied never goes down'); END;
CREATE TRIGGER rules_stay BEFORE DELETE ON rules
BEGIN SELECT RAISE(ABORT,'a rule is removed, never deleted'); END;
CREATE TRIGGER rules_room BEFORE INSERT ON rules
WHEN (SELECT count(*) FROM rules WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT,'no room for this rule'); END;
CREATE TRIGGER rules_room_back BEFORE UPDATE OF removed ON rules
WHEN OLD.removed IS 1 AND NEW.removed IS 0
 AND (SELECT count(*) FROM rules WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT,'no room for this rule'); END;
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
BEGIN SELECT RAISE(ABORT,'a version is what it was'); END;
CREATE TRIGGER rule_versions_stay BEFORE DELETE ON rule_versions
BEGIN SELECT RAISE(ABORT,'a version is what it was'); END;

CREATE TABLE memories (
 seq INTEGER PRIMARY KEY,
 id TEXT NOT NULL UNIQUE,
 version INTEGER NOT NULL,
 text TEXT NOT NULL,
 origin TEXT NOT NULL CHECK(json_valid(origin) AND json_type(origin,'$.origin') IS 'text'),
 removed INTEGER NOT NULL CHECK(removed IN (0,1)),
 change TEXT NOT NULL CHECK(json_valid(change)
  AND json_extract(change,'$.change') IN ('added','edited','removed','undone')
  AND (json_extract(change,'$.change') IS 'undone') IS (json_type(change,'$.to') IS NOT NULL)
  AND (json_type(change,'$.to') IS NULL OR (json_type(change,'$.to') IS 'integer'
   AND json_extract(change,'$.to') BETWEEN 1 AND version - 1))
  AND json_type(change,'$.proposal') IS NULL),
 updated_at INTEGER NOT NULL
) STRICT;
CREATE TABLE memory_versions (
 memory INTEGER NOT NULL REFERENCES memories(seq),
 version INTEGER NOT NULL,
 text TEXT NOT NULL,
 removed INTEGER NOT NULL,
 change TEXT NOT NULL,
 at INTEGER NOT NULL,
 PRIMARY KEY(memory, version)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER memories_first BEFORE INSERT ON memories
WHEN NEW.version IS NOT 1 OR NEW.removed IS NOT 0
 OR json_extract(NEW.change,'$.change') IS NOT 'added'
BEGIN SELECT RAISE(ABORT,'a memory starts at its first version'); END;
CREATE TRIGGER memories_fixed BEFORE UPDATE OF seq, id, origin ON memories
WHEN NEW.seq IS NOT OLD.seq OR NEW.id IS NOT OLD.id OR NEW.origin IS NOT OLD.origin
BEGIN SELECT RAISE(ABORT,'a memory is the one it was'); END;
CREATE TRIGGER memories_version BEFORE UPDATE ON memories
WHEN NEW.version IS NOT OLD.version + 1
 OR json_extract(NEW.change,'$.change') IS 'added'
BEGIN SELECT RAISE(ABORT,'a memory changes by its next version'); END;
CREATE TRIGGER memories_stay BEFORE DELETE ON memories
BEGIN SELECT RAISE(ABORT,'a memory is removed, never deleted'); END;
CREATE TRIGGER memories_room BEFORE INSERT ON memories
WHEN (SELECT count(*) FROM memories WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT,'no room for this memory'); END;
CREATE TRIGGER memories_room_back BEFORE UPDATE OF removed ON memories
WHEN OLD.removed IS 1 AND NEW.removed IS 0
 AND (SELECT count(*) FROM memories WHERE removed IS 0) >= 100
BEGIN SELECT RAISE(ABORT,'no room for this memory'); END;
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
BEGIN SELECT RAISE(ABORT,'a version is what it was'); END;
CREATE TRIGGER memory_versions_stay BEFORE DELETE ON memory_versions
BEGIN SELECT RAISE(ABORT,'a version is what it was'); END;
"#;

/// V50. The Coder's acquisition of a failed pipeline's two reads, the change and the pipeline:
/// one row per `pipeline.failed` event, its `change_seq` the row's `seq`. It is open while in
/// intake, work, waiting or ready. A read once made, and what the row began with, never change;
/// observed, refused, stale, failed and expired are final. Consent going, as the coder project
/// disabled or its problem latched, stales its open rows in the same transaction.
const V50: &str = r#"
CREATE TABLE coder_acquire (
 seq INTEGER PRIMARY KEY CHECK(seq>0),
 bridge_id TEXT NOT NULL,
 link_source BLOB NOT NULL,
 scope TEXT NOT NULL,
 coder_id TEXT NOT NULL,
 registration BLOB NOT NULL CHECK(length(registration)=16),
 change TEXT NOT NULL,
 pipeline TEXT NOT NULL,
 stage TEXT NOT NULL CHECK(stage IN
  ('intake','work','waiting','ready','observed','refused','stale','failed','expired')),
 change_read TEXT UNIQUE REFERENCES requests(request_id),
 pipeline_read TEXT UNIQUE REFERENCES requests(request_id),
 waiting TEXT UNIQUE REFERENCES requests(request_id),
 why TEXT CHECK(length(why) BETWEEN 1 AND 32),
 CHECK((stage='waiting')=(waiting IS NOT NULL)),
 CHECK(waiting IS NULL OR waiting IS change_read OR waiting IS pipeline_read),
 CHECK((why IS NOT NULL)=(stage IN ('refused','stale')))
) STRICT;
-- Reads name the open stages exactly as written here, so the planner can use these.
CREATE INDEX coder_acquire_by_stage ON coder_acquire(stage,seq)
 WHERE stage IN ('intake','work','waiting','ready');
CREATE INDEX coder_acquire_by_change ON coder_acquire(bridge_id,change)
 WHERE stage IN ('intake','work','waiting','ready');
CREATE TRIGGER coder_acquire_fixed BEFORE UPDATE ON coder_acquire
WHEN NEW.seq IS NOT OLD.seq OR NEW.bridge_id IS NOT OLD.bridge_id
 OR NEW.link_source IS NOT OLD.link_source OR NEW.scope IS NOT OLD.scope
 OR NEW.coder_id IS NOT OLD.coder_id OR NEW.registration IS NOT OLD.registration
 OR NEW.change IS NOT OLD.change OR NEW.pipeline IS NOT OLD.pipeline
 OR (OLD.change_read IS NOT NULL AND NEW.change_read IS NOT OLD.change_read)
 OR (OLD.pipeline_read IS NOT NULL AND NEW.pipeline_read IS NOT OLD.pipeline_read)
BEGIN SELECT RAISE(ABORT,'an acquisition reads what it began with'); END;
CREATE TRIGGER coder_acquire_final BEFORE UPDATE ON coder_acquire
WHEN OLD.stage IN ('observed','refused','stale','failed','expired')
BEGIN SELECT RAISE(ABORT,'a finished acquisition stays as it ended'); END;

-- As review_settlement: the first settlement only, never a later correction.
CREATE TRIGGER coder_acquire_settlement AFTER UPDATE OF state ON requests
WHEN OLD.state IN ('created','sent') AND NEW.state NOT IN ('created','sent')
BEGIN
 UPDATE coder_acquire SET waiting=NULL,stage=CASE
   WHEN NEW.state='expired' OR NEW.finished_at>=NEW.deadline THEN 'expired'
   WHEN NEW.state='completed' AND NEW.result_valid=1 THEN 'work'
   ELSE 'failed' END WHERE waiting=NEW.request_id;
END;

-- Consent went. A bridge's removal deletes its coder projects, and so reaches here too.
CREATE TRIGGER coder_acquire_disabled AFTER DELETE ON coder_projects
BEGIN UPDATE coder_acquire SET stage='stale',why='disabled',waiting=NULL
 WHERE coder_id=OLD.id AND stage IN ('intake','work','waiting','ready'); END;
CREATE TRIGGER coder_acquire_problem AFTER UPDATE OF problem ON coder_projects
WHEN NEW.problem IS NOT NULL
BEGIN UPDATE coder_acquire SET stage='stale',why='problem',waiting=NULL
 WHERE coder_id=NEW.id AND stage IN ('intake','work','waiting','ready'); END;
"#;

/// V51. The built-in pins, Today and My MRs, and a promise kept. A built-in is one row, kept
/// across its rests, so one that comes back is its next version: Today by you, and My MRs by its
/// bridge, one each. `done_at` is when you ticked a promise kept; the briefing's promises leave
/// those out.
const V51: &str = r#"
CREATE UNIQUE INDEX pins_builtin ON pins(kind, coalesce(bridge_id,'')) WHERE session IS NULL;
-- A byline that isn't JSON is the CHECK's to refuse.
CREATE TRIGGER pins_builtin_kind BEFORE INSERT ON pins
WHEN NEW.session IS NULL AND json_valid(NEW.by) AND NOT (
 (NEW.kind IS 'today' AND NEW.bridge_id IS NULL AND json_extract(NEW.by,'$.by') IS 'you')
 OR (NEW.kind IS 'my_mrs' AND NEW.bridge_id IS NOT NULL
  AND json_extract(NEW.by,'$.by') IS 'bridge'
  AND json_extract(NEW.by,'$.bridge') IS NEW.bridge_id))
BEGIN SELECT RAISE(ABORT,'a built-in pin is Today by you or My MRs by its bridge'); END;
CREATE TRIGGER pins_builtin_bridge BEFORE UPDATE OF bridge_id ON pins
WHEN OLD.session IS NULL AND NEW.bridge_id IS NOT OLD.bridge_id
BEGIN SELECT RAISE(ABORT,'a pin is what it was made as'); END;

ALTER TABLE commitments ADD COLUMN done_at INTEGER;
DROP INDEX briefing_promises;
CREATE INDEX briefing_promises ON commitments (due, created_at, id)
 WHERE due IS NOT NULL AND done_at IS NULL;
"#;

/// V52. `pin_presses` keeps its seqs. The deliverer deletes each press once its owner has been
/// told it; without AUTOINCREMENT the next press would take a told one's seq again, and a
/// session's `pressed_through` and cursor would skip it. The rows keep the seqs they had, and
/// the seqs never start over: `sqlite_sequence` stands at the copied max.
const V52: &str = r#"
CREATE TABLE pin_presses_v52 (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 pin_id TEXT NOT NULL REFERENCES pins(id),
 session TEXT NOT NULL REFERENCES agent_sessions(id),
 version INTEGER NOT NULL,
 pressed TEXT NOT NULL CHECK(json_valid(pressed)),
 UNIQUE(pin_id, version)
) STRICT;
INSERT INTO pin_presses_v52 (seq,pin_id,session,version,pressed)
 SELECT seq,pin_id,session,version,pressed FROM pin_presses;
DROP TABLE pin_presses;
ALTER TABLE pin_presses_v52 RENAME TO pin_presses;
CREATE INDEX pin_presses_of ON pin_presses(session, seq);
CREATE TRIGGER pin_presses_owner BEFORE INSERT ON pin_presses
WHEN NOT EXISTS(SELECT 1 FROM pins WHERE id=NEW.pin_id AND session=NEW.session)
BEGIN SELECT RAISE(ABORT,'a press is told to its pin''s owner'); END;
CREATE TRIGGER pin_presses_fixed BEFORE UPDATE ON pin_presses
BEGIN SELECT RAISE(ABORT,'a press is what it was'); END;
"#;

/// V53 (M9-rules-reeval): `activity` gains `'rule'` items with their rule and counts (`hidden`,
/// `held`, `shown`), rebuilt in place with rows and seqs kept (`lapses` references `activity(id)`,
/// so 53 is in [`REBUILDS`]). `agent_rule_hides` tallies the proposals an open agent run hid as
/// they arrived, flushed into one `'rule'` item per rule when the run ends.
const V53: &str = r#"
CREATE TABLE activity_v53 (
  seq             INTEGER PRIMARY KEY,
  id              TEXT NOT NULL UNIQUE,
  at              INTEGER NOT NULL,
  type            TEXT NOT NULL CHECK (type IN ('action', 'disposition', 'event', 'source', 'rule')),
  proposal_id     TEXT REFERENCES proposals (id),
  workstream_id   TEXT REFERENCES workstreams (id),
  idempotency_key TEXT REFERENCES approvals (idempotency_key),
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
  CHECK (type <> 'rule' OR (proposal_id IS NULL AND workstream_id IS NULL AND hidden + held + shown > 0))
) STRICT;
INSERT INTO activity_v53 (seq, id, at, type, proposal_id, workstream_id, idempotency_key)
  SELECT seq, id, at, type, proposal_id, workstream_id, idempotency_key FROM activity;
DROP TABLE activity;
ALTER TABLE activity_v53 RENAME TO activity;
CREATE INDEX activity_by_proposal ON activity (proposal_id) WHERE proposal_id IS NOT NULL;
CREATE TRIGGER activity_never_changes
BEFORE UPDATE OF seq, id, at, type, proposal_id, workstream_id, idempotency_key,
  rule, hidden, held, shown ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;
CREATE TRIGGER activity_stays BEFORE DELETE ON activity
BEGIN SELECT RAISE(ABORT, 'Activity is appended to, never changed'); END;

CREATE TABLE agent_rule_hides (
  run_seq INTEGER NOT NULL REFERENCES agent_runs (seq),
  rule    INTEGER NOT NULL REFERENCES rules (seq),
  hidden  INTEGER NOT NULL CHECK (hidden BETWEEN 1 AND 4294967295),
  PRIMARY KEY (run_seq, rule)
) STRICT, WITHOUT ROWID;
"#;

/// V54 (M9-rules-learn): rolling seven-day count of dismissed findings (from `proposals.dismiss`
/// and `proposals.feedback` with `not_like_this`), one row per proposal. Rows older than seven
/// days are pruned on each write; accepting or dismissing a `rule.add` card clears its key.
const V54: &str = r#"
CREATE TABLE finding_dismissals (
  proposal_id TEXT PRIMARY KEY REFERENCES proposals (id),
  bridge_id   TEXT NOT NULL,
  kind        TEXT NOT NULL,
  finding     TEXT NOT NULL CHECK (finding IN ('performance', 'tests', 'docs', 'naming', 'formatting', 'style')),
  at          INTEGER NOT NULL
) STRICT;
CREATE INDEX finding_dismissals_by_key ON finding_dismissals (bridge_id, kind, finding, at);
CREATE INDEX finding_dismissals_by_at ON finding_dismissals (at);
"#;

/// V55: built-in bridges (`mode = 'builtin'`, `builtin` in `gitlab`, `jira`, `sentry`, `slack`,
/// `splunk`). Rebuilds `bridges` in place (so 55 is in [`REBUILDS`]), preserving every column,
/// row, foreign key, and trigger.
const V55: &str = r#"
CREATE TABLE bridges_v55 (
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

INSERT INTO bridges_v55 (
  bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd, url,
  last_heard_at, watched_since, keyring_generation, keyring_epoch, link_source
)
SELECT
  bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd, url,
  last_heard_at, watched_since, keyring_generation, keyring_epoch, link_source
FROM bridges;

DROP TRIGGER commitment_link;
DROP VIEW commitment_owners;
DROP TRIGGER attention_duplicate;
DROP TRIGGER coder_declared;
DROP TRIGGER coder_redeclared;
DROP TABLE bridges;
ALTER TABLE bridges_v55 RENAME TO bridges;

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
"#;

/// V56: per-event triage audit decisions and their linked agent sessions.
const V56: &str = r#"
CREATE TABLE event_triage_decisions (
  id              INTEGER PRIMARY KEY,
  record_seq      INTEGER REFERENCES triage_records(seq) ON DELETE SET NULL,
  at              INTEGER NOT NULL,
  bridge_id       TEXT    NOT NULL,
  event_id        TEXT    NOT NULL,
  event_revision  INTEGER NOT NULL CHECK (event_revision >= 1),
  outcome_kind    TEXT    NOT NULL CHECK (outcome_kind IN ('skipped', 'decided', 'fallback')),
  outcome_reason  TEXT    NOT NULL DEFAULT '',
  playbook        TEXT,
  workstream_kind TEXT    NOT NULL DEFAULT 'none' CHECK (workstream_kind IN ('none', 'linked', 'created')),
  workstream_id   TEXT    REFERENCES workstreams(id) ON DELETE SET NULL,
  needs_you       INTEGER NOT NULL DEFAULT 0 CHECK (needs_you IN (0, 1)),
  reason          TEXT    NOT NULL DEFAULT '',
  dismissed_at    INTEGER
) STRICT;
CREATE INDEX event_triage_by_event ON event_triage_decisions (bridge_id, event_id, at DESC, id DESC);
CREATE INDEX event_triage_by_time ON event_triage_decisions (at DESC, id DESC);
CREATE INDEX event_triage_needs_you ON event_triage_decisions (at DESC, id DESC)
  WHERE needs_you = 1 AND dismissed_at IS NULL;

CREATE TABLE event_triage_runs (
  decision_id INTEGER NOT NULL REFERENCES event_triage_decisions(id) ON DELETE CASCADE,
  session_id  TEXT    NOT NULL,
  PRIMARY KEY (decision_id, session_id)
) STRICT;
"#;

/// V57: retire fixed-system playbook tables, views, triggers, and indexes (fixes, incidents,
/// commitments extractor, review projects, and coder projects). Workstreams' own `commitments`
/// table and generic `pushes`/`local_calls` stay intact.
const V57: &str = r#"
-- Triggers on staying tables and cross-table playbook triggers.
DROP TRIGGER review_sender_changed;
DROP TRIGGER review_off;
DROP TRIGGER review_settlement;
DROP TRIGGER review_no_hello;
DROP TRIGGER review_no_scope;
DROP TRIGGER review_edited;
DROP TRIGGER review_native_reserved;
DROP TRIGGER review_unmapped;

DROP TRIGGER commitment_link;
DROP TRIGGER commitment_competitor;
DROP TRIGGER commitment_switch;
DROP TRIGGER commitment_abandoned;
DROP TRIGGER commitment_target_changed;
DROP TRIGGER commitment_cursor;
DROP TRIGGER commitment_off;
DROP TRIGGER commitment_undeclared;
DROP TRIGGER commitment_kinds;
DROP TRIGGER commitment_unwatched;
DROP TRIGGER commitment_closed;
DROP TRIGGER commitment_overlap;
DROP TRIGGER commitment_edit;
DROP TRIGGER commitment_lost_owner;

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

DROP TRIGGER incident_registration;
DROP TRIGGER incident_removed;
DROP TRIGGER incident_undeclared;
DROP TRIGGER incident_unwatched;
DROP TRIGGER incident_channel_kind;
DROP TRIGGER incident_declaration;
DROP TRIGGER incident_watch;
DROP TRIGGER incident_drop;
DROP TRIGGER incident_reset;
DROP TRIGGER incident_sender;
DROP TRIGGER incident_sender_insert;
DROP TRIGGER incident_no_hello;
DROP TRIGGER incident_unavailable;
DROP TRIGGER incident_policy;
DROP TRIGGER incident_closed;
DROP TRIGGER incident_linked;
DROP TRIGGER incident_edited;
DROP TRIGGER incident_cursor;
DROP TRIGGER incident_scan;
DROP TRIGGER incident_native_reserved;
DROP TRIGGER incident_corrected;
DROP TRIGGER incident_post_ended;
DROP TRIGGER incident_configured;
DROP TRIGGER incident_disconnected;
DROP TRIGGER incident_invalid;
DROP TRIGGER incident_read_closed;

DROP TRIGGER coder_events;
DROP TRIGGER coder_declared;
DROP TRIGGER coder_redeclared;
DROP TRIGGER coder_unwatched;
DROP TRIGGER coder_native_reserved;
DROP TRIGGER pushes_of_coder;
DROP TRIGGER coder_acquire_settlement;
DROP TRIGGER push_disabled;
DROP TRIGGER push_problem;
DROP TRIGGER autonomy_coder_added;
DROP TRIGGER autonomy_coder_removed;
DROP TRIGGER coder_intake_disabled;
DROP TRIGGER coder_intake_problem;
DROP TRIGGER coder_acquire_disabled;
DROP TRIGGER coder_acquire_problem;

-- Views.
DROP VIEW commitment_owners;

-- Playbook-only indexes on staying tables.
DROP INDEX review_answers;
DROP INDEX review_capacity;
DROP INDEX review_closed;
DROP INDEX review_watching;
DROP INDEX commitment_system;
DROP INDEX fix_openings;
DROP INDEX fix_tickets;
DROP INDEX incident_transitions;
DROP INDEX incident_latest;
DROP INDEX incident_reports;
DROP INDEX incident_ledger;
DROP INDEX pushes_by_coder;

-- Playbook tables, in child-before-parent foreign-key order.
DROP TABLE incident_posts;
DROP TABLE incident_hits;
DROP TABLE incident_reads;
DROP TABLE incident_sessions;
DROP TABLE incident_intake;
DROP TABLE incident_watches;
DROP TABLE incident_searches;
DROP TABLE incident_epoch;

DROP TABLE fix_invalidations;
DROP TABLE fix_intake;
DROP TABLE fix_pipelines;

DROP TABLE commitment_marks;
DROP TABLE commitment_intake;
DROP TABLE commitment_runs;
DROP TABLE commitment_legacy;
DROP TABLE commitment_alias;

DROP TABLE review_posts;
DROP TABLE review_completions;
DROP TABLE review_sessions;
DROP TABLE review_intake;
DROP TABLE review_projects;

DROP TABLE push_invalidations;
DROP TABLE coder_acquire;
DROP TABLE coder_jobs;
DROP TABLE coder_invalidations;
DROP TABLE coder_intake;
DROP TABLE coder_projects;
DROP TABLE coder_epoch;
"#;

/// V58: plain-English playbooks and per-playbook run tracking for rate/open-run budgets.
const V58: &str = r#"
CREATE TABLE playbooks (
  id                    TEXT    PRIMARY KEY,
  name                  TEXT    NOT NULL UNIQUE,
  enabled               INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  when_text             TEXT    NOT NULL,
  do_instructions       TEXT    NOT NULL DEFAULT '',
  model                 TEXT    NOT NULL,
  max_runs_per_hour     INTEGER NOT NULL DEFAULT 3 CHECK (max_runs_per_hour >= 1),
  max_open_per_subject  INTEGER NOT NULL DEFAULT 1 CHECK (max_open_per_subject >= 1),
  per_run_micros        INTEGER CHECK (per_run_micros IS NULL OR per_run_micros >= 10000),
  preset                TEXT,
  created_at            INTEGER NOT NULL,
  updated_at            INTEGER NOT NULL
) STRICT;

CREATE TABLE playbook_runs (
  session_id  TEXT    PRIMARY KEY REFERENCES agent_sessions(id) ON DELETE CASCADE,
  playbook_id TEXT    NOT NULL REFERENCES playbooks(id) ON DELETE CASCADE,
  subject_key TEXT    NOT NULL,
  started_at  INTEGER NOT NULL
) STRICT;
CREATE INDEX playbook_runs_by_hour ON playbook_runs (playbook_id, started_at DESC);
CREATE INDEX playbook_runs_by_subject ON playbook_runs (playbook_id, subject_key);
"#;

/// V59: open proposal preconditions, dependent refs for event-stream staleness, and stale
/// proposal re-check guardrails.
const V59: &str = r#"
ALTER TABLE proposals ADD COLUMN recheck_count INTEGER NOT NULL DEFAULT 0 CHECK (recheck_count >= 0);
ALTER TABLE proposals ADD COLUMN recheck_requires_ask INTEGER NOT NULL DEFAULT 0 CHECK (recheck_requires_ask IN (0, 1));

CREATE TABLE proposal_dependent_refs (
  proposal_id TEXT NOT NULL REFERENCES proposals(id) ON DELETE CASCADE,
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
  FOREIGN KEY (proposal_id, revision) REFERENCES revisions(proposal_id, n) ON DELETE CASCADE,
  PRIMARY KEY (proposal_id, revision, bridge_id, name)
) STRICT;
"#;

/// V60: per-(bridge, request kind) autonomy levels (`auto` / `ask` / `never`).
/// No row means `auto` (Always allow).
const V60: &str = r#"
CREATE TABLE autonomy_request_levels (
  bridge_id TEXT NOT NULL,
  kind      TEXT NOT NULL,
  level     TEXT NOT NULL CHECK (level IN ('auto', 'ask', 'never')),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind)
) STRICT;

CREATE TRIGGER autonomy_request_level_added AFTER INSERT ON autonomy_request_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_request_level_changed AFTER UPDATE ON autonomy_request_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
CREATE TRIGGER autonomy_request_level_removed AFTER DELETE ON autonomy_request_levels
BEGIN UPDATE autonomy_revision SET counter = counter + 1; END;
"#;
