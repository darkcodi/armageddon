//! Sessions: written whole by the host, each write checked against where the session was.

use armageddon_proto::Timestamp;
use armageddon_proto::ids::{BridgeId, EventId};
use armageddon_proto::local_api::agents::asks::AskRow;
use armageddon_proto::local_api::agents::{
    AgentList, AgentPage, ListAgents, MAX_CURRENT, SessionBrief, SessionState,
};
use armageddon_proto::local_api::ids::{
    Cursor, LiveId, ModelName, PlaybookId, RuleId, SessionId, WorkstreamId,
};
use armageddon_proto::local_api::pins::PinsChange;
use armageddon_proto::local_api::proposals::{
    AgentKind, PlaybookRef, SubagentCapability, page_limit,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use super::asks::{AskChanges, waits_on, withdraw_session};
use super::{AgentsError, conflict, from_col, invalid, known_session, ns, u64_col};
use crate::store::proposals::workstream_title;
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// The rest of the host's record, as JSON core never reads, in bytes.
pub const MAX_HOST_BYTES: usize = 8 * 1024 * 1024;
/// A session's folder, Claude Code's id and label bounds, in bytes.
const MAX_TEXT_BYTES: usize = 4096;

/// What a session's runs may propose, from the daemon's own record (never the model's).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MayPropose {
    #[default]
    Any,
    Reply {
        bridge: BridgeId,
        r#in: EventId,
    },
}

/// A session as the host writes it, whole, each time.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: SessionId,
    /// Only `Lead` and `Subagent` have sessions (`Categorizer` runs headless).
    pub kind: AgentKind,
    /// `ReadOnly` for Lead and read-only subagents; `WriteFolders` for folder-writing subagents.
    pub capability: SubagentCapability,
    /// Workstream this session belongs to, if any.
    pub workstream: Option<WorkstreamId>,
    /// Parent Lead session for a spawned subagent.
    pub parent_session: Option<SessionId>,
    /// Playbook that triggered this session, if any.
    pub playbook: Option<PlaybookId>,
    /// Short human-readable label (e.g. a subagent's task title).
    pub label: Option<String>,
    /// Its working directory.
    pub cwd: String,
    /// Claude Code's native session id.
    pub claude_session_id: String,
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
    /// Optional queued turn persisted across restarts.
    pub queued_turn: Option<String>,
    /// Delivery cursor for events/presses.
    pub given_through: i64,
    pub pressed_through: i64,
    /// The rest of the host's record, as JSON core keeps and never reads; at most
    /// [`MAX_HOST_BYTES`].
    pub host: String,
}

impl std::fmt::Debug for SessionRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRecord")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("capability", &self.capability)
            .finish_non_exhaustive()
    }
}

/// What a write of a session did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub brief: SessionBrief,
    pub asks: AskChanges,
    pub pins: Vec<PinsChange>,
}

pub(super) struct SavedIn {
    pub(super) brief: SessionBrief,
    pub(super) withdrawn: Vec<AskRow>,
    pub(super) pins: Vec<PinsChange>,
}

/// A session as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSession {
    pub record: SessionRecord,
    pub live_pid: Option<u32>,
    pub entries_n: u64,
    pub entries_dropped: u64,
}

// ---------------------------------------------------------------------------------------------
// State transitions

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
        Some(Live) => matches!(to, Live | Queued | Working | Idle),
        Some(Done | Failed | Stopped) => matches!(to, Queued | Live),
    }
}

// ---------------------------------------------------------------------------------------------
// Columns & helpers

pub(crate) fn kind_name(kind: AgentKind) -> &'static str {
    kind.as_str()
}

pub(crate) fn kind_of(name: &str) -> Result<AgentKind, StoreError> {
    match name {
        "categorizer" => Ok(AgentKind::Categorizer),
        "lead" => Ok(AgentKind::Lead),
        "subagent" => Ok(AgentKind::Subagent),
        other => Err(StoreError::decode("agent kind", other)),
    }
}

pub(crate) fn capability_name(cap: SubagentCapability) -> &'static str {
    cap.as_str()
}

pub(crate) fn capability_of(name: &str) -> Result<SubagentCapability, StoreError> {
    match name {
        "read_only" => Ok(SubagentCapability::ReadOnly),
        "write_folders" => Ok(SubagentCapability::WriteFolders),
        other => Err(StoreError::decode("subagent capability", other)),
    }
}

fn text<T: std::str::FromStr>(value: String, what: &'static str) -> Result<T, StoreError>
where
    T::Err: std::fmt::Display,
{
    value.parse().map_err(|e| StoreError::decode(what, e))
}

const COLUMNS: &str = "s.id, s.kind, s.capability, s.workstream_id, s.parent_session_id,
     s.playbook_id, s.label, s.cwd, s.claude_session_id, s.model, s.state, s.started_at,
     s.ended_at, s.ran_ms, s.running_since, s.cost_micros, s.queued_turn, s.given_through,
     s.pressed_through, s.host, s.live_pid, s.entries_n, s.entries_dropped";

fn stored(row: &Row) -> Result<StoredSession, StoreError> {
    let opt_ns = |i: usize| -> Result<Option<Timestamp>, StoreError> {
        Ok(row.get::<_, Option<i64>>(i)?.map(from_ns))
    };
    let workstream: Option<String> = row.get(3)?;
    let parent: Option<String> = row.get(4)?;
    let playbook: Option<String> = row.get(5)?;
    let state: String = row.get(10)?;
    Ok(StoredSession {
        record: SessionRecord {
            id: text(row.get(0)?, "a session's id")?,
            kind: kind_of(&row.get::<_, String>(1)?)?,
            capability: capability_of(&row.get::<_, String>(2)?)?,
            workstream: workstream
                .map(|w| text(w, "a session's workstream"))
                .transpose()?,
            parent_session: parent.map(|p| text(p, "a session's parent")).transpose()?,
            playbook: playbook
                .map(|p| text(p, "a session's playbook"))
                .transpose()?,
            label: row.get(6)?,
            cwd: row.get(7)?,
            claude_session_id: row.get(8)?,
            model: text(row.get(9)?, "a session's model")?,
            state: serde_json::from_str(&state)
                .map_err(|e| StoreError::decode("a session's state", e))?,
            started_at: from_ns(row.get(11)?),
            ended_at: opt_ns(12)?,
            ran_ms: from_col(row.get(13)?, "a session's time")?,
            running_since: opt_ns(14)?,
            cost_micros: row
                .get::<_, Option<i64>>(15)?
                .map(|c| from_col(c, "a session's cost"))
                .transpose()?,
            queued_turn: row.get(16)?,
            given_through: row.get(17)?,
            pressed_through: row.get(18)?,
            host: row.get(19)?,
        },
        live_pid: row
            .get::<_, Option<i64>>(20)?
            .map(|p| u32::try_from(p).map_err(|e| StoreError::decode("a live pid", e)))
            .transpose()?,
        entries_n: from_col(row.get(21)?, "a session's entries")?,
        entries_dropped: from_col(row.get(22)?, "a session's entries")?,
    })
}

pub(super) fn read(conn: &Connection, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
    conn.prepare_cached(&sql(BY_ID))?
        .query_row([id.as_str()], |row| Ok(stored(row)))
        .optional()?
        .transpose()
}

fn playbook_ref(
    conn: &Connection,
    id: Option<&PlaybookId>,
) -> Result<Option<PlaybookRef>, StoreError> {
    let Some(id) = id else { return Ok(None) };
    let name: Option<String> = conn
        .prepare_cached("SELECT name FROM playbooks WHERE id = ?1")?
        .query_row([id.as_str()], |r| r.get(0))
        .optional()?;
    Ok(name.map(|name| PlaybookRef {
        id: id.clone(),
        name,
    }))
}

fn brief(conn: &Connection, r: &SessionRecord) -> Result<SessionBrief, StoreError> {
    Ok(SessionBrief {
        id: r.id.clone(),
        kind: r.kind,
        capability: (r.kind == AgentKind::Subagent).then_some(r.capability),
        parent_session: r.parent_session.clone(),
        workstream_id: r.workstream.clone(),
        workstream: workstream_title(conn, r.workstream.as_ref())?,
        playbook: playbook_ref(conn, r.playbook.as_ref())?,
        label: r.label.clone(),
        model: r.model.clone(),
        state: r.state.clone(),
        started_at: r.started_at,
        ended_at: r.ended_at,
        ran_ms: r.ran_ms,
        running_since: r.running_since,
        cost_micros: r.cost_micros,
    })
}

fn fitted(r: &SessionRecord) -> SessionState {
    let mut b = SessionBrief {
        id: r.id.clone(),
        kind: r.kind,
        capability: (r.kind == AgentKind::Subagent).then_some(r.capability),
        parent_session: None,
        workstream_id: None,
        workstream: None,
        playbook: None,
        label: None,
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
    if r.kind == AgentKind::Categorizer {
        return Err(invalid("kind", "categorizer has no session row"));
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
    for (path, value) in [("cwd", &r.cwd), ("claude_session_id", &r.claude_session_id)] {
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

fn same_session(was: &SessionRecord, now: &SessionRecord) -> Result<(), AgentsError> {
    let fixed = [
        ("kind", was.kind == now.kind),
        ("capability", was.capability == now.capability),
        ("parent_session", was.parent_session == now.parent_session),
        ("cwd", was.cwd == now.cwd),
        (
            "claude_session_id",
            was.claude_session_id == now.claude_session_id,
        ),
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

pub(super) const BY_ID: &str = "SELECT {COLUMNS} FROM agent_sessions s WHERE s.id = ?1";

pub(super) const CURRENT: &str =
    "SELECT {COLUMNS} FROM agent_sessions s INDEXED BY agent_sessions_current
     WHERE s.ended_at IS NULL ORDER BY s.rank, s.started_at DESC, s.seq DESC LIMIT ?1";

pub(super) const CURRENT_COUNT: &str =
    "SELECT count(*) FROM agent_sessions INDEXED BY agent_sessions_current WHERE ended_at IS NULL";

pub(super) const EARLIER: &str = "SELECT {COLUMNS}, s.seq FROM agent_sessions s
     WHERE s.ended_at IS NOT NULL
       AND (?1 IS NULL OR s.workstream_id = ?1)
       AND (s.ended_at, s.seq) < (?2, ?3)
     ORDER BY s.ended_at DESC, s.seq DESC LIMIT ?4";

pub(super) fn sql(template: &str) -> String {
    template.replace("{COLUMNS}", COLUMNS)
}

fn cursor(ended_at: i64, seq: i64) -> Result<Cursor, StoreError> {
    Cursor::try_from(format!("{ended_at}.{seq}").as_str())
        .map_err(|e| StoreError::decode("cursor", e))
}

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

type Ended = (SessionBrief, i64, i64);

fn earlier(
    conn: &Connection,
    workstream_id: Option<&WorkstreamId>,
    before: (i64, i64),
    limit: u32,
) -> Result<(Vec<Ended>, bool), StoreError> {
    let mut stmt = conn.prepare_cached(&sql(EARLIER))?;
    let ws = workstream_id.map(WorkstreamId::as_str);
    let mut rows = stmt.query(params![ws, before.0, before.1, i64::from(limit) + 1])?;
    let mut out = Vec::new();
    let mut more = false;
    while let Some(row) = rows.next()? {
        if out.len() == usize::try_from(limit).unwrap_or(usize::MAX) {
            more = true;
            break;
        }
        let s = stored(row)?;
        let seq: i64 = row.get(23)?;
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
    pub fn save_session(&mut self, r: &SessionRecord, at: Timestamp) -> Result<Saved, AgentsError> {
        self.save_session_with_guides(r, &[], at)
    }

    pub fn save_session_with_guides(
        &mut self,
        r: &SessionRecord,
        guides: &[RuleId],
        at: Timestamp,
    ) -> Result<Saved, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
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

    pub fn agent_session_record(
        &self,
        id: &SessionId,
    ) -> Result<Option<StoredSession>, StoreError> {
        read(&self.conn, id)
    }

    pub fn open_agent_sessions(&self) -> Result<Vec<StoredSession>, StoreError> {
        let restart = sql(
            "SELECT {COLUMNS} FROM agent_sessions s INDEXED BY agent_sessions_current
             WHERE s.ended_at IS NULL
             ORDER BY s.rank, s.started_at DESC, s.seq DESC",
        );
        let mut stmt = self.conn.prepare_cached(&restart)?;
        let rows = stmt.query_map([], |row| Ok(stored(row)))?;
        rows.map(|r| r?).collect()
    }

    pub fn session_brief(&self, id: &SessionId) -> Result<Option<SessionBrief>, StoreError> {
        let Some(s) = read(&self.conn, id)? else {
            return Ok(None);
        };
        let mut b = brief(&self.conn, &s.record)?;
        b.fit();
        Ok(Some(b))
    }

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
        known_session(&tx, id)?;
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
        let (page, more) = earlier(&self.conn, None, (i64::MAX, i64::MAX), page_limit(None))?;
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

    pub fn agents_page(&self, params: &ListAgents) -> Result<AgentPage, AgentsError> {
        let before = match &params.before {
            Some(c) => parse_cursor(&self.conn, c)?,
            None => (i64::MAX, i64::MAX),
        };
        let (page, more) = earlier(
            &self.conn,
            params.workstream_id.as_ref(),
            before,
            page_limit(params.limit),
        )?;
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
        if from == Some(Name::Live) && to == Name::Idle && r.queued_turn.is_some() {
            return Err(conflict(
                "a live session with a queued turn must return to queued, not idle",
            ));
        }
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
            tx.prepare_cached(
                "INSERT INTO agent_sessions (id, kind, capability, workstream_id, parent_session_id,
                   playbook_id, label, cwd, claude_session_id, model, state, state_name, live_id,
                   queued_turn, given_through, pressed_through, started_at, ended_at, ran_ms,
                   running_since, cost_micros, host)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                   ?17, ?18, ?19, ?20, ?21, ?22)",
            )?
            .execute(params![
                r.id.as_str(),
                kind_name(r.kind),
                capability_name(r.capability),
                r.workstream.as_ref().map(WorkstreamId::as_str),
                r.parent_session.as_ref().map(SessionId::as_str),
                r.playbook.as_ref().map(PlaybookId::as_str),
                r.label.as_deref(),
                r.cwd,
                r.claude_session_id,
                r.model.as_str(),
                state,
                to.as_str(),
                live,
                r.queued_turn.as_deref(),
                r.given_through,
                r.pressed_through,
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
                   ran_ms = ?8, running_since = ?9, cost_micros = ?10, host = ?11,
                   label = ?12, queued_turn = ?13, given_through = ?14, pressed_through = ?15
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
                r.label.as_deref(),
                r.queued_turn.as_deref(),
                r.given_through,
                r.pressed_through,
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
