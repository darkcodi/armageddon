//! The Coder's acquisition of a failed pipeline (V50) and what may still be offered.
//!
//! A `pipeline.failed` event that names one merge request on a coder project with no problem,
//! fresh as the review intake means it and while the Coder is on, is stamped into
//! `coder_acquire` at ingest and promoted to work at the triage cursor's commit. The two
//! object reads — the merge request, then the pipeline — are reserved one at a time by the
//! committing writer only; a read in flight belongs to the ordinary request sweeper, across a
//! restart. When both have answered, the settle runs the agents' offline selection inside its
//! transaction and records the failure, on the merge request's active workstream or a new one.
//!
//! An open acquisition goes stale at ingest, by its first cause: a later pipeline of its merge
//! request, that merge request closed or merged, or its trigger tombstoned (by the row's
//! pipeline column). An observed failure whose job hasn't started goes stale the same way. A
//! started job keeps its row; its push card goes stale by its own rules. The daemon offers the
//! Coder each open failure with no job, oldest first.

use armageddon_proto::{BridgeId, Event, Ref, RequestId, events::FieldValue};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{AcquireId, CoderAcquired, CoderKey, CoderStep, settings};
use crate::store::AgentsError;
use crate::store::time::{from_ns, to_ns};
use crate::store::{NewRequest, Store, StoreError, events, now_ns, proposals, requests};

/// Most acquisitions one page advances, settles or offers.
const MOST: usize = 50;

/// Only a job's claim and checkout come before it starts: its run is not yet admitted.
macro_rules! unstarted {
    () => {
        "NOT EXISTS(SELECT 1 FROM coder_jobs j WHERE j.generation=i.generation
  AND j.phase NOT IN ('claimed','creating','prepared'))"
    };
}

// Another pipeline event on the MR, at or after its trigger. The trigger itself delivered again
// changes nothing; its new revision moves its change seq, and the row names a trigger no more.
const PIPELINE: &str = concat!(
    "UPDATE coder_intake AS i SET stale_at=?3,stale_why='pipeline'
 WHERE i.bridge_id=?1 AND i.change=?2 AND i.stale_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM events t WHERE t.change_seq=i.generation
  AND (t.id=?4 OR t.occurred_at>?5)) AND ",
    unstarted!()
);

// The same cause, one still being acquired: no job exists yet to keep it.
const A_PIPELINE: &str = "UPDATE coder_acquire AS a SET stage='stale',why='pipeline',waiting=NULL
 WHERE a.bridge_id=?1 AND a.change=?2 AND a.stage IN ('intake','work','waiting','ready')
 AND NOT EXISTS(SELECT 1 FROM events t WHERE t.change_seq=a.seq
  AND (t.id=?3 OR t.occurred_at>?4))";

// The MR closed or merged at or after the trigger. An older report arriving late doesn't count.
const ENDED: &str = concat!(
    "UPDATE coder_intake AS i SET stale_at=?3,stale_why=?4
 WHERE i.bridge_id=?1 AND i.change=?2 AND i.stale_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM events t WHERE t.change_seq=i.generation AND t.occurred_at>?5)
 AND ",
    unstarted!()
);

const A_ENDED: &str = "UPDATE coder_acquire AS a SET stage='stale',why=?3,waiting=NULL
 WHERE a.bridge_id=?1 AND a.change=?2 AND a.stage IN ('intake','work','waiting','ready')
 AND NOT EXISTS(SELECT 1 FROM events t WHERE t.change_seq=a.seq AND t.occurred_at>?4)";

// A tombstone leaves no live pipeline.failed event at the row's seq, so the rows it left are
// found by the row's pipeline column.
const A_TOMBSTONE: &str = "UPDATE coder_acquire SET stage='stale',why='pipeline',waiting=NULL
 WHERE bridge_id=?1 AND pipeline=?2 AND stage IN ('intake','work','waiting','ready')
 AND NOT EXISTS(SELECT 1 FROM events t WHERE t.change_seq=coder_acquire.seq
  AND t.deleted=0 AND t.kind='pipeline.failed')";

const I_TOMBSTONE: &str = concat!(
    "UPDATE coder_intake AS i SET stale_at=?3,stale_why='pipeline'
 WHERE i.bridge_id=?1 AND i.pipeline=?2 AND i.stale_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM events t WHERE t.change_seq=i.generation
  AND t.deleted=0 AND t.kind='pipeline.failed') AND ",
    unstarted!()
);

const UNOFFERED: &str = "SELECT generation,bridge_id,registration,pipeline,change
 FROM coder_intake i WHERE generation>?1 AND stale_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM coder_jobs j WHERE j.generation=i.generation)
 AND NOT EXISTS(SELECT 1 FROM coder_invalidations v WHERE v.generation=i.generation)
 ORDER BY generation LIMIT ?2";

/// One acquisition, stamped from its trigger event: the coder project is still granted, on the
/// source the event came under, and the failure is fresh as the review intake means it.
const STAMP: &str = "INSERT INTO coder_acquire
 (seq,bridge_id,link_source,scope,coder_id,registration,change,pipeline,stage)
 SELECT e.change_seq,e.bridge_id,e.link_source,e.scope,c.id,
  coalesce(nullif(e.link_source,x''),a.registration),?2,e.subject,'intake'
 FROM events e
 LEFT JOIN commitment_alias a ON a.bridge_id=e.bridge_id
 JOIN coder_projects c ON c.bridge_id=e.bridge_id AND c.scope=e.scope AND c.problem IS NULL
  AND c.registration IS coalesce(nullif(e.link_source,x''),a.registration)
 JOIN bridges b ON b.bridge_id=e.bridge_id AND b.enabled=1 AND b.removing=0
 JOIN scopes s ON s.bridge_id=e.bridge_id AND s.scope=e.scope
 WHERE e.change_seq=?1 AND e.link_source IS NOT NULL
  AND coalesce(nullif(e.link_source,x''),a.registration) IS NOT NULL
  AND e.occurred_at>=max(coalesce(c.enabled_at,0),coalesce(b.watched_since,0),
   coalesce(s.declared_at,0))";

/// The promotion's grant, as the stamp took it: the same project, still enabled and problemless.
const PROMOTE: &str = "UPDATE coder_acquire SET stage='work' WHERE seq=?1 AND stage='intake'
 AND EXISTS(SELECT 1 FROM events e WHERE e.change_seq=?1 AND e.deleted=0
  AND e.kind='pipeline.failed' AND e.subject=coder_acquire.pipeline)
 AND EXISTS(SELECT 1 FROM coder_projects c JOIN bridges b ON b.bridge_id=c.bridge_id
  WHERE c.bridge_id=coder_acquire.bridge_id AND c.scope=coder_acquire.scope
   AND c.id=coder_acquire.coder_id AND c.registration IS coder_acquire.registration
   AND c.problem IS NULL AND b.enabled=1 AND b.removing=0)";

/// The trigger, by the row's pipeline column: live, and still the failed pipeline it was.
const LIVE: &str = "SELECT 1 FROM events WHERE change_seq=?1 AND subject=?2
 AND kind='pipeline.failed' AND deleted=0";

/// One acquisition row, as one step's inputs.
const ACQUIRE: &str = "SELECT stage,bridge_id,registration,coder_id,change,pipeline,
 change_read,pipeline_read,waiting FROM coder_acquire WHERE seq=?1";

// The open stages are named exactly as V50's partial indexes write them, so the planner can
// use those: `stage='work'` alone is not provably inside the index's WHERE.
const WORK: &str = "SELECT seq,change_read IS NOT NULL AND pipeline_read IS NULL FROM coder_acquire
 WHERE stage='work' AND stage IN ('intake','work','waiting','ready')
 AND seq>?1 ORDER BY seq LIMIT ?2";

const READY: &str = "SELECT seq FROM coder_acquire
 WHERE stage='ready' AND stage IN ('intake','work','waiting','ready')
 AND seq>?1 ORDER BY seq LIMIT ?2";

const CAPACITY: &str = "SELECT 1 FROM requests INDEXED BY review_capacity
    WHERE bridge_id=?1 AND state IN ('created','sent') LIMIT 1 OFFSET ?2";

const PENDING: &str = "SELECT state,deadline FROM requests
    WHERE request_id=?1 AND bridge_id=?2 AND kind='object' AND params=?3
    AND state IN ('created','sent') AND created_at<=?4 AND agent_session IS NULL";

// The MR ended at or after the trigger: judged at the settle, from the events on the MR.
const SETTLE_ENDED: &str = "SELECT e.kind,coalesce(json_extract(e.event,'$.fields.state'),'')
 FROM events e JOIN events t ON t.change_seq=?1
 WHERE e.bridge_id=?2 AND e.subject=?3 AND e.deleted=0 AND e.kind GLOB 'change.*'
 AND (e.kind IN ('change.closed','change.merged')
  OR json_extract(e.event,'$.fields.state') IN ('closed','merged'))
 AND e.occurred_at>=t.occurred_at ORDER BY e.occurred_at LIMIT 1";

// Another pipeline on the MR at or after the trigger: judged at the settle too, in case it
// arrived before the trigger was stamped. `CROSS JOIN` keeps `event_refs` outer so SQLite
// visits only events that reference this MR, never every event on the bridge.
const SETTLE_PIPELINE: &str = "SELECT 1 FROM events t
 CROSS JOIN event_refs r
 CROSS JOIN events e ON e.rowid=r.event
 WHERE t.change_seq=?1 AND r.ref=?3 AND e.bridge_id=?2 AND e.deleted=0
 AND e.kind GLOB 'pipeline.*' AND e.id<>t.id AND e.occurred_at>=t.occurred_at LIMIT 1";

fn corrupt() -> StoreError {
    StoreError::decode("coder acquisition", "invalid stored acquisition")
}

impl Store {
    /// Enable the Coder's acquisition of new failures for this store only. Call before
    /// `begin_intake` while the worker that reads and settles them will run. Repeated calls do
    /// nothing. The shared triage cursor survives a restart even without the worker.
    pub fn enable_coder_intake(&mut self) {
        self.coder_intake_enabled = true;
    }
}

/// In the ingesting transaction, for every event it accepted, kept or revised.
pub(in crate::store) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    now: i64,
    can_stamp: bool,
) -> Result<(), StoreError> {
    if event.deleted {
        // A tombstone of a trigger: the rows it left, by their pipeline column.
        conn.prepare_cached(A_TOMBSTONE)?
            .execute(params![bridge.as_str(), event.subject.as_str()])?;
        conn.prepare_cached(I_TOMBSTONE)?.execute(params![
            bridge.as_str(),
            event.subject.as_str(),
            now
        ])?;
        return Ok(());
    }
    let kind = event.kind.as_str();
    let at = to_ns(event.occurred_at);
    if kind.starts_with("pipeline.") {
        for mr in event
            .refs
            .iter()
            .filter(|r| r.system() == "gitlab" && r.ref_type() == "mr")
        {
            conn.prepare_cached(PIPELINE)?.execute(params![
                bridge.as_str(),
                mr.as_str(),
                now,
                event.id.as_str(),
                at
            ])?;
            conn.prepare_cached(A_PIPELINE)?.execute(params![
                bridge.as_str(),
                mr.as_str(),
                event.id.as_str(),
                at
            ])?;
        }
    } else if kind.starts_with("change.")
        && event.subject.ref_type() == "mr"
        && let Some(why) = ended(event)
    {
        conn.prepare_cached(ENDED)?.execute(params![
            bridge.as_str(),
            event.subject.as_str(),
            now,
            why,
            at
        ])?;
        conn.prepare_cached(A_ENDED)?.execute(params![
            bridge.as_str(),
            event.subject.as_str(),
            why,
            at
        ])?;
    }
    if can_stamp
        && kind == "pipeline.failed"
        && event.edited_at.is_none()
        && conn
            .prepare_cached("SELECT 1 FROM agent_intake WHERE only=1")?
            .exists([])?
        && settings::coder(conn)?.is_some()
    {
        let mrs: Vec<&Ref> = event
            .refs
            .iter()
            .filter(|r| r.system() == "gitlab" && r.ref_type() == "mr")
            .collect();
        if let [mr] = mrs.as_slice() {
            let seq = events::last_change(conn)?;
            conn.prepare_cached(STAMP)?
                .execute(params![seq, mr.as_str()])?;
        }
    }
    Ok(())
}

/// Closed or merged, by the event's kind or the state it reports.
fn ended(event: &Event) -> Option<&'static str> {
    let state = match event.fields.get("state") {
        Some(FieldValue::String(s)) => s.as_str(),
        _ => "",
    };
    match (event.kind.as_str(), state) {
        ("change.merged", _) | (_, "merged") => Some("merged"),
        ("change.closed", _) | (_, "closed") => Some("closed"),
        _ => None,
    }
}

/// The cursor commit's promotion: only a row whose trigger is still the failed pipeline it
/// was, on a project still granted. A tombstoned or revised trigger ends stale here.
pub(in crate::store) fn select(conn: &Connection, seq: i64) -> Result<bool, StoreError> {
    let pipeline: Option<String> = conn
        .prepare_cached("SELECT pipeline FROM coder_acquire WHERE seq=?1 AND stage='intake'")?
        .query_row([seq], |r| r.get(0))
        .optional()?;
    let Some(pipeline) = pipeline else {
        return Ok(false);
    };
    if !conn.prepare_cached(LIVE)?.exists(params![seq, pipeline])? {
        conn.prepare_cached(
            "UPDATE coder_acquire SET stage='stale',why='pipeline',waiting=NULL
             WHERE seq=?1 AND stage='intake'",
        )?
        .execute([seq])?;
        return Ok(false);
    }
    if settings::coder(conn)?.is_none() {
        conn.prepare_cached(
            "UPDATE coder_acquire SET stage='stale',why='disabled',waiting=NULL
             WHERE seq=?1 AND stage='intake'",
        )?
        .execute([seq])?;
        return Ok(false);
    }
    Ok(conn.prepare_cached(PROMOTE)?.execute([seq])? == 1)
}

/// One acquisition row, as one step's inputs.
struct Loaded {
    stage: String,
    bridge: String,
    registration: [u8; 16],
    coder: String,
    change: String,
    pipeline: String,
    change_read: Option<String>,
    pipeline_read: Option<String>,
    waiting: Option<String>,
}

fn load(conn: &Connection, seq: i64) -> Result<Option<Loaded>, StoreError> {
    Ok(conn
        .prepare_cached(ACQUIRE)?
        .query_row([seq], |r| {
            Ok(Loaded {
                stage: r.get(0)?,
                bridge: r.get(1)?,
                registration: r.get(2)?,
                coder: r.get(3)?,
                change: r.get(4)?,
                pipeline: r.get(5)?,
                change_read: r.get(6)?,
                pipeline_read: r.get(7)?,
                waiting: r.get(8)?,
            })
        })
        .optional()?)
}

impl Loaded {
    /// The read not made yet, as (bridge, subject): the merge request first, then the
    /// pipeline. None once both are made.
    fn unread(&self) -> Option<(&str, &str)> {
        if self.change_read.is_none() {
            Some((&self.bridge, &self.change))
        } else if self.pipeline_read.is_none() {
            Some((&self.bridge, &self.pipeline))
        } else {
            None
        }
    }

    /// The subject of the read `key` is: one of the row's own two reads.
    fn subject_of(&self, key: &str) -> Option<&str> {
        if self.change_read.as_deref() == Some(key) {
            Some(&self.change)
        } else if self.pipeline_read.as_deref() == Some(key) {
            Some(&self.pipeline)
        } else {
            None
        }
    }
}

fn target_params(subject: &str) -> Result<serde_json::Map<String, serde_json::Value>, StoreError> {
    serde_json::from_str(&format!("{{\"ref\":\"{subject}\"}}")).map_err(|_| corrupt())
}

fn encoded(subject: &str) -> Result<String, StoreError> {
    serde_json::to_string(&target_params(subject)?).map_err(|_| corrupt())
}

struct Step<'a> {
    conn: &'a Connection,
    id: AcquireId,
    now: i64,
}

impl Step<'_> {
    /// The trigger, by the row's pipeline column: live and still the failed pipeline.
    fn live(&self, row: &Loaded) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .prepare_cached(LIVE)?
            .exists(params![self.id.0, row.pipeline.as_str()])?)
    }

    fn pending(&self, row: &Loaded, key: &str) -> Result<Option<(String, i64)>, StoreError> {
        let Some(subject) = row.subject_of(key) else {
            return Ok(None);
        };
        Ok(self
            .conn
            .prepare_cached(PENDING)?
            .query_row(params![key, row.bridge, encoded(subject)?, self.now], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }

    /// Only the original dispatcher, after capacity: the row still waits on this request.
    fn permits(&self, request: &RequestId) -> Result<bool, StoreError> {
        let Some(row) = load(self.conn, self.id.0)? else {
            return Ok(false);
        };
        if row.stage != "waiting" || row.waiting.as_deref() != Some(request.as_str()) {
            return Ok(false);
        }
        if !self.live(&row)? {
            return Ok(false);
        }
        Ok(self
            .pending(&row, request.as_str())?
            .is_some_and(|(state, deadline)| state == "created" && deadline > self.now))
    }

    fn advance(&self, deadline: jiff::Timestamp, max_open: u32) -> Result<CoderStep, StoreError> {
        let Some(row) = load(self.conn, self.id.0)? else {
            return Ok(CoderStep::Stale);
        };
        match row.stage.as_str() {
            "failed" => return Ok(CoderStep::Failed),
            "expired" => return Ok(CoderStep::Expired),
            "work" | "waiting" | "ready" => {}
            _ => return Ok(CoderStep::Stale),
        }
        if !self.live(&row)? {
            return Ok(CoderStep::Stale);
        }
        if let Some(key) = &row.waiting {
            let Some((_, at)) = self.pending(&row, key)? else {
                return Ok(CoderStep::Failed);
            };
            if at <= self.now {
                return Ok(CoderStep::Expired);
            }
            return Ok(CoderStep::Waiting {
                request: key.as_str().try_into().map_err(|_| corrupt())?,
                deadline: from_ns(at),
            });
        }
        let Some((bridge, subject)) = row.unread() else {
            return Ok(CoderStep::Ready);
        };
        if now_ns(deadline)? <= self.now {
            return Ok(CoderStep::Expired);
        }
        if max_open == 0
            || self
                .conn
                .prepare_cached(CAPACITY)?
                .exists(params![bridge, max_open - 1])?
        {
            return Ok(CoderStep::Busy);
        }
        let now = from_ns(self.now).as_jiff();
        let request = NewRequest {
            id: crate::ids::request_id(now)?,
            bridge: bridge
                .parse()
                .map_err(|_| StoreError::decode("coder acquisition", "invalid bridge"))?,
            kind: "object".try_into().map_err(|_| corrupt())?,
            params: target_params(subject)?,
            deadline: deadline.into(),
        };
        requests::insert(self.conn, &request, None, now)?;
        let update = if row.change_read.is_none() {
            "UPDATE coder_acquire SET stage='waiting',waiting=?2,change_read=?2
             WHERE seq=?1 AND stage='work' AND change_read IS NULL"
        } else {
            "UPDATE coder_acquire SET stage='waiting',waiting=?2,pipeline_read=?2
             WHERE seq=?1 AND stage='work' AND pipeline_read IS NULL"
        };
        if self
            .conn
            .execute(update, params![self.id.0, request.id.as_str()])?
            != 1
        {
            return Err(corrupt());
        }
        Ok(CoderStep::Dispatch(request))
    }
}

/// The acquisition row ready to settle, with its trigger, both reads and today's consent.
/// None unless the row is at `ready` and every part reads back.
pub(super) fn acquired(conn: &Connection, seq: i64) -> Result<Option<CoderAcquired>, AgentsError> {
    let Some(row) = load(conn, seq)?.filter(|r| r.stage == "ready") else {
        return Ok(None);
    };
    let bad = || StoreError::decode("coder acquisition", "invalid row");
    let bridge: BridgeId = row.bridge.parse().map_err(|_| bad())?;
    let mut stmt =
        conn.prepare_cached(&super::TRIGGER.replace("{EVENT_COLUMNS}", events::EVENT_COLUMNS))?;
    let mut rows = stmt.query(params![seq, bridge.as_str()])?;
    let Some(trigger_row) = rows.next()? else {
        return Ok(None);
    };
    let trigger = proposals::found(trigger_row)?;
    let registration: Option<Vec<u8>> = trigger_row.get(8)?;
    drop(rows);
    let (change, pipeline) = (
        super::read(
            conn,
            &bridge,
            row.change_read.as_deref().unwrap_or_default(),
        )?,
        super::read(
            conn,
            &bridge,
            row.pipeline_read.as_deref().unwrap_or_default(),
        )?,
    );
    let (Some(change), Some(pipeline)) = (change, pipeline) else {
        return Ok(None);
    };
    let Some(consent) = super::consent(conn, &bridge, &row.coder)? else {
        return Ok(None);
    };
    Ok(Some(CoderAcquired {
        bridge,
        registration: row.registration,
        coder: row.coder.try_into().map_err(|_| bad())?,
        change: row.change.try_into().map_err(|_| bad())?,
        pipeline: row.pipeline.try_into().map_err(|_| bad())?,
        trigger,
        trigger_registration: registration.unwrap_or_default(),
        change_read: change,
        pipeline_read: pipeline,
        consent,
    }))
}

/// The acquisition row at `ready`, as the settle's identity. None at any other stage.
pub(super) struct SettleRow {
    pub bridge: String,
    pub registration: [u8; 16],
    pub coder: String,
    pub change: String,
    pub pipeline: String,
    pub change_read: String,
    pub pipeline_read: String,
}

pub(super) fn settle_row(conn: &Connection, seq: i64) -> Result<Option<SettleRow>, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT bridge_id,registration,coder_id,change,pipeline,change_read,pipeline_read
             FROM coder_acquire WHERE seq=?1 AND stage='ready'",
        )?
        .query_row([seq], |r| {
            Ok(SettleRow {
                bridge: r.get(0)?,
                registration: r.get(1)?,
                coder: r.get(2)?,
                change: r.get(3)?,
                pipeline: r.get(4)?,
                change_read: r.get(5)?,
                pipeline_read: r.get(6)?,
            })
        })
        .optional()?)
}

/// The merge request ended at or after the trigger: `closed` or `merged`, else None.
pub(super) fn ended_after(
    conn: &Connection,
    seq: i64,
    bridge: &str,
    change: &str,
) -> Result<Option<&'static str>, StoreError> {
    let found: Option<(String, String)> = conn
        .prepare_cached(SETTLE_ENDED)?
        .query_row(params![seq, bridge, change], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(
        found.map(|(kind, state)| match (kind.as_str(), state.as_str()) {
            ("change.merged", _) | (_, "merged") => "merged",
            _ => "closed",
        }),
    )
}

/// Another pipeline on the merge request at or after the trigger.
pub(super) fn pipeline_after(
    conn: &Connection,
    seq: i64,
    bridge: &str,
    change: &str,
) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached(SETTLE_PIPELINE)?
        .exists(params![seq, bridge, change])?)
}

/// Whether the trigger is still live, by the row's pipeline column.
pub(super) fn live(conn: &Connection, seq: i64, pipeline: &str) -> Result<bool, StoreError> {
    Ok(conn.prepare_cached(LIVE)?.exists(params![seq, pipeline])?)
}

impl Store {
    /// The open acquisitions at work after `after`, oldest first, with whether their merge
    /// request read is already made: what the reads loop advances, one at a time.
    pub fn coder_work(
        &self,
        after: Option<AcquireId>,
        limit: u32,
    ) -> Result<Vec<(AcquireId, bool)>, StoreError> {
        Ok(self
            .conn
            .prepare_cached(WORK)?
            .query_map(
                params![after.map_or(0, |a| a.0), limit.min(MOST as u32)],
                |r| Ok((AcquireId(r.get(0)?), r.get(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// The acquisitions ready to settle after `after`, oldest first.
    pub fn coder_ready(
        &self,
        after: Option<AcquireId>,
        limit: u32,
    ) -> Result<Vec<AcquireId>, StoreError> {
        Ok(self
            .conn
            .prepare_cached(READY)?
            .query_map(
                params![after.map_or(0, |a| a.0), limit.min(MOST as u32)],
                |r| r.get(0).map(AcquireId),
            )?
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// Only for the original dispatcher after obtaining capacity.
    pub fn coder_request_current(
        &self,
        id: AcquireId,
        request: &RequestId,
        now: jiff::Timestamp,
    ) -> Result<bool, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let ok = Step {
            conn: &tx,
            id,
            now: now_ns(now)?,
        }
        .permits(request)?;
        tx.commit()?;
        Ok(ok)
    }

    /// Recheck the trigger and both reads before taking a single step. A rollback releases no
    /// request to the caller.
    pub fn advance_coder(
        &mut self,
        id: AcquireId,
        now: jiff::Timestamp,
        deadline: jiff::Timestamp,
        max_open: u32,
    ) -> Result<CoderStep, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Step {
            conn: &tx,
            id,
            now: now_ns(now)?,
        }
        .advance(deadline, max_open)?;
        let stage = match &result {
            CoderStep::Stale => Some("stale"),
            CoderStep::Failed => Some("failed"),
            CoderStep::Expired => Some("expired"),
            CoderStep::Ready => Some("ready"),
            _ => None,
        };
        if let Some(stage) = stage {
            let why = (result == CoderStep::Stale).then_some("pipeline");
            tx.execute(
                "UPDATE coder_acquire SET stage=?2,waiting=NULL,why=coalesce(?3,why)
                 WHERE seq=?1 AND stage IN ('work','waiting','ready') AND stage<>?2",
                params![id.0, stage, why],
            )?;
        }
        tx.commit()?;
        Ok(result)
    }

    /// The open failures after generation `after` that have no job yet, oldest first: what
    /// the daemon offers the Coder. None while the Coder may not run.
    pub fn coder_unoffered(&self, after: u64, n: usize) -> Result<Vec<CoderKey>, AgentsError> {
        if settings::coder(&self.conn)?.is_none() {
            return Ok(Vec::new());
        }
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let n = i64::try_from(n.min(MOST)).unwrap_or(0);
        let mut stmt = self.conn.prepare_cached(UNOFFERED)?;
        let rows = stmt.query_map(params![after, n], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, [u8; 16]>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut keys = Vec::new();
        for row in rows {
            let (generation, bridge, registration, pipeline, change) = row?;
            let bad = || StoreError::decode("an observed failure", "invalid key");
            keys.push(CoderKey {
                bridge: bridge.parse().map_err(|_| bad())?,
                registration,
                pipeline: pipeline.parse().map_err(|_| bad())?,
                change: change.parse().map_err(|_| bad())?,
                generation: u64::try_from(generation).map_err(|_| bad())?,
            });
        }
        Ok(keys)
    }
}

#[test]
fn staling_and_offering_never_scan_the_failures() {
    let s = crate::store::tests::blank();
    for (sql, indexes) in [
        (PIPELINE, &["coder_intake_by_change"] as &[&str]),
        (ENDED, &["coder_intake_by_change"]),
        (I_TOMBSTONE, &["coder_intake_by_change"]),
        (UNOFFERED, &["INTEGER PRIMARY KEY"]),
    ] {
        let mut st = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = st
            .query_map(
                rusqlite::params_from_iter(vec![0; st.parameter_count()]),
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            indexes.iter().all(|idx| plan.contains(idx))
                && !plan.contains("TEMP B-TREE")
                && !plan.lines().any(|l| l.starts_with("SCAN ")),
            "{sql}\n{plan}"
        );
    }
}

#[test]
fn the_acquisition_reads_use_bounded_index_lookups() {
    let s = crate::store::tests::blank();
    for (sql, indexes) in [
        (A_PIPELINE, &["coder_acquire_by_change"] as &[&str]),
        (A_ENDED, &["coder_acquire_by_change"]),
        (A_TOMBSTONE, &["coder_acquire_by_change"]),
        (STAMP, &["events_by_change"]),
        (PROMOTE, &["SEARCH coder_acquire USING INTEGER PRIMARY KEY"]),
        (LIVE, &["events_by_change"]),
        (ACQUIRE, &["INTEGER PRIMARY KEY"]),
        (WORK, &["coder_acquire_by_stage"]),
        (READY, &["coder_acquire_by_stage"]),
        (SETTLE_ENDED, &["events_by_thread", "events_by_change"]),
        (
            SETTLE_PIPELINE,
            &[
                "SEARCH r USING PRIMARY KEY",
                "events_by_change",
                "INTEGER PRIMARY KEY",
            ],
        ),
    ] {
        let mut st = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = st
            .query_map(
                rusqlite::params_from_iter(vec![0; st.parameter_count()]),
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            indexes.iter().all(|idx| plan.contains(idx))
                && !plan.contains("TEMP B-TREE")
                && !plan.lines().any(|l| l.starts_with("SCAN ")),
            "{sql}\n{plan}"
        );
    }
}
