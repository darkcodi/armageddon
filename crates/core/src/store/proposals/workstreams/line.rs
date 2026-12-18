//! A board card's line and agent ([`Line`], [`AgentNow`]): typed facts read from the rows they
//! name, never an agent's text (I4). Each read is one indexed query of the workstream's own
//! rows, and the line stops at the first that holds, in [`Line`]'s order.
//!

use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::agents::asks::{AskWhat, Call};
use armageddon_proto::local_api::proposals::{AgentRole, Cause, WatchFor};
use armageddon_proto::local_api::workstreams::{AgentNow, AgentState, AskOf, Line};
use rusqlite::{Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;

use super::at;
use crate::store::StoreError;

/// The oldest waiting ask of the workstream's sessions: [`Line::Asks`].
pub(in crate::store) const OLDEST_ASK: &str = "SELECT s.role, a.what FROM agent_sessions s
     JOIN agent_asks a ON a.session_seq = s.seq AND a.state_name = 'waiting'
     WHERE s.workstream_id = ?1 ORDER BY a.asked_at, a.seq LIMIT 1";

/// The first pending or stale proposal of the workstream that needs you and has a cause:
/// [`Line::Decision`]. `seq` is creation order.
pub(in crate::store) const FIRST_DECISION: &str = "SELECT cause FROM proposals
     WHERE workstream_id = ?1 AND needs_you = 1 AND state_name IN ('pending', 'stale')
       AND cause IS NOT NULL
     ORDER BY seq LIMIT 1";

/// The newest Coder of the workstream still queued or working, and the first failed job of
/// the pipeline it fixes: [`Line::Fixing`]. Through the failures' own workstream index.
pub(in crate::store) const FIXING: &str = "SELECT s.role, i.failed FROM coder_intake i
     JOIN coder_jobs j ON j.generation = i.generation
     JOIN agent_sessions s ON s.id = j.session_id
     WHERE i.workstream = ?1 AND j.phase IN ('claimed', 'creating', 'prepared', 'started')
     ORDER BY j.claimed_at DESC, j.generation DESC LIMIT 1";

/// The oldest live watch: [`Line::WaitingOn`].
pub(in crate::store) const OLDEST_WATCH: &str = "SELECT watch, created_at FROM watches
     WHERE workstream_id = ?1 AND ended IS NULL ORDER BY created_at, id LIMIT 1";

/// The accepted `workstream.start` that made the workstream: [`Line::Started`]. Its own index
/// is core's `proposals_started`, on the same expression.
pub(in crate::store) const STARTED: &str = "SELECT cause FROM proposals
     WHERE state_name = 'accepted' AND json_extract(state, '$.workstream') = ?1
       AND cause IS NOT NULL
     LIMIT 1";

/// The workstream's first open session by the sessions' own rank (needs you, working, the
/// rest), then the newest: [`AgentNow`].
pub(in crate::store) const CURRENT_AGENT: &str = "SELECT role, state_name FROM agent_sessions
     WHERE workstream_id = ?1 AND ended_at IS NULL
     ORDER BY rank, started_at DESC, seq DESC LIMIT 1";

/// The card's line: the first of [`Line`]'s order that holds; `None` when none does.
pub(in crate::store) fn line(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<Option<Line>, StoreError> {
    if let Some((role, what)) = one(conn, OLDEST_ASK, id, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let what: AskWhat = json("ask", &what)?;
        return Ok(Some(Line::Asks {
            role: named("role", &role)?,
            of: ask_of(what),
        }));
    }
    if let Some(cause) = one(conn, FIRST_DECISION, id, |r| r.get::<_, String>(0))? {
        return Ok(Some(Line::Decision {
            cause: json::<Cause>("cause", &cause)?,
        }));
    }
    if let Some((role, failed)) = one(conn, FIXING, id, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        return Ok(Some(Line::Fixing {
            role: named("role", &role)?,
            failed,
        }));
    }
    if let Some((watch, since)) = one(conn, OLDEST_WATCH, id, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })? {
        return Ok(Some(Line::WaitingOn {
            watch: json::<WatchFor>("watch", &watch)?,
            since: at(since),
        }));
    }
    if let Some(cause) = one(conn, STARTED, id, |r| r.get::<_, String>(0))? {
        return Ok(Some(Line::Started {
            cause: json::<Cause>("cause", &cause)?,
        }));
    }
    Ok(None)
}

/// The card's agent: its first open session; `None` when it has none open.
pub(in crate::store) fn agent(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<Option<AgentNow>, StoreError> {
    one(conn, CURRENT_AGENT, id, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?
    .map(|(role, state)| {
        Ok(AgentNow {
            role: named::<AgentRole>("role", &role)?,
            state: named::<AgentState>("session state", &state)?,
        })
    })
    .transpose()
}

/// What an ask asks for, by its call: never its words, command or params.
fn ask_of(what: AskWhat) -> AskOf {
    match what {
        AskWhat::Question(_) => AskOf::Question,
        AskWhat::Permission(p) => match p.call {
            Call::Bash { .. } => AskOf::Command,
            Call::File { .. } => AskOf::File,
            Call::Bridge { bridge, kind, .. } => AskOf::Request { bridge, kind },
            Call::Other { .. } => AskOf::Tool,
        },
    }
}

fn one<T>(
    conn: &Connection,
    sql: &str,
    id: &WorkstreamId,
    read: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Option<T>, StoreError> {
    Ok(conn
        .prepare_cached(sql)?
        .query_row([id.as_str()], read)
        .optional()?)
}

fn json<T: DeserializeOwned>(what: &'static str, text: &str) -> Result<T, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::decode(what, e))
}

/// A stored name (`investigator`, `needs_you`) as the wire's value of the same name.
fn named<T: DeserializeOwned>(what: &'static str, name: &str) -> Result<T, StoreError> {
    serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .map_err(|e| StoreError::decode(what, e))
}
