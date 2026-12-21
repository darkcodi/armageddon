//! A board card's line and agent ([`Line`], [`AgentNow`]): typed facts read from the rows they
//! name, never an agent's text (I4).

use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::agents::asks::{AskWhat, Call};
use armageddon_proto::local_api::proposals::{AgentKind, Cause, WatchFor};
use armageddon_proto::local_api::workstreams::{AgentNow, AgentState, AskOf, Line};
use rusqlite::{Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;

use super::at;
use crate::store::StoreError;

/// The oldest waiting ask of the workstream's sessions: [`Line::Asks`].
pub(in crate::store) const OLDEST_ASK: &str = "SELECT s.kind, a.what FROM agent_sessions s
     JOIN agent_asks a ON a.session_seq = s.seq AND a.state_name = 'waiting'
     WHERE s.workstream_id = ?1 ORDER BY a.asked_at, a.seq LIMIT 1";

/// The first pending or stale proposal of the workstream that needs you and has a cause:
/// [`Line::Decision`]. `seq` is creation order.
pub(in crate::store) const FIRST_DECISION: &str = "SELECT cause FROM proposals
     WHERE workstream_id = ?1 AND needs_you = 1 AND state_name IN ('pending', 'stale')
       AND cause IS NOT NULL
     ORDER BY seq LIMIT 1";

/// The oldest live watch: [`Line::WaitingOn`].
pub(in crate::store) const OLDEST_WATCH: &str = "SELECT watch, created_at FROM watches
     WHERE workstream_id = ?1 AND ended IS NULL ORDER BY created_at, id LIMIT 1";

/// The workstream's first open session by rank (needs you, working, the rest), then newest.
pub(in crate::store) const CURRENT_AGENT: &str =
    "SELECT kind, label, state_name FROM agent_sessions
     WHERE workstream_id = ?1 AND ended_at IS NULL
     ORDER BY rank, started_at DESC, seq DESC LIMIT 1";

pub(in crate::store) fn line(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<Option<Line>, StoreError> {
    if let Some((kind, what)) = one(conn, OLDEST_ASK, id, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let what: AskWhat = json("ask", &what)?;
        return Ok(Some(Line::Asks {
            kind: named("kind", &kind)?,
            of: ask_of(what),
        }));
    }
    if let Some(cause) = one(conn, FIRST_DECISION, id, |r| r.get::<_, String>(0))? {
        return Ok(Some(Line::Decision {
            cause: json::<Cause>("cause", &cause)?,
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
    Ok(None)
}

pub(in crate::store) fn agent(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<Option<AgentNow>, StoreError> {
    one(conn, CURRENT_AGENT, id, |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?
    .map(|(kind, label, state)| {
        Ok(AgentNow {
            kind: named::<AgentKind>("kind", &kind)?,
            label,
            state: named::<AgentState>("session state", &state)?,
        })
    })
    .transpose()
}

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

fn named<T: DeserializeOwned>(what: &'static str, name: &str) -> Result<T, StoreError> {
    serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .map_err(|e| StoreError::decode(what, e))
}
