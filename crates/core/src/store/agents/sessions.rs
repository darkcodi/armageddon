//! Sessions: written whole by the host, each write checked against where the session was.

use armageddon_proto::Timestamp;
use armageddon_proto::ids::{BridgeId, EventId};
use armageddon_proto::local_api::agents::asks::AskRow;
use armageddon_proto::local_api::agents::{
    AgentList, AgentPage, ListAgents, MAX_CURRENT, SessionBrief, SessionState,
};
use armageddon_proto::local_api::ids::{
    Cursor, LiveId, ModelName, RuleId, SessionId, WorkstreamId,
};
use armageddon_proto::local_api::pins::PinsChange;
use armageddon_proto::local_api::proposals::{AgentRole, page_limit};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use super::asks::{AskChanges, waits_on, withdraw_session};
use super::{AgentsError, conflict, from_col, invalid, known_session, ns, u64_col};
use crate::store::proposals::workstream_title;
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// The rest of the host's record, as JSON core never reads, in bytes.
pub const MAX_HOST_BYTES: usize = 8 * 1024 * 1024;
/// A thread's key, in bytes.
pub const MAX_THREAD_BYTES: usize = 1024;
/// A session's folder, Claude Code's id and the proposal bounds' texts, in bytes.
const MAX_TEXT_BYTES: usize = 4096;

/// What a session's runs may propose, from the daemon's own record (never the model's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MayPropose {
    /// Any action its role may propose.
    Any,
    /// Only a reply on `bridge` to the message `r#in`: a drafter's.
    Reply { bridge: BridgeId, r#in: EventId },
}

/// A session as the host writes it, whole, each time.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: SessionId,
    /// Triage and summarize have no sessions.
    pub role: AgentRole,
    /// `None`: the assistant, or a drafter run loose on an event in no workstream.
    pub workstream: Option<WorkstreamId>,
    /// The thread a drafter drafts for: the host's key. One drafter not ended per thread.
    pub thread: Option<String>,
    pub proposes: MayPropose,
    /// Its folder: the coder's and the reviewer's worktree, or its run folder.
    pub cwd: String,
    /// Claude Code's id for the session. Internal: only the live handover carries it.
    pub claude: String,
    pub model: ModelName,
    /// Stored as `SessionBrief::fit` fits it.
    pub state: SessionState,
    pub started_at: Timestamp,
    /// Set exactly when the state has ended.
    pub ended_at: Option<Timestamp>,
    pub ran_ms: u64,
    /// Only while working, or needing you with its process alive.
    pub running_since: Option<Timestamp>,
    pub cost_micros: Option<u64>,
    /// The rest of the host's record, as JSON core keeps and never reads; at most
    /// [`MAX_HOST_BYTES`].
    pub host: String,
}

// The opaque host record can include a queued question and its private evidence.
impl std::fmt::Debug for SessionRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRecord")
            .field("id", &self.id)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

/// What a write of a session did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    /// The session's brief, fit.
    pub brief: SessionBrief,
    /// The asks it withdrew, moving off `needs_you`.
    pub asks: AskChanges,
    /// Shown pins of this session whose `resting` state changed (session ended or resumed).
    pub pins: Vec<PinsChange>,
}

/// What [`save_in`] produced within its caller's transaction.
pub(super) struct SavedIn {
    pub(super) brief: SessionBrief,
    pub(super) withdrawn: Vec<AskRow>,
    pub(super) pins: Vec<PinsChange>,
}

/// A session as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSession {
    pub record: SessionRecord,
    /// The pid of the claude the app started while it is live (`agents.live_started`).
    pub live_pid: Option<u32>,
    /// The last entry's `n`, and how many of the oldest are no longer kept.
    pub entries_n: u64,
    pub entries_dropped: u64,
}

// ---------------------------------------------------------------------------------------------
// The rule: where a session may go from where it is.

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Name {
    Queued,
    Working,
    NeedsYou,
    Idle,
    Live,
    Done,
    Failed,
    Stopped,
}

impl Name {
    #[cfg(test)]
    pub(super) const ALL: [Name; 8] = [
        Name::Queued,
        Name::Working,
        Name::NeedsYou,
        Name::Idle,
        Name::Live,
        Name::Done,
        Name::Failed,
        Name::Stopped,
    ];

    pub(super) fn of(state: &SessionState) -> Self {
        match state {
            SessionState::Queued { .. } => Self::Queued,
            SessionState::Working { .. } => Self::Working,
            SessionState::NeedsYou { .. } => Self::NeedsYou,
            SessionState::Idle => Self::Idle,
            SessionState::Live { .. } => Self::Live,
            SessionState::Done { .. } => Self::Done,
            SessionState::Failed { .. } => Self::Failed,
            SessionState::Stopped => Self::Stopped,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Working => "working",
            Self::NeedsYou => "needs_you",
            Self::Idle => "idle",
            Self::Live => "live",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    fn ended(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Stopped)
    }
}

/// Whether a session may go from `from` (`None`: it is new) to `to`, by proto's docs and the
/// host's runs. A session starts queued; one ended goes nowhere but queued again (a message, or
/// Retry) or live; one live goes back only to the daemon (Hand back), never ending while you
/// drive it. A state may be written again while it holds (its call, its ask, its cost), except
/// an ended one.
pub(super) fn allowed(from: Option<Name>, to: Name) -> bool {
    use Name::*;
    match from {
        None => to == Queued,
        Some(Queued) => matches!(to, Queued | Working | Failed | Stopped),
        Some(Working) => matches!(
            to,
            Working | NeedsYou | Idle | Done | Failed | Stopped | Queued | Live
        ),
        Some(NeedsYou) => matches!(to, NeedsYou | Working | Queued | Failed | Stopped | Live),
        Some(Idle) => matches!(to, Idle | Queued | Live | Stopped),
        Some(Live) => matches!(to, Live | Queued | Working),
        Some(Done | Failed | Stopped) => matches!(to, Queued | Live),
    }
}

// ---------------------------------------------------------------------------------------------
// Columns.

pub(super) fn role_name(role: AgentRole) -> &'static str {
    match role {
        AgentRole::Triage => "triage",
        AgentRole::Summarize => "summarize",
        AgentRole::Drafter => "drafter",
        AgentRole::Assistant => "assistant",
        AgentRole::Investigator => "investigator",
        AgentRole::Reviewer => "reviewer",
        AgentRole::Coder => "coder",
    }
}

pub(crate) fn role_of(name: &str) -> Result<AgentRole, StoreError> {
    AgentRole::ALL
        .into_iter()
        .find(|r| role_name(*r) == name)
        .ok_or_else(|| StoreError::decode("role", name))
}

fn text<T: std::str::FromStr>(value: String, what: &'static str) -> Result<T, StoreError>
where
    T::Err: std::fmt::Display,
{
    value.parse().map_err(|e| StoreError::decode(what, e))
}

const COLUMNS: &str = "s.id, s.role, s.workstream_id, s.thread, s.proposes_bridge, s.proposes_in,
     s.cwd, s.claude, s.model, s.state, s.started_at, s.ended_at, s.ran_ms, s.running_since,
     s.cost_micros, s.host, s.live_pid, s.entries_n, s.entries_dropped";

fn stored(row: &Row) -> Result<StoredSession, StoreError> {
    let bridge: Option<String> = row.get(4)?;
    let r#in: Option<String> = row.get(5)?;
    let proposes = match (bridge, r#in) {
        (Some(bridge), Some(r#in)) => MayPropose::Reply {
            bridge: text(bridge, "a session's bridge")?,
            r#in: text(r#in, "a session's message")?,
        },
        _ => MayPropose::Any,
    };
    let state: String = row.get(9)?;
    let opt_ns = |i: usize| -> Result<Option<Timestamp>, StoreError> {
        Ok(row.get::<_, Option<i64>>(i)?.map(from_ns))
    };
    let workstream: Option<String> = row.get(2)?;
    Ok(StoredSession {
        record: SessionRecord {
            id: text(row.get(0)?, "a session's id")?,
            role: role_of(&row.get::<_, String>(1)?)?,
            workstream: workstream
                .map(|w| text(w, "a session's workstream"))
                .transpose()?,
            thread: row.get(3)?,
            proposes,
            cwd: row.get(6)?,
            claude: row.get(7)?,
            model: text(row.get(8)?, "a session's model")?,
            state: serde_json::from_str(&state)
                .map_err(|e| StoreError::decode("a session's state", e))?,
            started_at: from_ns(row.get(10)?),
            ended_at: opt_ns(11)?,
            ran_ms: from_col(row.get(12)?, "a session's time")?,
            running_since: opt_ns(13)?,
            cost_micros: row
                .get::<_, Option<i64>>(14)?
                .map(|c| from_col(c, "a session's cost"))
                .transpose()?,
            host: row.get(15)?,
        },
        live_pid: row
            .get::<_, Option<i64>>(16)?
            .map(|p| u32::try_from(p).map_err(|e| StoreError::decode("a live pid", e)))
            .transpose()?,
        entries_n: from_col(row.get(17)?, "a session's entries")?,
        entries_dropped: from_col(row.get(18)?, "a session's entries")?,
    })
}

pub(super) fn read(conn: &Connection, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
    conn.prepare_cached(&sql(BY_ID))?
        .query_row([id.as_str()], |row| Ok(stored(row)))
        .optional()?
        .transpose()
}

pub(super) fn brief_by_id(
    conn: &Connection,
    id: &SessionId,
) -> Result<Option<SessionBrief>, StoreError> {
    let Some(s) = read(conn, id)? else {
        return Ok(None);
    };
    let mut b = brief(conn, &s.record)?;
    b.fit();
    Ok(Some(b))
}

/// The brief the app shows, before it is fit.
fn brief(conn: &Connection, r: &SessionRecord) -> Result<SessionBrief, StoreError> {
    Ok(SessionBrief {
        id: r.id.clone(),
        role: r.role,
        automatic_review: super::review::session::bound(conn, &r.id)?,
        automatic_incident: super::incident::session::bound(conn, &r.id)?,
        workstream: workstream_title(conn, r.workstream.as_ref())?,
        model: r.model.clone(),
        state: r.state.clone(),
        started_at: r.started_at,
        ended_at: r.ended_at,
        ran_ms: r.ran_ms,
        running_since: r.running_since,
        cost_micros: r.cost_micros,
    })
}

/// The state as a brief fits it: what the store keeps.
fn fitted(r: &SessionRecord) -> SessionState {
    let mut b = SessionBrief {
        id: r.id.clone(),
        role: r.role,
        automatic_review: false,
        automatic_incident: false,
        workstream: None,
        model: r.model.clone(),
        state: r.state.clone(),
        started_at: r.started_at,
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
    };
    b.fit();
    b.state
}

fn check(r: &SessionRecord) -> Result<(), AgentsError> {
    if matches!(r.role, AgentRole::Triage | AgentRole::Summarize) {
        return Err(invalid("role", "triage and summarize have no sessions"));
    }
    if r.host.len() > MAX_HOST_BYTES {
        return Err(invalid(
            "host",
            format!(
                "{} bytes; a session's record holds at most {MAX_HOST_BYTES}",
                r.host.len()
            ),
        ));
    }
    if let Some(thread) = &r.thread {
        if r.role != AgentRole::Drafter {
            return Err(invalid("thread", "only a drafter drafts for a thread"));
        }
        if thread.is_empty() || thread.len() > MAX_THREAD_BYTES {
            return Err(invalid("thread", format!("1 to {MAX_THREAD_BYTES} bytes")));
        }
    }
    for (path, value) in [("cwd", &r.cwd), ("claude", &r.claude)] {
        if value.is_empty() || value.len() > MAX_TEXT_BYTES {
            return Err(invalid(path, format!("1 to {MAX_TEXT_BYTES} bytes")));
        }
    }
    if r.ended_at.is_some() != Name::of(&r.state).ended() {
        return Err(invalid("ended_at", "set exactly when the state has ended"));
    }
    if r.running_since.is_some() && !matches!(Name::of(&r.state), Name::Working | Name::NeedsYou) {
        return Err(invalid(
            "running_since",
            "only while working, or needing you with its process alive",
        ));
    }
    Ok(())
}

/// What may not change once a session is made.
fn same_session(was: &SessionRecord, now: &SessionRecord) -> Result<(), AgentsError> {
    let fixed = [
        ("role", was.role == now.role),
        ("workstream", was.workstream == now.workstream),
        ("thread", was.thread == now.thread),
        ("proposes", was.proposes == now.proposes),
        ("cwd", was.cwd == now.cwd),
        ("claude", was.claude == now.claude),
        ("started_at", was.started_at == now.started_at),
    ];
    match fixed.iter().find(|(_, same)| !same) {
        Some((field, _)) => Err(conflict(format!("a session's {field} never changes"))),
        None => Ok(()),
    }
}

fn live_of(state: &SessionState) -> Option<&LiveId> {
    match state {
        SessionState::Live { live, .. } => Some(live),
        _ => None,
    }
}

/// The drafter of `thread` ([`Store::drafter_of`]) other than `id`.
fn drafter(
    conn: &Connection,
    thread: &str,
    but: &SessionId,
) -> Result<Option<SessionId>, StoreError> {
    Ok(drafter_of(conn, thread)?.filter(|id| id != but))
}

/// The drafter of `thread`: the session not ended with it; else the newest Done drafter of it
/// with a card still open ([`OPEN`](crate::store::proposals::OPEN)), which a new proposal of
/// its revises once it is resumed; else none.
fn drafter_of(conn: &Connection, thread: &str) -> Result<Option<SessionId>, StoreError> {
    let current: Option<String> = conn
        .prepare_cached(DRAFTER)?
        .query_row([thread], |row| row.get(0))
        .optional()?;
    let id = match current {
        Some(id) => Some(id),
        None => conn
            .prepare_cached(&DONE_DRAFTER.replace("{OPEN}", crate::store::proposals::OPEN))?
            .query_row([thread], |row| row.get(0))
            .optional()?,
    };
    id.map(|id| text(id, "a session's id")).transpose()
}

pub(super) const BY_ID: &str = "SELECT {COLUMNS} FROM agent_sessions s WHERE s.id = ?1";

pub(super) const DRAFTER: &str =
    "SELECT id FROM agent_sessions WHERE thread = ?1 AND ended_at IS NULL";

/// The newest Done drafter of a thread with a card still open.
pub(super) const DONE_DRAFTER: &str = "SELECT s.id FROM agent_sessions s
     WHERE s.thread = ?1 AND s.state_name = 'done'
       AND EXISTS (SELECT 1 FROM proposals p
                   WHERE p.agent_session = s.seq AND p.orphaned = 0 AND p.state_name IN {OPEN})
     ORDER BY s.ended_at DESC, s.seq DESC LIMIT 1";

pub(super) const CURRENT: &str =
    "SELECT {COLUMNS} FROM agent_sessions s INDEXED BY agent_sessions_current
     WHERE s.ended_at IS NULL ORDER BY s.rank, s.started_at DESC, s.seq DESC LIMIT ?1";

pub(super) const CURRENT_COUNT: &str =
    "SELECT count(*) FROM agent_sessions INDEXED BY agent_sessions_current WHERE ended_at IS NULL";

pub(super) const EARLIER: &str = "SELECT {COLUMNS}, s.seq FROM agent_sessions s
     WHERE s.ended_at IS NOT NULL AND (s.ended_at, s.seq) < (?1, ?2)
     ORDER BY s.ended_at DESC, s.seq DESC LIMIT ?3";

pub(super) fn sql(template: &str) -> String {
    template.replace("{COLUMNS}", COLUMNS)
}

/// A page's cursor: the last session's end and seq.
fn cursor(ended_at: i64, seq: i64) -> Result<Cursor, StoreError> {
    Cursor::try_from(format!("{ended_at}.{seq}").as_str())
        .map_err(|e| StoreError::decode("cursor", e))
}

/// `(ended_at, seq)` of an ended session this store gave as a cursor.
fn parse_cursor(conn: &Connection, cursor: &Cursor) -> Result<(i64, i64), AgentsError> {
    let bad = || invalid("before", "not a cursor this daemon gave");
    let (at, seq) = cursor.as_str().split_once('.').ok_or_else(bad)?;
    let (at, seq): (i64, i64) = (
        at.parse().map_err(|_| bad())?,
        seq.parse().map_err(|_| bad())?,
    );
    let ended: Option<Option<i64>> = conn
        .prepare_cached("SELECT ended_at FROM agent_sessions WHERE seq = ?1")?
        .query_row([seq], |row| row.get(0))
        .optional()?;
    match ended {
        Some(Some(ended)) if ended == at => Ok((at, seq)),
        _ => Err(bad()),
    }
}

/// An ended session's brief, with its end and seq: its place in the pages.
type Ended = (SessionBrief, i64, i64);

/// Ended sessions before `(at, seq)`, newest ended first: at most `limit`, and whether more
/// come after them.
fn earlier(
    conn: &Connection,
    before: (i64, i64),
    limit: u32,
) -> Result<(Vec<Ended>, bool), StoreError> {
    let mut stmt = conn.prepare_cached(&sql(EARLIER))?;
    let mut rows = stmt.query(params![before.0, before.1, i64::from(limit) + 1])?;
    let mut out = Vec::new();
    let mut more = false;
    while let Some(row) = rows.next()? {
        if out.len() == usize::try_from(limit).unwrap_or(usize::MAX) {
            more = true;
            break;
        }
        let s = stored(row)?;
        let seq: i64 = row.get(19)?;
        let ended = s
            .record
            .ended_at
            .and_then(crate::store::time::to_ns)
            .ok_or_else(|| StoreError::decode("a session's end", "none"))?;
        out.push((brief(conn, &s.record)?, ended, seq));
    }
    Ok((out, more))
}

impl Store {
    /// Makes or rewrites a session, whole. A new session starts queued; each write after is
    /// checked against where it was ([`allowed`]), what never changes, and its own fields
    /// agreeing (an end exactly when ended, a running time only while running). A drafter
    /// not ended for a thread another drafter not ended works is
    /// [`AgentsError::DrafterBusy`]. A live session keeps the pid the app gave while it stays
    /// live as the same `live`.
    ///
    /// Its asks: a state `needs_you` names one of its asks that waits, and moving off
    /// `needs_you` withdraws every ask of it still waiting, at `at`. Answers the session's
    /// brief, fit, and the asks withdrawn.
    pub fn save_session(&mut self, r: &SessionRecord, at: Timestamp) -> Result<Saved, AgentsError> {
        self.save_session_with_guides(r, &[], at)
    }

    /// As [`Store::save_session`], and in the same transaction increments `applied` once for each
    /// distinct `guide` rule in `guides` given to this newly launched draft run.
    pub fn save_session_with_guides(
        &mut self,
        r: &SessionRecord,
        guides: &[RuleId],
        at: Timestamp,
    ) -> Result<Saved, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if super::incident::session::bound(&tx, &r.id)? {
            return Err(conflict("reserved incident session"));
        }
        if super::review::session::bound(&tx, &r.id)? {
            return Err(conflict("reserved review session"));
        }
        super::assistant::check_save(&tx, r)?;
        let mut saved = save_in(&tx, r, at)?;
        crate::store::rules::applied_by_ids(&tx, guides)?;
        tx.commit()?;
        saved.brief.fit();
        Ok(Saved {
            brief: saved.brief,
            asks: AskChanges {
                asked: Vec::new(),
                removed: saved.withdrawn,
            },
            pins: saved.pins,
        })
    }

    /// A session as the store holds it.
    pub fn agent_session_record(
        &self,
        id: &SessionId,
    ) -> Result<Option<StoredSession>, StoreError> {
        read(&self.conn, id)
    }

    /// Open sessions for generic restart, excluding the Ask panel and automatic reviews and investigations.
    /// Sessions needing you come first, then working, then the rest, each newest first.
    pub fn open_agent_sessions(&self) -> Result<Vec<StoredSession>, StoreError> {
        let restart = sql(
            "SELECT {COLUMNS} FROM agent_sessions s INDEXED BY agent_sessions_current
             WHERE s.ended_at IS NULL AND s.seq NOT IN (SELECT session_seq FROM assistant_panel)
             AND NOT EXISTS(SELECT 1 FROM review_sessions j WHERE j.session_id=s.id)
             AND NOT EXISTS(SELECT 1 FROM incident_sessions i WHERE i.session_id=s.id)
             AND NOT EXISTS(SELECT 1 FROM coder_jobs c WHERE c.session_id=s.id)
             ORDER BY s.rank, s.started_at DESC, s.seq DESC",
        );
        let mut stmt = self.conn.prepare_cached(&restart)?;
        let rows = stmt.query_map([], |row| Ok(stored(row)))?;
        rows.map(|r| r?).collect()
    }

    /// A session's brief, fit; `None` for an unknown one.
    pub fn session_brief(&self, id: &SessionId) -> Result<Option<SessionBrief>, StoreError> {
        let Some(s) = read(&self.conn, id)? else {
            return Ok(None);
        };
        let mut b = brief(&self.conn, &s.record)?;
        b.fit();
        Ok(Some(b))
    }

    /// The drafter of `thread`, in this order: the one session not ended with it; else the
    /// newest Done drafter of it whose card is still open (pending, counting down, stale,
    /// deferred or hidden), since its next proposal revises that card; else none. A new drafter
    /// for a thread that has one is [`AgentsError::DrafterBusy`]; that Done one may resume.
    pub fn drafter_of(&self, thread: &str) -> Result<Option<SessionId>, StoreError> {
        drafter_of(&self.conn, thread)
    }

    /// `agents.live_started`: the pid of the claude the app started for `live`. `conflict`
    /// unless the session is live as `live` with no pid yet; `invalid_params` for a pid
    /// below 2.
    pub fn live_started(
        &mut self,
        id: &SessionId,
        live: &LiveId,
        pid: u32,
    ) -> Result<(), AgentsError> {
        if pid < 2 {
            return Err(invalid("pid", "a process's pid, 2 or more"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::review::session::ordinary(&tx, known_session(&tx, id)?)?;
        super::incident::session::ordinary(&tx, known_session(&tx, id)?)?;
        let changed = tx
            .prepare_cached(
                "UPDATE agent_sessions SET live_pid = ?3
                 WHERE id = ?1 AND live_id = ?2 AND live_pid IS NULL",
            )?
            .execute(params![id.as_str(), live.as_str(), i64::from(pid)])?;
        if changed == 0 {
            return Err(conflict(
                "not this session's current `live`, or its pid was given",
            ));
        }
        tx.commit()?;
        Ok(())
    }

    /// The `agents` snapshot: every session not ended (needing you, then working, then the
    /// rest, each newest first), at most [`MAX_CURRENT`] with the rest counted, and the newest
    /// page of ended ones.
    pub fn agents_snapshot(&self) -> Result<AgentList, StoreError> {
        let mut stmt = self.conn.prepare_cached(&sql(CURRENT))?;
        let limit = i64::try_from(MAX_CURRENT).unwrap_or(i64::MAX);
        let current = stmt
            .query_map([limit], |row| Ok(stored(row)))?
            .map(|r| r?.and_then(|s| brief(&self.conn, &s.record)))
            .collect::<Result<Vec<_>, _>>()?;
        let all: i64 = self
            .conn
            .prepare_cached(CURRENT_COUNT)?
            .query_row([], |row| row.get(0))?;
        let left = u32::try_from(all.saturating_sub(i64::try_from(current.len()).unwrap_or(0)))
            .unwrap_or(u32::MAX);
        let (page, more) = earlier(&self.conn, (i64::MAX, i64::MAX), page_limit(None))?;
        let ends: Vec<(i64, i64)> = page.iter().map(|(_, at, seq)| (*at, *seq)).collect();
        let mut list = AgentList {
            current,
            current_more: left,
            earlier: page.into_iter().map(|(b, _, _)| b).collect(),
            next: None,
        };
        let shed = list.fit();
        list.next = next(&ends, list.earlier.len(), more || shed > 0)?;
        Ok(list)
    }

    /// `agents.list`: ended sessions before `before`, the newest ended first. A cursor this
    /// store didn't give is `invalid_params` at `before`.
    pub fn agents_page(&self, params: &ListAgents) -> Result<AgentPage, AgentsError> {
        let before = match &params.before {
            Some(c) => parse_cursor(&self.conn, c)?,
            None => (i64::MAX, i64::MAX),
        };
        let (page, more) = earlier(&self.conn, before, page_limit(params.limit))?;
        let ends: Vec<(i64, i64)> = page.iter().map(|(_, at, seq)| (*at, *seq)).collect();
        let mut out = AgentPage {
            sessions: page.into_iter().map(|(b, _, _)| b).collect(),
            next: None,
        };
        let shed = out.fit();
        out.next = next(&ends, out.sessions.len(), more || shed > 0)?;
        Ok(out)
    }
}

/// Writes `r` within `tx`, checked against where the session was (see
/// [`Store::save_session`]): its brief, before it is fit, the asks it withdrew, and its shown
/// pins if its ended state changed (clearing untold `pin_presses` on end).
pub(super) fn save_in(
    tx: &Transaction,
    r: &SessionRecord,
    at: Timestamp,
) -> Result<SavedIn, AgentsError> {
    check(r)?;
    let was = read(tx, &r.id)?;
    let from = was.as_ref().map(|w| Name::of(&w.record.state));
    let to = Name::of(&r.state);
    if !allowed(from, to) {
        return Err(conflict(format!(
            "a session {} can't become {}",
            from.map_or("not yet made", Name::as_str),
            to.as_str()
        )));
    }
    if let Some(was) = &was {
        same_session(&was.record, r)?;
        if from == Some(Name::Live)
            && to == Name::Live
            && live_of(&was.record.state) != live_of(&r.state)
        {
            return Err(conflict(
                "a live session is live as one `live` until handed back",
            ));
        }
    }
    if let SessionState::NeedsYou { ask } = &r.state {
        let waits = match &was {
            Some(_) => waits_on(tx, known_session(tx, &r.id)?, &ask.id)?,
            None => false,
        };
        if !waits {
            return Err(conflict(format!(
                "a session needs you for an ask of its own that waits, and {} doesn't",
                ask.id
            )));
        }
    }
    if let Some(thread) = &r.thread
        && !to.ended()
        && let Some(current) = drafter(tx, thread, &r.id)?
    {
        return Err(AgentsError::DrafterBusy { current });
    }
    let state = serde_json::to_string(&fitted(r))
        .map_err(|e| StoreError::decode("a session's state", e))?;
    let live = live_of(&r.state).map(LiveId::as_str);
    let opt = |t: Option<Timestamp>| t.map(ns).transpose();
    let cost = r
        .cost_micros
        .map(|c| u64_col(c, "cost_micros"))
        .transpose()?;
    let ran = u64_col(r.ran_ms, "ran_ms")?;
    match &was {
        None => {
            let (bridge, r#in) = match &r.proposes {
                MayPropose::Any => (None, None),
                MayPropose::Reply { bridge, r#in } => (Some(bridge.as_str()), Some(r#in.as_str())),
            };
            tx.prepare_cached(
                "INSERT INTO agent_sessions (id, role, workstream_id, thread, proposes_bridge,
                   proposes_in, cwd, claude, model, state, state_name, live_id, started_at,
                   ended_at, ran_ms, running_since, cost_micros, host)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                   ?16, ?17, ?18)",
            )?
            .execute(params![
                r.id.as_str(),
                role_name(r.role),
                r.workstream.as_ref().map(WorkstreamId::as_str),
                r.thread,
                bridge,
                r#in,
                r.cwd,
                r.claude,
                r.model.as_str(),
                state,
                to.as_str(),
                live,
                ns(r.started_at)?,
                opt(r.ended_at)?,
                ran,
                opt(r.running_since)?,
                cost,
                r.host,
            ])
            .map_err(|e| unknown_workstream(e, r))?;
        }
        Some(was) => {
            let keep_pid = from == Some(Name::Live) && to == Name::Live;
            tx.prepare_cached(
                "UPDATE agent_sessions SET model = ?2, state = ?3, state_name = ?4,
                   live_id = ?5, live_pid = CASE WHEN ?6 THEN live_pid END, ended_at = ?7,
                   ran_ms = ?8, running_since = ?9, cost_micros = ?10, host = ?11
                 WHERE id = ?1",
            )?
            .execute(params![
                was.record.id.as_str(),
                r.model.as_str(),
                state,
                to.as_str(),
                live,
                keep_pid,
                opt(r.ended_at)?,
                ran,
                opt(r.running_since)?,
                cost,
                r.host,
            ])?;
        }
    }
    let withdrawn = if from == Some(Name::NeedsYou) && to != Name::NeedsYou {
        withdraw_session(tx, known_session(tx, &r.id)?, at)?
    } else {
        Vec::new()
    };
    let was_ended = from.is_some_and(Name::ended);
    let now_ended = to.ended();
    let pins = if was_ended != now_ended {
        if now_ended {
            crate::store::pins::clear_presses(tx, &r.id)?;
        }
        crate::store::pins::of_session(tx, &r.id)?
    } else {
        Vec::new()
    };
    let saved = read(tx, &r.id)?.ok_or(AgentsError::NotFound("session"))?;
    Ok(SavedIn {
        brief: brief(tx, &saved.record)?,
        withdrawn,
        pins,
    })
}

/// The cursor after the `kept`th of `ends`, when more come after it.
fn next(ends: &[(i64, i64)], kept: usize, more: bool) -> Result<Option<Cursor>, StoreError> {
    match kept.checked_sub(1).and_then(|i| ends.get(i)) {
        Some((at, seq)) if more => cursor(*at, *seq).map(Some),
        _ => Ok(None),
    }
}

fn unknown_workstream(e: rusqlite::Error, r: &SessionRecord) -> AgentsError {
    if r.workstream.is_some()
        && let rusqlite::Error::SqliteFailure(f, _) = &e
        && f.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
    {
        return AgentsError::NotFound("workstream");
    }
    e.into()
}
