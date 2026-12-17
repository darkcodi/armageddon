//! What each run fetched: the daemon's record of what a run saw, so `propose_action`'s context
//! objects come from it, by their ref, and never from the model. One the run never fetched is
//! refused; one dropped past the run's bounds is refused with words to fetch it again.

use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::ContextObject;
use armageddon_proto::requests::ObjectResult;
use armageddon_proto::{BridgeId, Timestamp};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use super::{AgentsError, conflict, invalid, known_session, ns};
use crate::store::{AgentAnswer, RequestState, Store, StoreError};

/// The records a run keeps, and their objects' bytes in all: past either, the oldest go.
pub const MAX_FETCHED: i64 = 1_000;
pub const MAX_FETCHED_BYTES: i64 = 8 * 1024 * 1024;
/// A ref, in bytes.
pub const MAX_REF_BYTES: usize = 512;
/// The dropped records a run remembers by their ref; past them, the oldest are forgotten and
/// read as never fetched.
const MAX_DROPPED: i64 = 10_000;

/// What the model is told when its proposal names a record no longer kept.
pub const FETCH_AGAIN: &str =
    "That object is no longer kept for this session: fetch it again, then propose.";

/// A record of what a run fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched {
    /// A bridge request's result: the object, as JSON.
    Object(String),
    /// An event it read, by its row.
    Event(i64),
}

/// Why a ref finds nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// The session never fetched it: made up.
    Never,
    /// Fetched, then dropped past its run's bounds: [`FETCH_AGAIN`].
    Dropped,
}

pub(super) const BY_REF: &str = "SELECT kind, object, event_rowid, dropped FROM agent_fetched
     WHERE session_seq = ?1 AND ref = ?2 ORDER BY dropped, seq DESC LIMIT 1";

pub(super) const OLDEST_KEPT: &str =
    "SELECT seq, bytes FROM agent_fetched WHERE run_seq = ?1 AND dropped = 0 ORDER BY seq LIMIT 1";

pub(super) const OLDEST_DROPPED: &str =
    "SELECT seq FROM agent_fetched WHERE run_seq = ?1 AND dropped = 1 ORDER BY seq LIMIT 1";

pub(super) const LATEST_RUN: &str = "SELECT s.seq, r.seq FROM agent_sessions s
     JOIN agent_runs r ON r.session_seq = s.seq WHERE s.id = ?1 ORDER BY r.n DESC LIMIT 1";

/// Only called for an agent's first resolution, while committing the outcome. A valid
/// wire answer can still be unusable as context. It must settle the request either way.
pub(in crate::store) fn capture(
    tx: &Transaction<'_>,
    answer: &AgentAnswer,
) -> Result<(), StoreError> {
    let request = &answer.request;
    if request.state != RequestState::Completed || request.kind.as_str() != "object" {
        return Ok(());
    }
    let Some(fetched_at) = request.finished_at else {
        return Ok(());
    };
    let Some(object) = request
        .outcome
        .as_ref()
        .and_then(|o| o.result.as_ref())
        .and_then(|v| serde_json::from_value::<ObjectResult>(v.clone()).ok())
    else {
        return Ok(());
    };
    let name = object.r#ref.as_str();
    if name.len() > MAX_REF_BYTES
        || request.params.get("ref").and_then(|v| v.as_str()) != Some(name)
    {
        return Ok(());
    }
    let context = ContextObject {
        bridge: request.bridge.clone(),
        fetched_at,
        object,
    };
    let Ok(json) = serde_json::to_string(&context) else {
        return Ok(());
    };
    if i64::try_from(json.len()).unwrap_or(i64::MAX) > MAX_FETCHED_BYTES {
        return Ok(());
    }
    let Some((session, run)) = tx
        .prepare_cached(LATEST_RUN)?
        .query_row([answer.session.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
    else {
        return Ok(());
    };
    Store::keep_fetched(
        tx,
        session,
        run,
        context.object.r#ref.as_str(),
        &Fetched::Object(json),
        fetched_at,
    )
}

impl Store {
    /// Records what the run `run` (under way) fetched, as `r#ref`. Past the run's
    /// [`MAX_FETCHED`] records or [`MAX_FETCHED_BYTES`], its oldest are dropped. An object
    /// larger than the bound alone is `invalid_params`.
    pub fn record_fetched(
        &mut self,
        run: &str,
        r#ref: &str,
        what: &Fetched,
        at: Timestamp,
    ) -> Result<(), AgentsError> {
        if r#ref.is_empty() || r#ref.len() > MAX_REF_BYTES {
            return Err(invalid("ref", format!("1 to {MAX_REF_BYTES} bytes")));
        }
        if let Fetched::Object(json) = what
            && let bytes = i64::try_from(json.len()).unwrap_or(i64::MAX)
            && bytes > MAX_FETCHED_BYTES
        {
            return Err(invalid(
                "object",
                format!("{bytes} bytes; a run keeps at most {MAX_FETCHED_BYTES}"),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: Option<(i64, i64, bool)> = tx
            .prepare_cached(
                "SELECT seq, session_seq, ended_at IS NULL FROM agent_runs WHERE run_id = ?1",
            )?
            .query_row([run], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        let Some((run_seq, session_seq, open)) = found else {
            return Err(AgentsError::NotFound("run"));
        };
        if !open {
            return Err(conflict("the run has ended"));
        }
        super::assistant::ordinary(&tx, session_seq)?;
        Self::keep_fetched(&tx, session_seq, run_seq, r#ref, what, at)?;
        tx.commit()?;
        Ok(())
    }

    fn keep_fetched(
        tx: &Transaction<'_>,
        session_seq: i64,
        run_seq: i64,
        r#ref: &str,
        what: &Fetched,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let (kind, object, event, bytes) = match what {
            Fetched::Object(json) => ("object", Some(json.as_str()), None, json.len()),
            Fetched::Event(rowid) => ("event", None, Some(*rowid), 0),
        };
        let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
        tx.prepare_cached(
            "INSERT INTO agent_fetched (session_seq, run_seq, ref, kind, object, event_rowid,
               bytes, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?
        .execute(params![
            session_seq,
            run_seq,
            r#ref,
            kind,
            object,
            event,
            bytes,
            ns(at)?
        ])?;
        let (mut n, mut total, mut dropped): (i64, i64, i64) = tx
            .prepare_cached("SELECT kept_n, kept_bytes, dropped_n FROM agent_runs WHERE seq = ?1")?
            .query_row([run_seq], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        n += 1;
        total += bytes;
        while n > MAX_FETCHED || total > MAX_FETCHED_BYTES {
            let Some((seq, size)) = tx
                .prepare_cached(OLDEST_KEPT)?
                .query_row([run_seq], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })
                .optional()?
            else {
                break;
            };
            tx.prepare_cached(
                "UPDATE agent_fetched SET dropped = 1, object = NULL, event_rowid = NULL,
                   bytes = 0 WHERE seq = ?1",
            )?
            .execute([seq])?;
            n -= 1;
            total -= size;
            dropped += 1;
        }
        while dropped > MAX_DROPPED {
            let Some(seq) = tx
                .prepare_cached(OLDEST_DROPPED)?
                .query_row([run_seq], |row| row.get::<_, i64>(0))
                .optional()?
            else {
                break;
            };
            tx.prepare_cached("DELETE FROM agent_fetched WHERE seq = ?1")?
                .execute([seq])?;
            dropped -= 1;
        }
        tx.prepare_cached(
            "UPDATE agent_runs SET kept_n = ?2, kept_bytes = ?3, dropped_n = ?4 WHERE seq = ?1",
        )?
        .execute(params![run_seq, n, total, dropped])?;
        Ok(())
    }

    /// Newest retained proposal object on this bridge, across the session's
    /// runs. An event can have the same id and other bridges can use the
    /// same ref. Stream the index backwards, decoding one object at a time.
    pub fn fetched_object(
        &self,
        session: &SessionId,
        bridge: &BridgeId,
        name: &str,
    ) -> Result<Result<ContextObject, Missing>, AgentsError> {
        let seq = known_session(&self.conn, session)?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT object FROM agent_fetched
             WHERE session_seq = ?1 AND ref = ?2 AND dropped = 0 AND kind = 'object'
             ORDER BY seq DESC",
        )?;
        let mut rows = stmt.query(params![seq, name])?;
        let mut other = false;
        while let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            let context: ContextObject = serde_json::from_str(&json)
                .map_err(|_| StoreError::decode("a fetched object", "invalid context"))?;
            if context.object.r#ref.as_str() != name {
                return Err(conflict("The fetched object has a different ref."));
            }
            if &context.bridge == bridge {
                return Ok(Ok(context));
            }
            other = true;
        }
        // Dropping clears the entire object including its bridge. A
        // tombstone can prompt a refetch but never supply context.
        if self
            .conn
            .prepare_cached(
                "SELECT 1 FROM agent_fetched
             WHERE session_seq = ?1 AND ref = ?2 AND dropped = 1 AND kind = 'object'",
            )?
            .exists(params![seq, name])?
        {
            return Ok(Err(Missing::Dropped));
        }
        if other {
            return Err(conflict("The fetched object belongs to another bridge."));
        }
        Ok(Err(Missing::Never))
    }

    /// What `session` fetched as `r#ref`, in any of its runs: the newest record kept, or why
    /// there is none. `not_found` for an unknown session.
    pub fn fetched(
        &self,
        session: &SessionId,
        r#ref: &str,
    ) -> Result<Result<Fetched, Missing>, AgentsError> {
        let seq = known_session(&self.conn, session)?;
        let row: Option<(String, Option<String>, Option<i64>, bool)> = self
            .conn
            .prepare_cached(BY_REF)?
            .query_row(params![seq, r#ref], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?;
        Ok(match row {
            None => Err(Missing::Never),
            Some((_, _, _, true)) => Err(Missing::Dropped),
            Some((kind, object, event, false)) => match (kind.as_str(), object, event) {
                ("object", Some(object), _) => Ok(Fetched::Object(object)),
                ("event", _, Some(rowid)) => Ok(Fetched::Event(rowid)),
                _ => return Err(StoreError::decode("a fetched record", kind).into()),
            },
        })
    }
}
