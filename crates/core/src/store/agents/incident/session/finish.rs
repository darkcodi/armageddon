//! Writer-only handoff from the deterministic saved search. The callback
//! consumes Dispatch::settle synchronously. Never use a model or user-supplied
//! payload as a substitute for that rendering.
use super::*;
use crate::effects::Executed;
use armageddon_proto::{
    BridgeId, Hello, Ref, StandardEventKind, Window,
    local_api::{
        ProposalId,
        agents::{incident::IncidentChannel, transcript::Entry},
        pins::{PinsChange, SetPin},
        proposals::{Chart, Context, Packet, Point},
    },
    payloads::MessageSend,
};

pub struct IncidentFinish {
    pub claim: IncidentClaim,
    pub run: String,
    pub request: RequestId,
    pub key: String,
    pub started_at: Timestamp,
    pub record: SessionRecord,
    pub failed: SessionRecord,
}

pub struct IncidentDestination {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub enabled: bool,
    pub hello: Hello,
}

#[derive(PartialEq, Eq)]
pub struct IncidentSample {
    pub event: EventId,
    pub revision: u32,
    pub point: Point,
}

pub struct IncidentReport {
    pub session: SessionId,
    pub request: RequestId,
    pub window: Window,
    pub searched_at: Timestamp,
    pub outcome_at: Timestamp,
    pub received_at: Timestamp,
    pub metric: String,
    pub unit: String,
    pub span_seconds: u32,
    pub samples: Vec<IncidentSample>,
    pub at_limit: bool,
    pub chart: Option<Chart>,
}

pub struct IncidentBasis {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub subject: Ref,
    pub scope: ScopeId,
    pub trigger: EventId,
    pub revision: u32,
    pub kind: StandardEventKind,
    pub severity: Option<Severity>,
    pub occurred_at: Timestamp,
    pub revised_at: Timestamp,
    pub value: Number,
    pub threshold: Option<Number>,
    pub mapping_revision: NonZeroU64,
    pub channel: IncidentChannel,
    pub channel_registration: [u8; 16],
    pub session: SessionId,
    pub request: RequestId,
    pub searched_at: Timestamp,
    pub outcome_at: Timestamp,
    pub received_at: Timestamp,
    pub span_seconds: u32,
    pub window: Window,
    pub samples: Vec<IncidentSample>,
    pub at_limit: bool,
}

pub struct IncidentCard {
    pub basis: IncidentBasis,
    pub payload: MessageSend,
    pub packet: Packet,
    pub context: Context,
}

pub struct IncidentPublication {
    pub report: IncidentReport,
    pub draft: Option<IncidentCard>,
    pub pin: Option<SetPin>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncidentResult {
    Published,
    Reported,
    Stale,
    Replay,
}

pub struct IncidentFinished {
    pub result: IncidentResult,
    pub saved: Option<Saved>,
    pub entries: Vec<Entry>,
    pub proposal: Option<ProposalId>,
    pub executed: Executed,
}

use crate::store::{
    IncidentReceipt, IncidentResolution, PayloadCheck, RunOutcome, agents::entries, proposals,
};
use armageddon_proto::{
    BridgeState, StandardActionKind,
    local_api::agents::transcript::{EntryWhat, Outcome, ToolCall},
    requests::RequestStatus,
};
use rusqlite::Transaction;

const FINISH: &str =
    "SELECT i.terminal FROM incident_sessions i JOIN incident_reads d ON d.session_id=i.session_id
 WHERE i.session_id=?1 AND i.run=?2 AND i.request=?3 AND i.search_key=?4
 AND d.request=i.request AND d.started=?5";
const PAID: &str = "SELECT 1 FROM incident_sessions i JOIN agent_ledger l ON l.run_id=i.ledger
 JOIN incident_reads d ON d.request=i.request WHERE i.session_id=?1 AND i.writer=?2
 AND d.state='ready' AND d.attempts>0 AND l.role='investigator' AND l.session=?3
 AND l.most=0 AND l.usd=0 AND l.session_total=0 AND l.estimated=0 AND l.failed=0
 AND l.charged_at BETWEEN max(l.at,d.received) AND ?4";

/// The configured route at finish. Evidence already matched its
/// registration, account, scope and declaration in this transaction.
enum Route {
    Unrouted,
    Ready(Box<IncidentDestination>),
    /// Same route, not currently Ok. Report without a post.
    Unavailable,
    Changed,
}

fn destination(conn: &Connection, r: &IncidentReceipt) -> Result<Route, StoreError> {
    let m = r.grant.evidence.mapping.as_ref().ok_or_else(corrupt)?;
    let Some(c) = &m.config.channel else {
        return Ok(Route::Unrouted);
    };
    let registration = m.channel_registration.ok_or_else(corrupt)?;
    // source::current checked the exact live registration and scope in this transaction.
    let raw: String = conn.query_row(
        "SELECT hello FROM hellos WHERE bridge_id=?1",
        [c.bridge.as_str()],
        |row| row.get(0),
    )?;
    let h: Hello = serde_json::from_str(&raw).map_err(|_| corrupt())?;
    if !h.check().is_empty()
        || h.system.as_str() != "slack"
        || h.account.as_ref().map(|a| &a.id) != Some(&c.account)
        || !h
            .action_kinds
            .iter()
            .any(|a| a.kind == StandardActionKind::MessageSend)
        || !h
            .scopes
            .iter()
            .any(|s| s.id == c.scope && s.kind == "channel")
        || c.to.system() != "slack"
        || c.to.ref_type() != "channel"
        || c.scope.as_str().strip_prefix("channel:") != Some(c.to.key())
    {
        return Ok(Route::Changed);
    }
    if h.state != BridgeState::Ok {
        return Ok(Route::Unavailable);
    }
    Ok(Route::Ready(Box::new(IncidentDestination {
        bridge: c.bridge.clone(),
        registration,
        enabled: true,
        hello: h,
    })))
}

fn verified(
    tx: &Transaction,
    f: &IncidentFinish,
    writer: Option<[u8; 16]>,
    at: Timestamp,
    now: Timestamp,
) -> Result<Option<IncidentReceipt>, AgentsError> {
    let c = &f.claim;
    if !tx
        .prepare_cached(PAID)?
        .exists(params![c.session.as_str(), writer, c.claude, ns(at)?])?
    {
        return Ok(None);
    }
    let IncidentResolution::Ready(r) = request::resolution(tx, &c.session, &f.request, now, true)?
    else {
        return Ok(None);
    };
    let g = &r.grant;
    let o = &r.outcome;
    if g.claim != *c
        || g.run != f.run
        || g.key != f.key
        || g.started_at != f.started_at
        || o.request_id != f.request
        || o.at < g.started_at
        || o.at > r.received_at
        || o.status != RequestStatus::Completed
        || o.result.is_some()
        || o.error.is_some()
        || usize::try_from(o.events).ok() != Some(r.hits.len())
        || !request::receipt::valid(g, &r.hits)
        || r.hits
            .iter()
            .any(|h| h.revised_at > r.received_at || h.observed_at > r.received_at)
    {
        return Ok(None);
    }
    Ok(Some(*r))
}
impl Store {
    /// Only the synchronous deterministic Dispatch::settle adapter may supply
    /// the projection. Never consult the network or a model inside the writer.
    pub fn finish_incident(
        &mut self,
        finish: &IncidentFinish,
        check: &dyn PayloadCheck,
        now: Timestamp,
        settle: impl FnOnce(
            &IncidentReceipt,
            Option<&IncidentDestination>,
        ) -> Option<IncidentPublication>,
    ) -> Result<IncidentFinished, AgentsError> {
        let f = finish;
        let c = &f.claim;
        let r = &f.record;
        let reject = || conflict("invalid searched incident completion");
        let at = r.ended_at.ok_or_else(reject)?;
        if !fixed(r, c)
            || at > now
            || r.running_since.is_some()
            || r.cost_micros != Some(0)
            || !matches!(&r.state,SessionState::Done{summary:Some(s)} if s=="Search completed.")
            || !close::valid_end(c, &f.failed, close::IncidentEnd::Failed)
            || f.failed.ended_at != Some(at)
            || f.failed.ran_ms != r.ran_ms
        {
            return Err(reject());
        }
        let digest: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&(
                "incident-search-finish-v1",
                &f.run,
                &f.request,
                &f.key,
                f.started_at,
                at,
                r.ran_ms,
                &r.host,
                &f.failed.host,
            ))
            .map_err(|_| corrupt())?,
        )
        .into();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !owner(&tx, c)? {
            return Err(reject());
        }
        let prior: Option<[u8; 32]> = tx
            .prepare_cached(FINISH)?
            .query_row(
                params![
                    c.session.as_str(),
                    f.run,
                    f.request.as_str(),
                    f.key,
                    ns(f.started_at)?
                ],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(reject)?;
        if let Some(previous) = prior {
            if previous != digest {
                return Err(reject());
            }
            return Ok(IncidentFinished {
                result: IncidentResult::Replay,
                saved: None,
                entries: vec![],
                proposal: None,
                executed: Executed::default(),
            });
        }
        let old = sessions::read(&tx, &c.session)?.ok_or_else(corrupt)?.record;
        let since = old.running_since.ok_or_else(reject)?;
        if !initial(&old, c)
            || !tx.prepare_cached(LIVE)?.exists([c.session.as_str()])?
            || at < since
            || u64::try_from(at.as_jiff().as_millisecond() - since.as_jiff().as_millisecond()).ok()
                != Some(r.ran_ms)
        {
            return Err(reject());
        }
        let mut published = None;
        if let Some(receipt) = verified(&tx, f, self.incident_writer, at, now)? {
            // A changed route never reaches the adapter. An unavailable one
            // settles like an unrouted search and core refuses any post.
            let route = match destination(&tx, &receipt)? {
                Route::Unrouted => Some((None, false)),
                Route::Ready(d) => Some((Some(*d), false)),
                Route::Unavailable => Some((None, true)),
                Route::Changed => None,
            };
            if let Some((dest, unavailable)) = route
                && let Some(publication) = settle(&receipt, dest.as_ref())
            {
                published =
                    proposals::incident::publish(&tx, &receipt, publication, unavailable, check)?;
            }
        }
        let mut result = IncidentFinished {
            result: IncidentResult::Stale,
            saved: None,
            entries: vec![],
            proposal: None,
            executed: Executed::default(),
        };
        let (record, outcome) = if published.is_some() {
            (r, RunOutcome::Rested)
        } else {
            (&f.failed, RunOutcome::Failed)
        };
        let closed = close::complete(&tx, c, true, record, outcome, digest)?;
        result.saved = closed.saved;
        result.entries = closed.entries;
        let run_activity = closed.activity;
        if let Some(p) = published {
            let seq = known_session(&tx, &c.session)?;
            let mut append = |what| -> Result<(), AgentsError> {
                let n = entries::append_in(&tx, seq, at, &what)?;
                result.entries.push(Entry { n, at, what });
                Ok(())
            };
            append(EntryWhat::Words { text: p.words })?;
            result.result = IncidentResult::Reported;
            if let Some(id) = p.proposal {
                append(EntryWhat::Tool {
                    call: ToolCall::ProposeAction {
                        proposal: Some(id.clone()),
                    },
                    outcome: Some(Outcome::default()),
                    took_ms: None,
                })?;
                result.proposal = Some(id);
                result.result = IncidentResult::Published;
            }
            result.executed = p.executed;
            // `publish` inserted the On-call pin while the session was still active, and
            // `close::complete` closed the session in this same transaction. Fold its final
            // resting state into `result.executed.pins` so subscribers see one `Changed` push
            // (born resting, after any `Removed`) instead of a phantom active flash.
            if let Some(saved) = result.saved.as_mut() {
                saved.pins.retain(|change| {
                    if let PinsChange::Changed { pin } = change
                        && let Some(slot) = result.executed.pins.iter_mut().find(|existing| {
                            matches!(existing, PinsChange::Changed { pin: old } if old.id == pin.id)
                        })
                    {
                        *slot = change.clone();
                        false
                    } else {
                        true
                    }
                });
            }
        }
        result.executed.activity.extend(run_activity);
        tx.commit()?;
        Ok(result)
    }
}
