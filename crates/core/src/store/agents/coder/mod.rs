//! The Coder's jobs (V47): one observed failure of a merge request's pipeline on a coder
//! project (`coder_intake`), and at most one local fix of it (`coder_jobs`), with its reserved
//! session, its private checkout and its end.
//!
//! Core keeps the agents' binding as the JSON the daemon wrote, compared whole and never
//! parsed for authority. What a job was observed from is frozen in its intake row: the
//! trigger event and the two object reads. What it may do today is read again on every
//! write: the coder project's consent, the bridge's declaration, the Coder's settings and the
//! workstream.
//!
//! A job's phase only moves forward: claimed, creating, prepared, started, finished,
//! cleanup, closed; or to finished from any open phase. Its owner, receipt, run, editor,
//! cancel bit, outcome and result are each written once (V47's triggers).

pub(in crate::store) mod intake;
mod write;

use armageddon_proto::local_api::agents::settings::RoleSettings;
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::{CoderMappingId, WorkstreamId, events::FoundEvent};
use armageddon_proto::{
    BridgeId, CommitSha, Hello, OpaqueId, Ref, RequestCall, RequestId, RequestOutcome, ScopeId,
    Timestamp, hello::Account, requests::RequestStatus,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use super::{AgentsError, conflict, ns, settings};
use crate::store::{NewRequest, StoreError, events, proposals, time::from_ns};

/// The exact observed failure a job answers: `generation` is its pipeline event's
/// `change_seq`, never reused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoderKey {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub pipeline: Ref,
    pub change: Ref,
    pub generation: u64,
}

/// One acquisition of a failed pipeline's reads (V50), by the `pipeline.failed` event's
/// `change_seq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AcquireId(pub(in crate::store) i64);

impl AcquireId {
    /// The acquisition's row: the trigger event's `change_seq`, positive.
    pub fn sequence(self) -> u64 {
        self.0.unsigned_abs()
    }
}

/// One step of an acquisition, as [`Store::advance_coder`](crate::store::Store::advance_coder)
/// derives it.
#[derive(Debug, PartialEq, Eq)]
pub enum CoderStep {
    /// Reserve and post this object read: the MR first, then the pipeline.
    Dispatch(NewRequest),
    /// A read is in flight: the ordinary request sweeper owns it, across a restart.
    Waiting {
        request: RequestId,
        deadline: Timestamp,
    },
    /// No bridge capacity for another read now.
    Busy,
    /// Both reads answered: the settle may run.
    Ready,
    Stale,
    Failed,
    Expired,
}

/// A job's whole identity. Every write compares all of it, `binding` byte for byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoderClaim {
    pub key: CoderKey,
    pub session: SessionId,
    /// Claude Code's id for the session.
    pub claude: String,
    /// The agents' binding as the daemon wrote it at claim.
    pub binding: String,
}

/// One frozen object read, as the bridge answered it.
#[derive(Clone, Debug, PartialEq)]
pub struct CoderRead {
    pub bridge: BridgeId,
    pub submitted_at: Timestamp,
    pub received_at: Timestamp,
    pub call: RequestCall,
    pub outcome: RequestOutcome,
}

/// The coder project as it is now, with what the bridge declares.
#[derive(Clone, Debug, PartialEq)]
pub struct CoderConsent {
    pub id: CoderMappingId,
    pub selection: [u8; 16],
    pub registration: [u8; 16],
    pub account: OpaqueId,
    pub project: Ref,
    pub scope: ScopeId,
    pub directory: String,
    pub repository: [u8; 32],
    /// The latest of its consent, the bridge's watch and the scope's declaration.
    pub watched_since: Timestamp,
    /// No problem latched, the bridge enabled and not being removed, at this registration.
    pub enabled: bool,
    pub system: armageddon_proto::System,
    pub hello_account: Account,
}

/// What a claim is built from and `fresh` checks again: the frozen observation and the
/// consent and settings of today.
#[derive(Clone, Debug, PartialEq)]
pub struct CoderFacts {
    pub workstream: WorkstreamId,
    pub head: CommitSha,
    pub trigger: FoundEvent,
    /// The trigger's registration (its event's link source).
    pub trigger_registration: Vec<u8>,
    pub change: CoderRead,
    pub pipeline: CoderRead,
    pub consent: CoderConsent,
    /// The Coder's settings revision and role, while the Coder is on.
    pub settings: (u32, RoleSettings),
}

/// What the daemon builds from the facts at claim.
pub struct CoderMade {
    pub binding: String,
    pub record: super::SessionRecord,
}

pub enum CoderClaimed {
    /// Not this failure, or no longer fixable.
    Refused,
    /// The first owner, in any phase.
    Existing(CoderClaim),
    New {
        claim: CoderClaim,
        facts: Box<CoderFacts>,
        saved: Box<super::Saved>,
    },
}

/// A checkout snapshot, as the agents serialized it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoderSnapshot {
    Creating(Vec<u8>),
    Prepared(Vec<u8>),
}

/// Who a started run's editor is: its boot, its pid and its start, recorded before it ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoderEditor {
    pub boot: [u8; 16],
    pub pid: u32,
    pub started: u64,
}

/// Where a job's checkout stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoderPhase {
    Open { started: bool },
    Finished { uncertain: bool },
    Cleanup,
}

/// A job whose checkout was never reported cleaned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoderKept {
    pub claim: CoderClaim,
    pub snapshot: Option<CoderSnapshot>,
    pub phase: CoderPhase,
    /// A push of this checkout's commit was proposed.
    pub commit: bool,
    /// What its finish kept: an Unverified job's result, as the daemon wrote it.
    pub result: Option<String>,
    /// A draft was made or finally refused.
    pub drafted: bool,
    /// Its coder project's directory, while that project is still enabled.
    pub directory: Option<String>,
    pub run: Option<String>,
    pub editor: Option<CoderEditor>,
}

/// What a push of a job's fix, or a read of its branch, needs of the job: whether or not
/// its checkout was cleaned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoderPushJob {
    pub claim: CoderClaim,
    /// Its Prepared snapshot (the checkout's receipt), if it got that far.
    pub receipt: Option<Vec<u8>>,
    /// Its coder project's directory, while that project is still enabled.
    pub directory: Option<String>,
    /// Its checkout was reported cleaned.
    pub cleaned: bool,
}

/// A push for the person to approve, as the daemon builds it from a ready fix. Core adds the
/// bridge, coder project, session and workstream from the job itself.
#[derive(Clone, Debug, PartialEq)]
pub struct CoderDraft {
    pub payload: armageddon_proto::local_action::GitPush,
    pub push: armageddon_proto::local_api::proposals::PushDiff,
    pub packet: armageddon_proto::local_api::proposals::Packet,
    /// The failed pipeline the fix answers.
    pub pipeline: Ref,
    pub evidence_at: Timestamp,
}

/// What became of a job's draft. A card or a refusal is final: the job keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoderProposed {
    Card(armageddon_proto::local_api::ProposalId),
    /// No card, now or ever: the push was refused, in these words.
    Refused(String),
    /// Not a finished, current, Unverified job with a fix to push: nothing was written.
    Gone,
}

/// What the caller makes of a finished job's recorded fix (its `result`), against the
/// draft it hands [`propose_coder_push`](crate::store::Store::propose_coder_push).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoderFix {
    /// A ready fix, and the draft is exactly its push.
    Ready,
    /// No fix ready to push: nothing is written.
    Unready,
    /// A ready fix, but the draft is another push: refused for good.
    Differs,
}

/// How a job ended, as `coder_jobs.outcome` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoderOutcome {
    Unverified,
    Failed,
    SandboxUnavailable,
    Stale,
    Stopped,
    Unsettled,
    UncertainExit,
    Interrupted,
}

impl CoderOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::Failed => "failed",
            Self::SandboxUnavailable => "sandbox_unavailable",
            Self::Stale => "stale",
            Self::Stopped => "stopped",
            Self::Unsettled => "unsettled",
            Self::UncertainExit => "uncertain_exit",
            Self::Interrupted => "interrupted",
        }
    }
    /// An editor may still run: the checkout is kept until a restart proves it gone.
    pub fn uncertain(self) -> bool {
        matches!(self, Self::Unsettled | Self::UncertainExit)
    }
}

/// What the settle's caller makes of an acquisition's reads: the agents' offline selection,
/// run inside the settle's transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoderSettled {
    /// The reads agree: this failure, at this head, its first failed job.
    Agrees { head: CommitSha, failed: String },
    /// The reads disagree, in one word kept on the row.
    Refused(&'static str),
    /// Its consent went while it was being read, in one word.
    Stale(&'static str),
    /// Unreadable now: no job, no retry.
    Failed,
}

/// One acquisition ready to settle: its row, both reads, the trigger and today's consent.
#[derive(Clone, Debug, PartialEq)]
pub struct CoderAcquired {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub coder: CoderMappingId,
    pub change: Ref,
    pub pipeline: Ref,
    /// The trigger, as the event record keeps it.
    pub trigger: FoundEvent,
    /// The trigger's registration (its event's link source, as `facts` reads it).
    pub trigger_registration: Vec<u8>,
    pub change_read: CoderRead,
    pub pipeline_read: CoderRead,
    pub consent: CoderConsent,
}

/// What one settle did. [`None`](Option::None) when the row was no longer at `ready`:
/// staled or settled by someone else, with its word on the row.
#[derive(Clone, Debug, PartialEq)]
pub enum SettleDone {
    /// The failure was recorded: its workstream's effects, to carry.
    Observed(Box<crate::effects::Executed>),
    /// Final, with the word the row keeps.
    Word(&'static str),
    /// Unreadable now: final, with no word.
    Failed,
}

/// One observed failure, its two reads committed, for [`Store::coder_observed`]. The
/// intake (M8d-coder-intake) is its one writer; tests use it directly.
///
/// [`Store::coder_observed`]: crate::store::Store::coder_observed
#[derive(Clone, Debug)]
pub struct CoderObserved {
    pub generation: u64,
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub coder: CoderMappingId,
    pub workstream: WorkstreamId,
    pub change: Ref,
    pub pipeline: Ref,
    pub head: CommitSha,
    /// The first of the event's failed jobs, for the board's line.
    pub failed: String,
    pub observed_at: Timestamp,
    pub change_read: RequestId,
    pub pipeline_read: RequestId,
}

fn corrupt() -> StoreError {
    StoreError::decode("coder job", "invalid stored job")
}

fn generation(key: &CoderKey) -> Result<i64, AgentsError> {
    i64::try_from(key.generation)
        .ok()
        .filter(|g| *g > 0)
        .ok_or_else(|| conflict("no such failure"))
}

// The intake row of a key, matched whole.
const INTAKE: &str = "SELECT coder_id,workstream,head,change_read,pipeline_read,
 stale_at IS NULL AND NOT EXISTS(SELECT 1 FROM coder_invalidations v WHERE v.generation=i.generation)
 FROM coder_intake i WHERE generation=?1 AND bridge_id=?2 AND registration=?3
 AND pipeline=?4 AND change=?5";

const TRIGGER: &str = "SELECT {EVENT_COLUMNS},
 coalesce(nullif(e.link_source,x''),(SELECT registration FROM commitment_alias a
  WHERE a.bridge_id=e.bridge_id))
 FROM events e WHERE e.change_seq=?1 AND e.bridge_id=?2";

const READ: &str = "SELECT kind,params,deadline,outcome,outcome_at,created_at,finished_at
 FROM requests WHERE request_id=?1 AND bridge_id=?2 AND state='completed'
 AND result_valid=1 AND error IS NULL AND agent_session IS NULL
 AND length(CAST(result AS BLOB))<=65536";

const CONSENT: &str = "SELECT c.id,c.selection,c.registration,c.account,c.project,c.scope,
 c.directory,c.repository,max(c.enabled_at,b.watched_since,coalesce(s.declared_at,0)),
 c.problem IS NULL AND b.enabled=1 AND b.removing=0 AND s.scope IS NOT NULL
  AND c.registration IS coalesce(nullif(b.link_source,x''),a.registration)
  AND NOT EXISTS(SELECT 1 FROM awaiting_hello w WHERE w.bridge_id=b.bridge_id),
 h.hello
 FROM coder_projects c JOIN bridges b ON b.bridge_id=c.bridge_id
 LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 LEFT JOIN hellos h ON h.bridge_id=b.bridge_id
 LEFT JOIN scopes s ON s.bridge_id=c.bridge_id AND s.scope=c.scope
 WHERE c.bridge_id=?1 AND c.id=?2";

const ACTIVE: &str = "SELECT 1 FROM workstreams WHERE id=?1 AND state NOT IN ('done','archived')";

fn read(conn: &Connection, bridge: &BridgeId, id: &str) -> Result<Option<CoderRead>, StoreError> {
    type Row = (String, String, i64, String, Option<i64>, i64, Option<i64>);
    let row: Option<Row> = conn
        .prepare_cached(READ)?
        .query_row(params![id, bridge.as_str()], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .optional()?;
    // `created_at` is the time the reservation was committed, before any byte left the daemon:
    // an inline answer has no `sent_at`, and an async bridge can stamp `outcome.at` before the
    // daemon records its 202 Accepted as `sent_at`.
    let Some((kind, params, deadline, outcome, outcome_at, submitted, Some(finished))) = row else {
        return Ok(None);
    };
    let outcome: RequestOutcome = serde_json::from_str(&outcome).map_err(|_| corrupt())?;
    let params: Map<String, Value> = serde_json::from_str(&params).map_err(|_| corrupt())?;
    if outcome.request_id.as_str() != id
        || outcome_at != Some(ns(outcome.at)?)
        || outcome.status != RequestStatus::Completed
    {
        return Ok(None);
    }
    Ok(Some(CoderRead {
        bridge: bridge.clone(),
        submitted_at: from_ns(submitted),
        received_at: from_ns(finished),
        call: RequestCall {
            request_id: outcome.request_id.clone(),
            kind: kind.try_into().map_err(|_| corrupt())?,
            params,
            deadline: from_ns(deadline),
        },
        outcome,
    }))
}

/// Today's consent of a coder project, or None once it is gone or its bridge declares no
/// account.
fn consent(
    conn: &Connection,
    bridge: &BridgeId,
    id: &str,
) -> Result<Option<CoderConsent>, StoreError> {
    type Row = (
        String,
        [u8; 16],
        [u8; 16],
        String,
        String,
        String,
        String,
        [u8; 32],
        i64,
        bool,
        Option<String>,
    );
    let row: Option<Row> = conn
        .prepare_cached(CONSENT)?
        .query_row(params![bridge.as_str(), id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })
        .optional()?;
    let Some((
        cid,
        selection,
        registration,
        account,
        project,
        scope,
        directory,
        repo,
        at,
        ok,
        hello,
    )) = row
    else {
        return Ok(None);
    };
    let Some(hello) = hello else {
        return Ok(None);
    };
    let hello: Hello = serde_json::from_str(&hello).map_err(|_| corrupt())?;
    let Some(hello_account) = hello.account else {
        return Ok(None);
    };
    Ok(Some(CoderConsent {
        id: cid.try_into().map_err(|_| corrupt())?,
        selection,
        registration,
        account: account.try_into().map_err(|_| corrupt())?,
        project: project.try_into().map_err(|_| corrupt())?,
        scope: scope.try_into().map_err(|_| corrupt())?,
        directory,
        repository: repo,
        watched_since: from_ns(at),
        enabled: ok,
        system: hello.system,
        hello_account,
    }))
}

/// The facts of a key while its failure may still be fixed: not stale, its consent the same
/// coder project with no problem, the Coder on and its workstream active. None otherwise.
pub(super) fn facts(conn: &Connection, key: &CoderKey) -> Result<Option<CoderFacts>, AgentsError> {
    let g = generation(key)?;
    type Row = (String, String, String, String, String, bool);
    let row: Option<Row> = conn
        .prepare_cached(INTAKE)?
        .query_row(
            params![
                g,
                key.bridge.as_str(),
                key.registration,
                key.pipeline.as_str(),
                key.change.as_str()
            ],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((coder, workstream, head, change_read, pipeline_read, true)) = row else {
        return Ok(None);
    };
    if !conn.prepare_cached(ACTIVE)?.exists([&workstream])? {
        return Ok(None);
    }
    let Some(settings) = settings::coder(conn)? else {
        return Ok(None);
    };
    let Some(consent) = consent(conn, &key.bridge, &coder)? else {
        return Ok(None);
    };
    if !consent.enabled || consent.registration != key.registration {
        return Ok(None);
    }
    let mut stmt =
        conn.prepare_cached(&TRIGGER.replace("{EVENT_COLUMNS}", events::EVENT_COLUMNS))?;
    let mut rows = stmt.query(params![g, key.bridge.as_str()])?;
    let Some(row) = rows.next()? else {
        return Err(corrupt().into());
    };
    let trigger = proposals::found(row)?;
    let trigger_registration: Option<Vec<u8>> = row.get(8)?;
    drop(rows);
    let (Some(change), Some(pipeline)) = (
        read(conn, &key.bridge, &change_read)?,
        read(conn, &key.bridge, &pipeline_read)?,
    ) else {
        return Err(corrupt().into());
    };
    Ok(Some(CoderFacts {
        workstream: workstream.try_into().map_err(|_| corrupt())?,
        head: head.try_into().map_err(|_| corrupt())?,
        trigger,
        trigger_registration: trigger_registration.unwrap_or_default(),
        change,
        pipeline,
        consent,
        settings,
    }))
}
