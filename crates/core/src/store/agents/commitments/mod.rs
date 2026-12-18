//! Private sent-message intake. Only the first observation can enter
//! triage. Permission, membership and model admission are separate gates.
//! A settled run can publish only a verified subset of that claim.
mod finish;
mod recipient;
pub use finish::CommitmentPick;
pub(in crate::store) use finish::marks;
pub(in crate::store) use recipient::settled;
mod source;

use super::{AgentsError, conflict, invalid, ns, review::ReviewId, settings};
use crate::store::{Store, StoreError};
use armageddon_proto::local_api::{
    WorkstreamId, agents::settings::RoleSettings, events::FoundEvent,
};
use armageddon_proto::{BridgeId, EventId, EventKind, OpaqueId, ScopeId, System, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub(in crate::store) use source::ingested;

pub const MAX_COMMITMENT_BATCH: usize = 25;

#[derive(Default)]
pub struct WorkQueued {
    pub reviews: Vec<ReviewId>,
    pub commitments: bool,
    pub fixes: bool,
    pub incidents: bool,
    /// Observed failures the Coder may acquire, promoted to work at this commit.
    pub coders: bool,
    pub executed: crate::effects::Executed,
}

/// Private adapter evidence. Use an unnamed recipient in the inference
/// projection. Receipts never affect what the classifier was asked.
pub struct CommitmentInput {
    pub seq: i64,
    pub message: FoundEvent,
    pub registration: [u8; 16],
    pub system: System,
    pub account: OpaqueId,
    pub watched: Vec<ScopeId>,
    pub kinds: Vec<EventKind>,
    pub watched_since: Timestamp,
    pub workstream: WorkstreamId,
}

pub struct CommitmentPage {
    pub through: i64,
    /// Count includes stale rows. Advance past them even on an empty page.
    pub scanned: usize,
    pub rows: Vec<CommitmentInput>,
    pub stale: Vec<i64>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct CommitmentBatch {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub members: Vec<(EventId, u32)>,
    pub digest: [u8; 32],
}

impl CommitmentBatch {
    // Bind the ordered member list too. A source may be withdrawn
    // between claim and settlement, leaving a hole in the live rows.
    fn binding(&self) -> Result<[u8; 32], StoreError> {
        use sha2::{Digest, Sha256};
        let bytes =
            serde_json::to_vec(&(&self.bridge, self.registration, &self.members, self.digest))
                .map_err(|e| StoreError::decode("commitment batch", e))?;
        Ok(Sha256::digest(bytes).into())
    }
}

/// The adapter keeps (or reconstructs) this from Running. The database
/// is authoritative even if the response to a claim is lost.
#[derive(Clone, PartialEq, Eq)]
pub struct CommitmentClaim {
    pub batch: CommitmentBatch,
    pub run: String,
    pub settings: RoleSettings,
}

const PAGE: &str =
    "SELECT seq FROM commitment_intake WHERE stage='work' AND seq>?1 ORDER BY seq LIMIT ?2";
const MEMBER: &str =
    "SELECT seq FROM commitment_intake WHERE bridge_id=?1 AND event_id=?2 AND stage='work'";
const RESERVED: &str = "SELECT 1 FROM agent_ledger WHERE run_id=?1 AND role='summarize'
 AND session IS NULL AND most IS ?2 AND charged_at IS NULL";
const OUTSTANDING: &str =
    "SELECT run FROM commitment_runs WHERE state='claimed' ORDER BY run LIMIT ?1";

pub(super) fn select(conn: &Connection, seq: i64) -> Result<bool, StoreError> {
    if !conn
        .prepare_cached("SELECT 1 FROM commitment_intake WHERE seq=?1 AND stage='intake'")?
        .exists([seq])?
        || source::read(conn, seq)?.is_none()
    {
        return Ok(false);
    }
    Ok(conn
        .prepare_cached(
            "UPDATE commitment_intake SET stage='work' WHERE seq=?1 AND stage='intake'",
        )?
        .execute([seq])?
        == 1)
}

fn limit(n: usize) -> i64 {
    i64::try_from(n.clamp(1, MAX_COMMITMENT_BATCH)).unwrap_or(1)
}

fn changed() -> AgentsError {
    conflict("commitment evidence or admission changed")
}

impl Store {
    pub fn commitment_work(
        &self,
        after: Option<i64>,
        limit_rows: usize,
    ) -> Result<Option<CommitmentPage>, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let seqs = tx
            .prepare_cached(PAGE)?
            .query_map(params![after.unwrap_or(0), limit(limit_rows)], |r| {
                r.get::<_, i64>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let Some(&through) = seqs.last() else {
            return Ok(None);
        };
        let mut page = CommitmentPage {
            through,
            scanned: seqs.len(),
            rows: Vec::new(),
            stale: Vec::new(),
        };
        for seq in seqs {
            if let Some(row) = source::read(&tx, seq)? {
                page.rows.push(row)
            } else {
                page.stale.push(seq)
            }
        }
        tx.commit()?;
        Ok(Some(page))
    }

    /// Consume locally filtered or stale messages by their immutable
    /// first change sequence. Never discard a concurrently claimed item.
    pub fn skip_commitments(&mut self, seqs: &[i64]) -> Result<(), AgentsError> {
        if seqs.len() > MAX_COMMITMENT_BATCH || seqs.iter().any(|s| *s <= 0) {
            return Err(invalid("seqs", "invalid commitment page"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for seq in seqs {
            tx.prepare_cached("DELETE FROM commitment_intake WHERE seq=?1 AND stage='work'")?
                .execute([seq])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Recompute exactly this ordered projection with the current zone
    /// and mask, under the writer lock. Only a fresh claim admits a call.
    pub fn claim_commitments(
        &mut self,
        batch: &CommitmentBatch,
        run: &str,
        role: &RoleSettings,
        now: jiff::Timestamp,
        recheck: impl FnOnce(&[CommitmentInput]) -> Option<CommitmentBatch>,
    ) -> Result<CommitmentClaim, AgentsError> {
        if !(1..=MAX_COMMITMENT_BATCH).contains(&batch.members.len()) {
            return Err(invalid("members", "invalid commitment batch size"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if settings::summarizer(&tx)?.as_ref() != Some(role)
            || !tx.prepare_cached(RESERVED)?.exists(params![
                run,
                role.per_run_micros
                    .map(|v| super::u64_col(v, "most"))
                    .transpose()?
            ])?
            || tx
                .prepare_cached("SELECT 1 FROM commitment_runs WHERE run=?1")?
                .exists([run])?
        {
            return Err(changed());
        }
        let mut rows = Vec::with_capacity(batch.members.len());
        let mut previous = 0;
        for (event, revision) in &batch.members {
            let seq: i64 = tx
                .prepare_cached(MEMBER)?
                .query_row(params![batch.bridge.as_str(), event.as_str()], |r| r.get(0))
                .optional()?
                .ok_or_else(changed)?;
            if seq <= previous {
                return Err(changed());
            }
            let row = source::read(&tx, seq)?.ok_or_else(changed)?;
            if row.registration != batch.registration
                || row.message.revision != *revision
                || row.message.bridge != batch.bridge
                || row.message.event.id != *event
            {
                return Err(changed());
            }
            previous = seq;
            rows.push(row);
        }
        if recheck(&rows).as_ref() != Some(batch) {
            return Err(changed());
        }
        let settings = serde_json::to_string(role)
            .map_err(|e| StoreError::decode("commitment settings", e))?;
        tx.execute(
            "INSERT INTO commitment_runs(run,digest,settings,claimed_at,members,state)
           VALUES(?1,?2,?3,?4,?5,'claimed')",
            params![
                run,
                &batch.binding()?,
                settings,
                ns(now.into())?,
                limit(rows.len())
            ],
        )?;
        for (n, row) in (0i64..).zip(rows) {
            let written = tx
                .prepare_cached(
                    "UPDATE commitment_intake SET stage='claimed',run=?2,n=?3
                             WHERE seq=?1 AND stage='work'",
                )?
                .execute(params![row.seq, run, n])?;
            if written != 1 {
                return Err(changed());
            }
        }
        tx.commit()?;
        Ok(CommitmentClaim {
            batch: batch.clone(),
            run: run.into(),
            settings: role.clone(),
        })
    }

    /// After cancellation, failure or uncertain acknowledgment. The
    /// governor alone settles cost. Until then retain the run against reuse.
    pub fn abandon_commitments(&mut self, run: &str) -> Result<(), AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        abandon(&tx, run)?;
        tx.commit()?;
        Ok(())
    }

    /// Exclusive startup, before starting workers. Repeat until zero.
    pub fn interrupt_commitments(&mut self, limit_rows: usize) -> Result<usize, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let runs = tx
            .prepare_cached(OUTSTANDING)?
            .query_map([limit(limit_rows)], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for run in &runs {
            abandon(&tx, run)?;
        }
        tx.commit()?;
        Ok(runs.len())
    }
}

fn abandon(conn: &Connection, run: &str) -> Result<(), StoreError> {
    if conn
        .prepare_cached(
            "UPDATE commitment_runs SET state='abandoned' WHERE run=?1 AND state='claimed'",
        )?
        .execute([run])?
        == 1
    {
        conn.prepare_cached("DELETE FROM commitment_intake WHERE run=?1")?
            .execute([run])?;
        conn.prepare_cached(
            "DELETE FROM commitment_runs WHERE run=?1 AND EXISTS
            (SELECT 1 FROM agent_ledger WHERE run_id=?1 AND charged_at IS NOT NULL)",
        )?
        .execute([run])?;
    }
    Ok(())
}
