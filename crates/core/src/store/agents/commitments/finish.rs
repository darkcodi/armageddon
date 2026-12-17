//! A successful charge permits one settlement. A selection is a claim
//! about a stored message, never the source of its text or due date.
use super::{
    CommitmentClaim, CommitmentInput, MAX_COMMITMENT_BATCH, changed, recipient, settings, source,
};
use crate::{
    effects::Executed,
    store::{AgentsError, Store, StoreError, now_ns},
    token::mask_all,
};
use armageddon_proto::{EventId, commitment::promise, local_api::WorkstreamId, text::is_escaped};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub struct CommitmentPick {
    pub event: EventId,
    pub revision: u32,
    pub quote: String,
    pub date: String,
    pub local_day: Date,
    pub due: Date,
}

pub(super) const SETTLED: &str =
    "SELECT 1 FROM commitment_runs c JOIN agent_ledger l ON l.run_id=c.run
 WHERE c.run=?1 AND c.state='claimed' AND c.digest=?2 AND c.settings=?3
 AND l.role='summarize' AND l.session IS NULL AND l.failed=0 AND l.charged_at IS NOT NULL";
pub(super) const LIVE: &str =
    "SELECT seq FROM commitment_intake WHERE run=?1 AND n=?2 AND stage='claimed'";

fn validate(
    i: &CommitmentInput,
    pick: &CommitmentPick,
    zone: &TimeZone,
) -> Result<(), AgentsError> {
    let e = &i.message.event;
    let text = e.text.as_ref().ok_or_else(changed)?.as_str();
    let day = |at: armageddon_proto::Timestamp| at.as_jiff().to_zoned_datetime(zone.clone()).date();
    let local = day(e.occurred_at);
    if e.id != pick.event
        || i.message.revision != pick.revision
        || text != pick.quote
        || mask_all(text) != text
        || text.chars().any(is_escaped)
        || local != pick.local_day
        || e.edited_at
            .is_some_and(|at| at < e.occurred_at || day(at) != local)
        || promise(text, local) != Some((pick.date.as_str(), pick.due))
    {
        return Err(changed());
    }
    Ok(())
}

impl Store {
    /// Consume every member. A withdrawn source has lost its row and
    /// cannot publish. An invented or altered choice rolls back the batch.
    pub fn finish_commitments(
        &mut self,
        claim: &CommitmentClaim,
        selected: &[CommitmentPick],
        zone: &TimeZone,
        now: Timestamp,
    ) -> Result<Executed, AgentsError> {
        let b = &claim.batch;
        if !(1..=MAX_COMMITMENT_BATCH).contains(&b.members.len())
            || selected.len() > b.members.len()
        {
            return Err(changed());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = serde_json::to_string(&claim.settings)
            .map_err(|e| StoreError::decode("commitment settings", e))?;
        if !tx
            .prepare_cached(SETTLED)?
            .exists(params![claim.run, &b.binding()?, settings])?
            || settings::summarizer(&tx)?.as_ref() != Some(&claim.settings)
        {
            return Err(changed());
        }
        let mut out = Executed::default();
        let mut seen = Vec::new();
        for pick in selected {
            let n = b
                .members
                .iter()
                .position(|(id, rev)| *id == pick.event && *rev == pick.revision)
                .ok_or_else(changed)?;
            if seen.contains(&n) {
                return Err(changed());
            }
            seen.push(n);
            let Some(seq) = tx
                .prepare_cached(LIVE)?
                .query_row(
                    params![claim.run, i64::try_from(n).map_err(|_| changed())?],
                    |r| r.get(0),
                )
                .optional()?
            else {
                continue;
            };
            let Some(i) = source::read(&tx, seq)? else {
                continue;
            };
            validate(&i, pick, zone)?;
            let id = crate::ids::commitment_id(now).map_err(StoreError::from)?;
            tx.prepare_cached(
                "INSERT INTO commitments(id,workstream_id,text,due,created_at)
                 VALUES(?1,?2,?3,?4,?5)",
            )?
            .execute(params![
                id.as_str(),
                i.workstream.as_str(),
                pick.quote,
                pick.due.to_string(),
                now_ns(now)?
            ])?;
            tx.prepare_cached(
                "UPDATE commitment_intake SET stage='published',commitment=?2,n=NULL,run=NULL WHERE seq=?1"
            )?.execute(params![seq,id.as_str()])?;
            touch(&tx, &i.workstream, now, &mut out)?;
            recipient::refresh(&tx, &i, id.as_str(), now, &mut out)?;
        }
        tx.execute("DELETE FROM commitment_intake WHERE run=?1", [&claim.run])?;
        tx.execute("DELETE FROM commitment_runs WHERE run=?1", [&claim.run])?;
        tx.commit()?;
        Ok(out)
    }
}

pub(super) fn touch(
    conn: &Connection,
    id: &WorkstreamId,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    conn.prepare_cached("UPDATE workstreams SET updated_at=max(updated_at,?2) WHERE id=?1")?
        .execute(params![id.as_str(), now_ns(now)?])?;
    out.touched(id);
    Ok(())
}

/// Deletions caused by permission or evidence loss may affect a
/// different workstream from the one an event is linked to now.
pub(in crate::store) fn marks(
    conn: &Connection,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached("DELETE FROM commitment_marks RETURNING workstream")?;
    for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
        touch(
            conn,
            &id?.parse()
                .map_err(|e| StoreError::decode("workstream", e))?,
            now,
            out,
        )?;
    }
    Ok(())
}
