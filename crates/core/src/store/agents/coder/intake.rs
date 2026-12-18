//! What the Coder may still be offered. An observed failure whose job hasn't started goes stale
//! at ingest, by its first cause: a later pipeline of its merge request, or that merge request
//! closed or merged. A started job keeps its row; its push card goes stale by its own rules.
//! The daemon offers the Coder each open failure with no job, oldest first.

use armageddon_proto::{BridgeId, Event, events::FieldValue};
use rusqlite::{Connection, params};

use super::{AgentsError, CoderKey, settings};
use crate::store::{Store, StoreError};

/// Most failures one page offers.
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

// The MR closed or merged at or after the trigger. An older report arriving late doesn't count.
const ENDED: &str = concat!(
    "UPDATE coder_intake AS i SET stale_at=?3,stale_why=?4
 WHERE i.bridge_id=?1 AND i.change=?2 AND i.stale_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM events t WHERE t.change_seq=i.generation AND t.occurred_at>?5)
 AND ",
    unstarted!()
);

const UNOFFERED: &str = "SELECT generation,bridge_id,registration,pipeline,change
 FROM coder_intake i WHERE generation>?1 AND stale_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM coder_jobs j WHERE j.generation=i.generation)
 AND NOT EXISTS(SELECT 1 FROM coder_invalidations v WHERE v.generation=i.generation)
 ORDER BY generation LIMIT ?2";

/// In the ingesting transaction, for every event it accepted, kept or revised.
pub(in crate::store) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    now: i64,
) -> Result<(), StoreError> {
    if event.deleted {
        return Ok(());
    }
    let kind = event.kind.as_str();
    let at = crate::store::time::to_ns(event.occurred_at);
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

impl Store {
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
