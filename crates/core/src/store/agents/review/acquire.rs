//! Only the writer that inserts a new request can return Dispatch. A
//! restart observes waiting, or validates a first settlement. There is
//! no request replay and no separate review clock.
use super::{IntakeEvent, ReviewId, grant, head, ns};
use crate::store::agents::invalid;
use crate::store::{
    AgentsError, NewRequest, Store, StoreError, events, now_ns, requests, time::from_ns,
};
use armageddon_proto::{
    BridgeId, CommitSha, Ref, RequestCall, RequestId, RequestOutcome, Timestamp,
    events::ChangeState,
    local_api::ReviewMappingId,
    requests::{ChangeDiffResult, ObjectResult, RequestStatus},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum ReviewStep {
    /// Newly reserved and committed. Recheck after obtaining capacity.
    Dispatch(NewRequest),
    Waiting {
        request: RequestId,
        deadline: Timestamp,
    },
    /// Resume on capacity or a request settlement, not a tight rescan.
    Busy,
    Ready(Box<ReviewEvidence>),
    Stale,
    Failed,
    Expired,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ReviewRead {
    pub bridge: BridgeId,
    pub call: RequestCall,
    pub outcome: RequestOutcome,
}

/// Private handoff. Claim must revalidate the original triple and all
/// evidence in its writer transaction before assigning any session.
#[derive(Clone, PartialEq)]
pub struct ReviewEvidence {
    pub id: ReviewId,
    pub bridge: BridgeId,
    pub change: Ref,
    pub source: Vec<u8>,
    pub mapping: ReviewMappingId,
    pub trigger: IntakeEvent,
    pub head: CommitSha,
    pub object: ReviewRead,
    pub diff: ReviewRead,
}

impl std::fmt::Debug for ReviewEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewEvidence")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

const PAGE: &str =
    "SELECT seq FROM review_intake WHERE stage=?1 AND claimed=0 AND seq>?2 ORDER BY seq LIMIT ?3";
// V32 checks the current SHA. V30 also remembers contrary observations.
// A source clock ahead of the object read can make an apparently matching
// SHA stale even before this generation was acquired.
const CONTRARY: &str = "SELECT 1 FROM change_heads
 WHERE bridge_id=?1 AND subject=?2 AND link_source=?3 AND last_other_at>=?4";

const CLOSED: &str = "SELECT 1 FROM events
 WHERE bridge_id=?1 AND subject=?2 AND link_source=?3 AND occurred_at>=?4
 AND deleted=0 AND kind GLOB 'change.*' AND (kind IN ('change.closed','change.merged')
 OR json_extract(event,'$.fields.state') IN ('closed','merged'))";

const CURRENT: &str =
    "SELECT {EVENT_COLUMNS},r.link_source,r.mapping,r.workstream,r.sha,r.object_id,r.diff_id,q.outcome_at
 FROM review_intake r JOIN events e ON e.change_seq=r.seq
 LEFT JOIN requests q ON q.request_id=r.object_id AND q.state='completed'
  AND q.bridge_id=r.bridge_id AND q.kind='object'
 WHERE r.seq=?1 AND e.bridge_id=r.bridge_id AND e.link_source=r.link_source
 AND e.id=r.event_id AND e.subject=r.subject AND e.scope=r.scope
 AND e.occurred_at=r.occurred_at AND e.revision=r.revision AND e.deleted=0";
const PERMIT: &str = "SELECT 1 FROM review_intake r JOIN requests q ON q.request_id=r.waiting
 WHERE r.seq=?1 AND r.stage='waiting' AND r.waiting=?2 AND q.bridge_id=r.bridge_id
 AND q.state='created' AND q.deadline>?3 AND q.request_id=coalesce(r.diff_id,r.object_id)
 AND q.kind=CASE WHEN r.diff_id IS NULL THEN 'object' ELSE 'change.diff' END
 AND json_extract(q.params,'$.ref')=r.subject";
const CAPACITY: &str = "SELECT 1 FROM requests INDEXED BY review_capacity
 WHERE bridge_id=?1 AND state IN ('created','sent') LIMIT 1 OFFSET ?2";
// Bound the stored JSON before copying either read into Rust. The
// playbook admits at most 64 KiB per result.
const READ: &str = "SELECT params,deadline,outcome,outcome_at FROM requests
 WHERE request_id=?1 AND bridge_id=?2 AND kind=?3 AND state='completed'
 AND result_valid=1 AND length(CAST(result AS BLOB))<=65536 AND finished_at<deadline
 AND error IS NULL AND agent_session IS NULL";

struct Basis {
    trigger: IntakeEvent,
    source: Vec<u8>,
    mapping: ReviewMappingId,
    sha: Option<String>,
    object: Option<String>,
    diff: Option<String>,
}

fn corrupt() -> StoreError {
    StoreError::decode("review", "invalid stored acquisition")
}

fn current(conn: &Connection, id: ReviewId) -> Result<Option<Basis>, StoreError> {
    let mut stmt =
        conn.prepare_cached(&CURRENT.replace("{EVENT_COLUMNS}", events::EVENT_COLUMNS))?;
    let mut rows = stmt.query([id.0])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut event = events::read_event(row)?;
    event.event.raw = None;
    let Some(mapping) = grant(conn, &event.bridge, &event.event)? else {
        return Ok(None);
    };
    if mapping.as_str() != row.get::<_, String>(9)? {
        return Ok(None);
    }
    // Shared by reservation, the capacity permit, Ready, admission and
    // completion. A close may have arrived before an older request, or
    // the intake may already have been queued by an earlier version.
    let source: Vec<u8> = row.get(8)?;
    let bridge = event.bridge.as_str();
    let subject = event.event.subject.as_str();
    if conn.prepare_cached(CLOSED)?.exists(params![
        bridge,
        subject,
        source,
        ns(event.event.occurred_at)?
    ])? {
        return Ok(None);
    }
    // Use the object's source time as soon as its outcome is committed.
    // The diff and this machine's receipt time can both be later.
    let object_at: Option<i64> = row.get(14)?;
    let diff: Option<String> = row.get(13)?;
    if diff.is_some() && object_at.is_none() {
        return Ok(None);
    }
    if let Some(at) = object_at
        && conn
            .prepare_cached(CONTRARY)?
            .exists(params![bridge, subject, source, at])?
    {
        return Ok(None);
    }
    let sha: Option<String> = row.get(11)?;
    if let Some(observed) = head(conn, &event.bridge, &event.event.subject)?
        && (observed.is_none() || observed != sha)
    {
        return Ok(None);
    }
    let workstream = row
        .get::<_, Option<String>>(10)?
        .map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(|_| corrupt())?;
    Ok(Some(Basis {
        trigger: IntakeEvent {
            seq: id.0,
            event,
            workstream,
            answered: false,
            history: false,
        },
        source,
        mapping,
        sha,
        object: row.get(12)?,
        diff,
    }))
}

fn exact_params(change: &Ref) -> Map<String, Value> {
    Map::from_iter([("ref".to_owned(), Value::String(change.as_str().to_owned()))])
}

impl Basis {
    fn read(
        &self,
        conn: &Connection,
        key: &str,
        kind: &str,
    ) -> Result<Option<ReviewRead>, StoreError> {
        let event = &self.trigger.event;
        let Some((params, deadline, json, outcome_at)) = conn
            .prepare_cached(READ)?
            .query_row(params![key, event.bridge.as_str(), kind], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })
            .optional()?
        else {
            return Ok(None);
        };
        let expected = exact_params(&event.event.subject);
        let outcome: RequestOutcome = serde_json::from_str(&json).map_err(|_| corrupt())?;
        if outcome.request_id.as_str() != key
            || outcome_at != Some(ns(outcome.at)?)
            || outcome.status != RequestStatus::Completed
            || outcome.error.is_some()
            || serde_json::from_str::<Map<String, Value>>(&params).ok() != Some(expected.clone())
        {
            return Ok(None);
        }
        Ok(Some(ReviewRead {
            bridge: event.bridge.clone(),
            call: RequestCall {
                request_id: outcome.request_id.clone(),
                kind: kind.try_into().map_err(|_| corrupt())?,
                params: expected,
                deadline: from_ns(deadline),
            },
            outcome,
        }))
    }

    fn object_head(&self, read: &ReviewRead) -> Option<CommitSha> {
        let result = read.outcome.result_as::<ObjectResult>()?.ok()?;
        let event = &self.trigger.event.event;
        let fields = result.fields.change().ok()?;
        let sha = fields.head_sha?;
        let trigger = event.fields.change().ok()?;
        if result.r#ref != event.subject
            || fields.state != Some(ChangeState::Opened)
            || self.sha.as_ref().is_some_and(|s| s != sha.as_str())
            || trigger.head_sha.is_some_and(|s| s.as_str() != sha.as_str())
        {
            return None;
        }
        CommitSha::try_from(sha.as_str()).ok()
    }

    fn reserve(
        &self,
        conn: &Connection,
        now: jiff::Timestamp,
        deadline: jiff::Timestamp,
        max_open: u32,
    ) -> Result<ReviewStep, AgentsError> {
        let e = &self.trigger.event;
        if max_open == 0
            || conn
                .prepare_cached(CAPACITY)?
                .exists(params![e.bridge.as_str(), max_open - 1])?
        {
            return Ok(ReviewStep::Busy);
        }
        if deadline <= now {
            return Err(invalid("deadline", "the deadline has passed"));
        }
        let object = self.object.is_none();
        let request = NewRequest {
            id: crate::ids::request_id(now).map_err(StoreError::from)?,
            bridge: e.bridge.clone(),
            kind: if object { "object" } else { "change.diff" }
                .try_into()
                .map_err(|_| corrupt())?,
            params: exact_params(&e.event.subject),
            deadline: deadline.into(),
        };
        requests::insert(conn, &request, None, now)?;
        let sql = if object {
            "UPDATE review_intake SET stage='waiting',waiting=?2,object_id=?2
             WHERE seq=?1 AND stage='work' AND object_id IS NULL"
        } else {
            "UPDATE review_intake SET stage='waiting',waiting=?2,diff_id=?2,sha=?3
             WHERE seq=?1 AND stage='work' AND diff_id IS NULL"
        };
        let mut stmt = conn.prepare_cached(sql)?;
        let n = if object {
            stmt.execute(params![self.trigger.seq, request.id.as_str()])?
        } else {
            stmt.execute(params![self.trigger.seq, request.id.as_str(), self.sha])?
        };
        if n != 1 {
            return Err(corrupt().into());
        }
        Ok(ReviewStep::Dispatch(request))
    }
}

fn transition(
    conn: &Connection,
    id: ReviewId,
    now: jiff::Timestamp,
    deadline: jiff::Timestamp,
    max_open: u32,
) -> Result<ReviewStep, AgentsError> {
    let stage: Option<String> = conn
        .prepare_cached("SELECT stage FROM review_intake WHERE seq=?1")?
        .query_row([id.0], |r| r.get(0))
        .optional()?;
    match stage.as_deref() {
        Some("failed") => return Ok(ReviewStep::Failed),
        Some("expired") => return Ok(ReviewStep::Expired),
        Some("waiting" | "work" | "ready") => (),
        _ => return Ok(ReviewStep::Stale),
    }
    let Some(mut b) = current(conn, id)? else {
        return Ok(ReviewStep::Stale);
    };
    if stage.as_deref() == Some("waiting") {
        let (request, at): (String, i64) = conn
            .prepare_cached(
                "SELECT q.request_id,q.deadline
            FROM review_intake r JOIN requests q ON q.request_id=r.waiting WHERE r.seq=?1",
            )?
            .query_row([id.0], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if at <= now_ns(now)? {
            return Ok(ReviewStep::Expired);
        }
        return Ok(ReviewStep::Waiting {
            request: request.try_into().map_err(|_| corrupt())?,
            deadline: from_ns(at),
        });
    }
    if b.diff.is_some() || stage.as_deref() == Some("ready") {
        return finish_reads(conn, id, b);
    }
    let Some(key) = &b.object else {
        return b.reserve(conn, now, deadline, max_open);
    };
    let Some(object) = b.read(conn, key, "object")? else {
        return Ok(ReviewStep::Failed);
    };
    let Some(sha) = b.object_head(&object) else {
        return Ok(ReviewStep::Stale);
    };
    b.sha = Some(sha.as_str().to_owned());
    b.reserve(conn, now, deadline, max_open)
}

/// Revalidate a complete acquisition without any path to dispatch.
pub(super) fn ready(
    conn: &Connection,
    id: ReviewId,
) -> Result<Option<ReviewEvidence>, AgentsError> {
    if !conn
        .prepare_cached("SELECT 1 FROM review_intake WHERE seq=?1 AND stage='ready'")?
        .exists([id.0])?
    {
        return Ok(None);
    }
    let Some(b) = current(conn, id)? else {
        return Ok(None);
    };
    match finish_reads(conn, id, b)? {
        ReviewStep::Ready(e) => Ok(Some(*e)),
        _ => Ok(None),
    }
}

fn finish_reads(conn: &Connection, id: ReviewId, b: Basis) -> Result<ReviewStep, AgentsError> {
    let (Some(object_key), Some(key)) = (&b.object, &b.diff) else {
        return Ok(ReviewStep::Failed);
    };
    let Some(object) = b.read(conn, object_key, "object")? else {
        return Ok(ReviewStep::Failed);
    };
    let Some(sha) = b.object_head(&object) else {
        return Ok(ReviewStep::Stale);
    };
    let Some(diff) = b.read(conn, key, "change.diff")? else {
        return Ok(ReviewStep::Failed);
    };
    let Some(Ok(result)) = diff.outcome.result_as::<ChangeDiffResult>() else {
        return Ok(ReviewStep::Failed);
    };
    if result.head_sha != sha {
        return Ok(ReviewStep::Stale);
    }
    Ok(ReviewStep::Ready(Box::new(ReviewEvidence {
        id,
        bridge: b.trigger.event.bridge.clone(),
        change: b.trigger.event.event.subject.clone(),
        source: b.source,
        mapping: b.mapping,
        trigger: b.trigger,
        head: sha,
        object,
        diff,
    })))
}

impl Store {
    fn review_page(
        &self,
        stage: &str,
        after: Option<ReviewId>,
        limit: u32,
    ) -> Result<Vec<ReviewId>, AgentsError> {
        Ok(self
            .conn
            .prepare_cached(PAGE)?
            .query_map(
                params![stage, after.map_or(0, |i| i.0), limit.min(50)],
                |r| r.get(0).map(ReviewId),
            )?
            .collect::<Result<_, _>>()?)
    }

    /// Page once in ascending order. At capacity, retry on a request
    /// notification. Open waits are owned by the existing deadline sweep.
    pub fn review_work(
        &self,
        after: Option<ReviewId>,
        limit: u32,
    ) -> Result<Vec<ReviewId>, AgentsError> {
        self.review_page("work", after, limit)
    }

    /// For later session admission. IDs alone never establish permission.
    pub fn ready_reviews(
        &self,
        after: Option<ReviewId>,
        limit: u32,
    ) -> Result<Vec<ReviewId>, AgentsError> {
        self.review_page("ready", after, limit)
    }

    /// Read-only final guard for the original dispatcher after capacity.
    /// This never entitles a new dispatcher to resend an open request.
    pub fn review_request_current(
        &self,
        id: ReviewId,
        request: &RequestId,
        now: jiff::Timestamp,
    ) -> Result<bool, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let ok =
            tx.prepare_cached(PERMIT)?
                .exists(params![id.0, request.as_str(), now_ns(now)?])?
                && current(&tx, id)?.is_some();
        tx.commit()?;
        Ok(ok)
    }

    /// Revalidate and take at most one step. The supplied deadline and
    /// open-request limit apply only to a new reservation.
    pub fn advance_review(
        &mut self,
        id: ReviewId,
        now: jiff::Timestamp,
        deadline: jiff::Timestamp,
        max_open: u32,
    ) -> Result<ReviewStep, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx
            .prepare_cached("SELECT 1 FROM review_intake WHERE seq=?1 AND claimed=1")?
            .exists([id.0])?
        {
            return Ok(ReviewStep::Stale);
        }
        let step = transition(&tx, id, now, deadline, max_open)?;
        let end = match &step {
            ReviewStep::Stale => Some("stale"),
            ReviewStep::Failed => Some("failed"),
            ReviewStep::Expired => Some("expired"),
            ReviewStep::Ready(_) => Some("ready"),
            _ => None,
        };
        if let Some(end) = end {
            tx.execute(
                "UPDATE review_intake SET stage=?2,waiting=NULL WHERE seq=?1 AND stage<>?2",
                params![id.0, end],
            )?;
        }
        tx.commit()?;
        Ok(step)
    }
}

#[test]
fn acquisition_reads_use_index_ranges_in_order() {
    use super::{GRANT, HEAD, STAMP, triage};
    let s = Store::open_in_memory().unwrap();
    let c = s.connection();
    let queries = [
        (PAGE, "reviews_unclaimed"),
        (CURRENT, "events_by_change"),
        (CURRENT, "requests"),
        (CLOSED, "review_closed"),
        (CONTRARY, "change_heads"),
        (PERMIT, "requests"),
        (READ, "requests"),
        (CAPACITY, "review_capacity"),
        (GRANT, "review_projects"),
        (HEAD, "change_heads"),
        (STAMP, "events"),
        (triage::ANSWERED, "review_answers"),
        (triage::RANGE, "events_by_change"),
        (
            "UPDATE review_intake SET stage='work',waiting=NULL WHERE waiting=?1",
            "review_intake",
        ),
    ];
    for (sql, index) in queries {
        let sql = sql.replace("{EVENT_COLUMNS}", events::EVENT_COLUMNS);
        let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let bindings = vec![0; stmt.parameter_count()];
        let lines = stmt
            .query_map(rusqlite::params_from_iter(bindings), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            lines
                .iter()
                .all(|l| !l.contains("SCAN") && !l.contains("TEMP B-TREE"))
                && lines.iter().any(|l| l.contains(index)),
            "{sql} {lines:?}"
        );
    }
}
