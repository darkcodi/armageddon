//! Requests the daemon sends its bridges (SPEC §9.6, §13): each one's params and deadline, how
//! sending it went, and its outcome.
//!
//! A request is `created`, then `sent` once the bridge took it. Its outcome makes it
//! `completed` or `failed`, whatever came before, so a late outcome still lands, and lateness is
//! `outcome_at > deadline`. Sending that fails makes it `failed` with the error; a deadline that
//! passes first makes it `expired`.
//!
//! An outcome is final (SPEC §13.3): the same one again is a duplicate and changes nothing; a
//! different one is a conflict.

use std::collections::HashMap;

use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::{
    BridgeId, ErrorDetail, RequestId, RequestOutcome, Timestamp, jcs, requests::RequestStatus,
    vocab::RequestKind,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value};

use super::events::{EVENT_COLUMNS, read_event};
use super::time::{from_ns, to_ns};
use super::{AgentsError, Store, StoreError, StoredEvent, agents, now_ns};

/// A request about to be sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRequest {
    pub id: RequestId,
    pub bridge: BridgeId,
    pub kind: RequestKind,
    pub params: Map<String, Value>,
    pub deadline: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestState {
    Created,
    Sent,
    Completed,
    Failed,
    Expired,
}

impl RequestState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Sent => "sent",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Expired => "expired",
        }
    }

    fn parse(text: &str) -> Result<Self, StoreError> {
        Ok(match text {
            "created" => Self::Created,
            "sent" => Self::Sent,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "expired" => Self::Expired,
            other => return Err(StoreError::decode("request state", other)),
        })
    }
}

/// How a request's result was checked against its kind's type or `result_schema`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResultCheck {
    /// The outcome has no result.
    None,
    Valid,
    /// It failed its check: the first problem, with its path.
    Invalid(String),
}

/// A request as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRequest {
    pub id: RequestId,
    pub bridge: BridgeId,
    pub kind: RequestKind,
    pub params: Map<String, Value>,
    pub deadline: Timestamp,
    pub state: RequestState,
    pub created_at: Timestamp,
    pub sent_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    /// Why sending failed, or the outcome's own error.
    pub error: Option<ErrorDetail>,
    pub outcome: Option<StoredOutcome>,
}

/// A request's outcome as it came (SPEC §13.3), with its result's check.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredOutcome {
    pub status: RequestStatus,
    pub at: Timestamp,
    pub events: u32,
    /// Only a result that passed its check: one that failed is never given as valid.
    pub result: Option<Value>,
    /// Why the result was refused, when it was.
    pub invalid_result: Option<String>,
}

/// What [`Store::record_outcome`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    Stored,
    /// The same outcome was stored already: nothing changed.
    Duplicate,
    /// Another outcome was stored already: nothing changed.
    Conflict,
    /// No request of this bridge has this id.
    Unknown,
}

const COLUMNS: &str = "request_id, bridge_id, kind, params, deadline, state, created_at, sent_at,
     finished_at, error, outcome_status, outcome_at, events, result, result_valid, result_problem";

/// Only a newly created request should be sent to the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentRequestStart {
    Created,
    Pending(RequestId),
}

/// What the host needs to resume one wait. Match the request id as well as the key,
/// since another read may reuse the key after this one settled.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentAnswer {
    pub session: SessionId,
    pub key: String,
    pub request: StoredRequest,
}

/// Changed public requests and first resolutions to carry to the host in this store job.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestChanges {
    pub ids: Vec<RequestId>,
    pub answers: Vec<AgentAnswer>,
}

pub(super) const PENDING: &str = "SELECT {COLUMNS} FROM requests
    WHERE agent_session = ?1 AND agent_key = ?2 AND state IN ('created', 'sent')";
pub(super) const LAST_CALL: &str = "SELECT {COLUMNS}, agent_ended_at, agent_error FROM requests
    WHERE agent_session = ?1 AND agent_key = ?2 ORDER BY rowid DESC LIMIT 1";
pub(super) const RUNNING: &str =
    "SELECT 1 FROM agent_runs WHERE session_seq = ?1 AND ended_at IS NULL";
pub(super) const FAILED: &str = "UPDATE requests SET state = 'failed', finished_at = ?2, error = ?3,
    agent_ended_at = CASE WHEN agent_session IS NOT NULL THEN ?2 END,
    agent_error = CASE WHEN agent_session IS NOT NULL THEN ?3 END
    WHERE request_id = ?1 AND state IN ('created', 'sent') RETURNING request_id, agent_session, agent_key";
pub(super) const EXPIRED: &str = "UPDATE requests SET state = 'expired', finished_at = ?1,
    agent_ended_at = CASE WHEN agent_session IS NOT NULL THEN ?1 END
    WHERE state IN ('created', 'sent') AND deadline <= ?1 RETURNING request_id, agent_session, agent_key";
pub(super) const PRIOR: &str =
    "SELECT bridge_id, outcome, agent_session, agent_key, state IN ('created', 'sent')
    FROM requests WHERE request_id = ?1";

pub(super) fn sql(query: &str) -> String {
    query.replace("{COLUMNS}", COLUMNS)
}

pub(super) fn insert(
    conn: &Connection,
    request: &NewRequest,
    owner: Option<(&SessionId, &str)>,
    now: jiff::Timestamp,
) -> Result<(), StoreError> {
    let now = now_ns(now)?;
    let deadline = to_ns(request.deadline).ok_or(StoreError::Clock(request.deadline))?;
    let params =
        serde_json::to_string(&request.params).map_err(|e| StoreError::decode("params", e))?;
    conn.execute(
        "INSERT INTO requests (request_id, bridge_id, kind, params, deadline, state, created_at, agent_session, agent_key)
         VALUES (?1, ?2, ?3, ?4, ?5, 'created', ?6, ?7, ?8)",
        params![
            request.id.as_str(),
            request.bridge.as_str(),
            request.kind.as_str(),
            params,
            deadline,
            now,
            owner.map(|(s, _)| s.as_str()),
            owner.map(|(_, k)| k)
        ],
    )?;
    Ok(())
}

impl RequestChanges {
    fn record(
        &mut self,
        tx: &Transaction<'_>,
        id: RequestId,
        session: Option<String>,
        key: Option<String>,
    ) -> Result<(), StoreError> {
        if let Some(session) = session {
            let session =
                SessionId::try_from(session).map_err(|e| StoreError::decode("session", e))?;
            let key = key.ok_or_else(|| StoreError::decode("request", "missing agent key"))?;
            let request = lookup(tx, &id)?
                .ok_or_else(|| StoreError::decode("request", "missing after update"))?;
            let answer = AgentAnswer {
                session,
                key,
                request,
            };
            agents::fetched::capture(tx, &answer)?;
            self.answers.push(answer);
        }
        agents::incident::session::request::receipt::settle(tx, &id)?;
        self.ids.push(id);
        Ok(())
    }
}

fn resolve(
    conn: &mut Connection,
    statement: &str,
    bindings: impl rusqlite::Params,
) -> Result<RequestChanges, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut changes = RequestChanges::default();
    {
        let mut stmt = tx.prepare_cached(statement)?;
        let mut rows = stmt.query(bindings)?;
        while let Some(row) = rows.next()? {
            let id = RequestId::try_from(row.get::<_, String>(0)?)
                .map_err(|e| StoreError::decode("request id", e))?;
            changes.record(&tx, id, row.get(1)?, row.get(2)?)?;
        }
    }
    tx.commit()?;
    Ok(changes)
}

fn lookup(conn: &Connection, id: &RequestId) -> Result<Option<StoredRequest>, StoreError> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM requests WHERE request_id = ?1"
    ))?
    .query_row([id.as_str()], |row| Ok(read_request(row)))
    .optional()?
    .transpose()
}

struct Prior {
    bridge: String,
    canonical: Option<String>,
    session: Option<String>,
    key: Option<String>,
    pending: bool,
}

impl Store {
    /// Keeps a request before it is sent, `created`.
    pub fn new_request(
        &mut self,
        request: &NewRequest,
        now: jiff::Timestamp,
    ) -> Result<(), StoreError> {
        insert(&self.conn, request, None, now)
    }

    /// Start a read on behalf of a running session. A retry of a pending read gets
    /// its original id, even if the process has since ended.
    pub fn new_agent_request(
        &mut self,
        request: &NewRequest,
        session: &SessionId,
        key: &str,
        now: jiff::Timestamp,
    ) -> Result<AgentRequestStart, AgentsError> {
        if key.len() != 64
            || !key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(AgentsError::Invalid {
                path: "key",
                message: "expected 64 lowercase hex digits".into(),
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = agents::known_session(&tx, session)?;
        agents::assistant::ordinary(&tx, seq)?;
        let pending = tx
            .prepare_cached(&sql(PENDING))?
            .query_row(params![session.as_str(), key], |row| Ok(read_request(row)))
            .optional()?
            .transpose()?;
        if let Some(pending) = pending {
            if pending.bridge != request.bridge
                || pending.kind != request.kind
                || pending.params != request.params
            {
                return Err(AgentsError::Conflict(
                    "a different request is pending for this key".into(),
                ));
            }
            return Ok(AgentRequestStart::Pending(pending.id));
        }
        if !tx.prepare_cached(RUNNING)?.exists([seq])? {
            return Err(AgentsError::Conflict(
                "no run is open for this session".into(),
            ));
        }
        insert(&tx, request, Some((session, key)), now)?;
        tx.commit()?;
        Ok(AgentRequestStart::Created)
    }

    /// Recover the latest wait under this key. A public outcome can arrive after a
    /// local failure or expiry. The session still receives the original resolution.
    pub fn agent_request(
        &self,
        session: &SessionId,
        key: &str,
    ) -> Result<Option<StoredRequest>, AgentsError> {
        let mut stmt = self.conn.prepare_cached(&sql(LAST_CALL))?;
        let mut rows = stmt.query(params![session.as_str(), key])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let mut request = read_request(row)?;
        if let Some(at) = row.get::<_, Option<i64>>(16)? {
            request.finished_at = Some(from_ns(at));
            request.outcome = None;
            request.error = row
                .get::<_, Option<String>>(17)?
                .map(|e| serde_json::from_str(&e).map_err(|e| StoreError::decode("agent error", e)))
                .transpose()?;
            request.state = if request.error.is_some() {
                RequestState::Failed
            } else {
                RequestState::Expired
            };
        }
        Ok(Some(request))
    }

    /// The bridge took it: `sent`, unless it has moved on already.
    pub fn request_sent(&mut self, id: &RequestId, now: jiff::Timestamp) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE requests SET state = 'sent', sent_at = ?2
             WHERE request_id = ?1 AND state = 'created'",
            params![id.as_str(), now_ns(now)?],
        )?;
        Ok(())
    }

    /// Sending it failed, or the bridge refused it: `failed` with why, unless an outcome or the
    /// deadline came first.
    pub fn request_failed(
        &mut self,
        id: &RequestId,
        error: &ErrorDetail,
        now: jiff::Timestamp,
    ) -> Result<(), StoreError> {
        self.request_failed_with_changes(id, error, now).map(|_| ())
    }

    /// A delivery failure wins only while the request still waits.
    pub fn request_failed_with_changes(
        &mut self,
        id: &RequestId,
        error: &ErrorDetail,
        now: jiff::Timestamp,
    ) -> Result<RequestChanges, StoreError> {
        let error = serde_json::to_string(error).map_err(|e| StoreError::decode("error", e))?;
        resolve(
            &mut self.conn,
            FAILED,
            params![id.as_str(), now_ns(now)?, error],
        )
    }

    /// Marks `expired` every request still `created` or `sent` whose deadline is at or before
    /// `now`, and gives their ids.
    pub fn expire_requests(&mut self, now: jiff::Timestamp) -> Result<Vec<RequestId>, StoreError> {
        Ok(self.expire_requests_with_changes(now)?.ids)
    }

    /// Expiries with the agent waits they ended, for the daemon's sweeper.
    pub fn expire_requests_with_changes(
        &mut self,
        now: jiff::Timestamp,
    ) -> Result<RequestChanges, StoreError> {
        resolve(&mut self.conn, EXPIRED, [now_ns(now)?])
    }

    /// The earliest deadline of a request still `created` or `sent`.
    pub fn next_deadline(&self) -> Result<Option<Timestamp>, StoreError> {
        let ns: Option<i64> = self.conn.query_row(
            "SELECT min(deadline) FROM requests WHERE state IN ('created', 'sent')",
            [],
            |row| row.get(0),
        )?;
        Ok(ns.map(from_ns))
    }

    /// How many of `bridge`'s requests are still `created` or `sent`.
    pub fn open_requests(&self, bridge: &BridgeId) -> Result<u32, StoreError> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM requests WHERE bridge_id = ?1 AND state IN ('created', 'sent')",
            params![bridge.as_str()],
            |row| row.get(0),
        )?)
    }

    /// Keeps a request's outcome (SPEC §13.3), whatever its state, unless one is kept already.
    pub fn record_outcome(
        &mut self,
        bridge: &BridgeId,
        outcome: &RequestOutcome,
        check: &ResultCheck,
        now: jiff::Timestamp,
    ) -> Result<Recorded, StoreError> {
        Ok(self
            .record_outcome_with_changes(bridge, outcome, check, now)?
            .0)
    }

    /// Keep the public outcome and, only on the first resolution, answer the agent and
    /// capture its checked object in the same transaction.
    pub fn record_outcome_with_changes(
        &mut self,
        bridge: &BridgeId,
        outcome: &RequestOutcome,
        check: &ResultCheck,
        now: jiff::Timestamp,
    ) -> Result<(Recorded, RequestChanges), StoreError> {
        let mut changes = RequestChanges::default();
        let now = now_ns(now)?;
        let canonical = serde_json::to_value(outcome)
            .map_err(|e| StoreError::decode("outcome", e))
            .and_then(|v| jcs::to_string(&v).map_err(|e| StoreError::decode("outcome", e)))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found = tx
            .query_row(PRIOR, params![outcome.request_id.as_str()], |row| {
                Ok(Prior {
                    bridge: row.get(0)?,
                    canonical: row.get(1)?,
                    session: row.get(2)?,
                    key: row.get(3)?,
                    pending: row.get(4)?,
                })
            })
            .optional()?;
        let recorded = match found {
            None => Recorded::Unknown,
            Some(row) if row.bridge != bridge.as_str() => Recorded::Unknown,
            Some(row) if row.canonical.as_ref() == Some(&canonical) => Recorded::Duplicate,
            Some(row) if row.canonical.is_some() => Recorded::Conflict,
            Some(row) => {
                let at = to_ns(outcome.at).ok_or(StoreError::Clock(outcome.at))?;
                let (state, error) = match outcome.status {
                    RequestStatus::Completed => ("completed", None),
                    RequestStatus::Failed => (
                        "failed",
                        outcome
                            .error
                            .as_ref()
                            .map(serde_json::to_string)
                            .transpose()
                            .map_err(|e| StoreError::decode("error", e))?,
                    ),
                };
                let result = outcome
                    .result
                    .as_ref()
                    .map(|r| serde_json::to_string(r.as_value()))
                    .transpose()
                    .map_err(|e| StoreError::decode("result", e))?;
                let (valid, problem) = match check {
                    ResultCheck::None => (None, None),
                    ResultCheck::Valid => (Some(true), None),
                    ResultCheck::Invalid(problem) => (Some(false), Some(problem.as_str())),
                };
                tx.execute(
                    "UPDATE requests SET state = ?2, finished_at = ?3, error = ?4, outcome = ?5,
                       outcome_status = ?6, outcome_at = ?7, events = ?8, result = ?9,
                       result_valid = ?10, result_problem = ?11
                     WHERE request_id = ?1",
                    params![
                        outcome.request_id.as_str(),
                        state,
                        now,
                        error,
                        canonical,
                        state,
                        at,
                        outcome.events,
                        result.filter(|_| valid.is_some()),
                        valid,
                        problem
                    ],
                )?;
                let session = if row.pending { row.session } else { None };
                changes.record(&tx, outcome.request_id.clone(), session, row.key)?;
                Recorded::Stored
            }
        };
        tx.commit()?;
        Ok((recorded, changes))
    }

    pub fn request(&self, id: &RequestId) -> Result<Option<StoredRequest>, StoreError> {
        lookup(&self.conn, id)
    }

    /// The kinds of those of `ids` that are `bridge`'s requests.
    pub fn request_kinds(
        &self,
        bridge: &BridgeId,
        ids: &[&RequestId],
    ) -> Result<HashMap<RequestId, RequestKind>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT kind FROM requests WHERE request_id = ?1 AND bridge_id = ?2")?;
        let mut kinds = HashMap::new();
        for id in ids {
            let kind: Option<String> = stmt
                .query_row(params![id.as_str(), bridge.as_str()], |row| row.get(0))
                .optional()?;
            if let Some(kind) = kind {
                let kind =
                    RequestKind::try_from(kind).map_err(|e| StoreError::decode("kind", e))?;
                kinds.insert((*id).clone(), kind);
            }
        }
        Ok(kinds)
    }

    /// The events `bridge` pushed for request `id` (SPEC §13.2), oldest first.
    pub fn request_events(
        &self,
        bridge: &BridgeId,
        id: &RequestId,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM events e
             WHERE e.request_id = ?1 AND e.bridge_id = ?2
             ORDER BY e.occurred_at, e.rowid"
        ))?;
        let mut rows = stmt.query(params![id.as_str(), bridge.as_str()])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(read_event(row)?);
        }
        Ok(events)
    }
}

fn read_request(row: &rusqlite::Row<'_>) -> Result<StoredRequest, StoreError> {
    let text = |i: usize| -> Result<String, StoreError> { Ok(row.get::<_, String>(i)?) };
    let json = |what: &'static str, i: usize| -> Result<Option<Value>, StoreError> {
        row.get::<_, Option<String>>(i)?
            .map(|t| serde_json::from_str(&t).map_err(|e| StoreError::decode(what, e)))
            .transpose()
    };
    let params = match json("params", 3)? {
        Some(Value::Object(map)) => map,
        other => return Err(StoreError::decode("params", format!("{other:?}"))),
    };
    let error = json("error", 9)?
        .map(|v| serde_json::from_value(v).map_err(|e| StoreError::decode("error", e)))
        .transpose()?;
    let outcome_status: Option<String> = row.get(10)?;
    let outcome = match outcome_status.as_deref() {
        None => None,
        Some(status) => {
            let valid: Option<bool> = row.get(14)?;
            Some(StoredOutcome {
                status: match status {
                    "completed" => RequestStatus::Completed,
                    "failed" => RequestStatus::Failed,
                    other => return Err(StoreError::decode("outcome status", other)),
                },
                at: from_ns(row.get(11)?),
                events: row.get(12)?,
                result: json("result", 13)?.filter(|_| valid == Some(true)),
                invalid_result: row.get(15)?,
            })
        }
    };
    Ok(StoredRequest {
        id: RequestId::try_from(text(0)?).map_err(|e| StoreError::decode("request id", e))?,
        bridge: BridgeId::try_from(text(1)?).map_err(|e| StoreError::decode("bridge id", e))?,
        kind: RequestKind::try_from(text(2)?).map_err(|e| StoreError::decode("kind", e))?,
        params,
        deadline: from_ns(row.get(4)?),
        state: RequestState::parse(&text(5)?)?,
        created_at: from_ns(row.get(6)?),
        sent_at: row.get::<_, Option<i64>>(7)?.map(from_ns),
        finished_at: row.get::<_, Option<i64>>(8)?.map(from_ns),
        error,
        outcome,
    })
}
