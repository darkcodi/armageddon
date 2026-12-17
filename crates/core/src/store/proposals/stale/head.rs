//! A change's subject identifies the MR across event ids. Source time
//! orders the reports. Receipt time only dates the first invalidation.
//! Neither the intake cursor nor event revision advances on a duplicate,
//! which can still carry a new head (SPEC §10.2).

use armageddon_proto::local_api::{ProposalId, ProposalState};
use armageddon_proto::{BridgeId, CommitSha, Event, FieldValue, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

use super::super::{Row, executor, ns};
use super::{Executed, Kind, StoreError, checked, load, mark};
use crate::store::time::from_ns;

// A disagreement at the same instant stays unresolved until strictly
// newer evidence. Remember the last conflicting time too: after A→B→A
// a redraft carrying the first A packet still predates a contrary head.
// A new sender inherits neither value.
const OBSERVE: &str = "INSERT INTO change_heads
    SELECT b.bridge_id,?2,b.link_source,?3,?4,?5,NULL FROM bridges b WHERE b.bridge_id=?1 AND removing=0
    ON CONFLICT(bridge_id,subject) DO UPDATE SET
      link_source=excluded.link_source, occurred_at=excluded.occurred_at, seen_at=excluded.seen_at,
      last_other_at=CASE
        WHEN change_heads.link_source<>excluded.link_source THEN NULL
        WHEN change_heads.sha IS NOT excluded.sha THEN change_heads.occurred_at
        ELSE change_heads.last_other_at END,
      sha=CASE WHEN change_heads.link_source=excluded.link_source
                AND change_heads.occurred_at=excluded.occurred_at THEN NULL ELSE excluded.sha END
    WHERE change_heads.link_source<>excluded.link_source
       OR change_heads.occurred_at<excluded.occurred_at
       OR (change_heads.occurred_at=excluded.occurred_at AND change_heads.sha<>excluded.sha)";

const AFFECTED: &str = "SELECT p.id,p.revision FROM proposals p INDEXED BY proposals_on_change
    JOIN proposal_heads r ON r.proposal_id=p.id AND r.n=p.revision
    WHERE p.bridge_id=?1 AND p.target=?2 AND p.orphaned=0
      AND p.kind IN ('change.comment','change.approve') AND r.stale_at IS NULL
    ORDER BY p.seq";

// Run both when the report arrives and when a proposal is written
// against evidence read before the latest report. A same-time mismatch
// cannot establish that the card was made against the new head.
const INVALIDATE: &str = "UPDATE proposal_heads AS r
    SET changed_at=CASE WHEN h.sha=r.sha THEN h.last_other_at ELSE h.occurred_at END,
        found=nullif(h.sha,r.sha), stale_at=h.seen_at
    FROM proposals p JOIN bridges b ON b.bridge_id=p.bridge_id
    JOIN change_heads h ON h.bridge_id=b.bridge_id AND h.subject=p.target AND h.link_source=b.link_source
    WHERE p.id=?1 AND r.proposal_id=?1 AND r.n=?2 AND p.orphaned=0
      AND r.stale_at IS NULL AND h.occurred_at>=r.fetched_at
      AND (h.sha IS NOT r.sha OR h.last_other_at>=r.fetched_at)";

pub(super) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if event.deleted || !event.kind.as_str().starts_with("change.") {
        return Ok(());
    }
    let Some(FieldValue::String(sha)) = event.fields.get("head_sha") else {
        return Ok(());
    };
    if CommitSha::try_from(sha.as_str()).is_err() {
        return Ok(());
    }
    let subject = event.subject.as_str();
    if conn.prepare_cached(OBSERVE)?.execute(params![
        bridge.as_str(),
        subject,
        ns(event.occurred_at)?,
        sha.as_str(),
        ns(now.into())?
    ])? == 0
    {
        return Ok(());
    }
    let ids = conn
        .prepare_cached(AFFECTED)?
        .query_map(params![bridge.as_str(), subject], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, n) in ids {
        if conn.prepare_cached(INVALIDATE)?.execute(params![id, n])? != 0 {
            mark_if_needed(conn, &checked("proposal id", id)?, now, out)?;
        }
    }
    Ok(())
}

/// Remember the exact precondition and read time. A manual edit uses
/// the preceding packet, never the time at which the edit was saved.
pub(in crate::store::proposals) fn bind(
    conn: &Connection,
    id: &ProposalId,
    n: u32,
) -> Result<(), StoreError> {
    let basis: Option<(String, String, String)> = conn
        .prepare_cached(
            "SELECT p.bridge_id,p.target,json_extract(r.preconditions,'$.change_head_sha')
         FROM proposals p JOIN revisions r ON r.proposal_id=p.id AND r.n=?2
         WHERE p.id=?1 AND p.kind IN ('change.comment','change.approve')
          AND json_type(r.preconditions,'$.change_head_sha')='text' AND p.target IS NOT NULL",
        )?
        .query_row(params![id.as_str(), n], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    if let Some((bridge, target, sha)) = basis {
        let fetched = executor::read_at(
            conn,
            id,
            n,
            &checked("bridge", bridge)?,
            &checked("change", target)?,
            Some(&sha),
        )?;
        conn.prepare_cached(
            "INSERT INTO proposal_heads(proposal_id,n,sha,fetched_at) VALUES (?1,?2,?3,?4)",
        )?
        .execute(params![id.as_str(), n, sha, ns(fetched)?])?;
        conn.prepare_cached(INVALIDATE)?
            .execute(params![id.as_str(), n])?;
    }
    Ok(())
}

/// A git.push rests on its merge request's head being `sha`, its commit's parent, as read at
/// `fetched` with the rest of its evidence: bound and checked as a review card's head.
pub(in crate::store::proposals) fn bind_at(
    conn: &Connection,
    id: &ProposalId,
    n: u32,
    sha: &str,
    fetched: Timestamp,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "INSERT INTO proposal_heads(proposal_id,n,sha,fetched_at) VALUES (?1,?2,?3,?4)",
    )?
    .execute(params![id.as_str(), n, sha, ns(fetched)?])?;
    invalidate(conn, id.as_str(), n)?;
    Ok(())
}

/// Checks revision `n` of `id` against its merge request's latest head: `true` if it went stale.
pub(in crate::store::proposals) fn invalidate(
    conn: &Connection,
    id: &str,
    n: u32,
) -> Result<bool, StoreError> {
    Ok(conn.prepare_cached(INVALIDATE)?.execute(params![id, n])? != 0)
}

pub(in crate::store::proposals) fn finding(
    conn: &Connection,
    id: &ProposalId,
    n: u32,
) -> Result<Option<(Timestamp, Option<String>)>, StoreError> {
    let entry = conn
        .prepare_cached(
            "SELECT changed_at,found FROM proposal_heads
         WHERE proposal_id=?1 AND n=?2 AND stale_at IS NOT NULL",
        )?
        .query_row(params![id.as_str(), n], |r| {
            Ok((from_ns(r.get(0)?), r.get(1)?))
        })
        .optional()?;
    Ok(entry)
}

pub(in crate::store::proposals) fn stale(
    conn: &Connection,
    row: &Row,
) -> Result<Option<ProposalState>, StoreError> {
    let Kind::Action { kind, revision, .. } = &row.what else {
        return Ok(None);
    };
    if !matches!(kind.as_str(), "change.comment" | "change.approve") {
        return Ok(None);
    }
    let data: Option<(String,i64)> = conn.prepare_cached(
        "SELECT p.target,r.stale_at FROM proposals p JOIN proposal_heads r ON r.proposal_id=p.id
         WHERE p.id=?1 AND r.n=?2 AND r.stale_at IS NOT NULL",
    )?
    .query_row(params![row.id.as_str(),revision], |r| {
        Ok((r.get(0)?,r.get(1)?))
    }).optional()?;
    data.map(|(target, at)| {
        Ok(ProposalState::Stale {
            since: from_ns(at),
            changed: checked("change", target)?,
        })
    })
    .transpose()
}

pub(in crate::store::proposals) fn mark_if_needed(
    conn: &Connection,
    id: &ProposalId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<bool, StoreError> {
    let Some(row) = load(conn, id)? else {
        return Ok(false);
    };
    if matches!(
        row.state,
        ProposalState::Pending | ProposalState::CountingDown { .. }
    ) && let Some(state) = stale(conn, &row)?
    {
        mark(conn, &row, &state, now, out)?;
        return Ok(true);
    }
    Ok(false)
}

/// V29 kept the last metadata for each event, not its old SHA values.
/// Replay only evidence still attributable to the current sender.
/// No synthetic event, watch, approval or executor call during migration.
pub(in crate::store) fn upgrade_heads(conn: &Connection) -> Result<(), StoreError> {
    let mut cards = conn.prepare(
        "SELECT id,revision FROM proposals
         WHERE kind IN ('change.comment','change.approve') AND orphaned=0",
    )?;
    let mut rows = cards.query([])?;
    while let Some(r) = rows.next()? {
        bind(
            conn,
            &checked("proposal id", r.get::<_, String>(0)?)?,
            r.get(1)?,
        )?;
    }
    let mut events = conn.prepare(
        "SELECT e.bridge_id,e.event,e.seen_at FROM events e JOIN bridges b USING(bridge_id)
        WHERE e.kind GLOB 'change.*' AND e.deleted=0 AND e.link_source=b.link_source
          AND json_type(e.event,'$.fields.head_sha')='text'
          AND (e.change_seq>coalesce((SELECT last_change FROM attention_detached WHERE bridge_id=e.bridge_id),0)
            OR EXISTS(SELECT 1 FROM attention_refreshed WHERE bridge_id=e.bridge_id AND event_id=e.id))
        ORDER BY e.change_seq",
    )?;
    let mut rows = events.query([])?;
    while let Some(r) = rows.next()? {
        let event: Event = serde_json::from_str(&r.get::<_, String>(1)?)
            .map_err(|e| StoreError::decode("event", e))?;
        ingested(
            conn,
            &checked("bridge", r.get::<_, String>(0)?)?,
            &event,
            from_ns(r.get(2)?).into(),
            &mut Executed::default(),
        )?;
    }
    Ok(())
}

#[test]
fn head_updates_use_only_the_matching_subject_and_revision_indexes() {
    let s = crate::store::tests::blank();
    for sql in [OBSERVE, AFFECTED, INVALIDATE] {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let values = vec!["gitlab"; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(values), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
            "{plan}"
        );
        if sql == AFFECTED {
            assert!(plan.contains("proposals_on_change"), "{plan}");
        }
    }
}
