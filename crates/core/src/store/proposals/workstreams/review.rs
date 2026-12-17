//! A new human comment on the reviewed change. SPEC §10.1 has no
//! portable thread parent. A mention in refs alone is never enough.
use super::*;
use crate::store::{ReviewClaim, events};
use armageddon_proto::{EventId, IdempotencyKey};

const POST: &str = "SELECT j.binding,b.link_source FROM actions a
 JOIN proposals p ON p.id=a.proposal_id
 JOIN revisions r ON r.proposal_id=p.id AND r.n=a.revision
 JOIN agent_sessions s ON s.seq=p.agent_session
 JOIN review_sessions j ON j.session_id=s.id
 JOIN bridges b ON b.bridge_id=a.bridge_id
 LEFT JOIN review_completions c ON c.generation=j.generation
 WHERE a.idempotency_key=?1 AND p.kind='change.comment' AND p.orphaned=0
 AND a.orphaned_at IS NULL AND b.removing=0 AND c.watch_key IS NULL
 AND a.bridge_id=json_extract(j.binding,'$.key.bridge')
 AND p.workstream_id=json_extract(j.binding,'$.workstream')
 AND json_extract(r.payload,'$.change')=json_extract(j.binding,'$.key.change')
 AND json_type(r.payload,'$.position')='object' AND json_extract(r.payload,'$.in_reply_to') IS NULL";

/// Auto can log its first POST inside publication, before the completion
/// exists. Check membership at settlement. A re-POST after a 404 starts a
/// fresh boundary, even if its timestamp is indistinguishable.
pub(in crate::store::proposals) fn posting(
    conn: &Connection,
    key: &IdempotencyKey,
    call: u32,
    now: Timestamp,
) -> Result<(), StoreError> {
    let Some((raw, source)) = conn
        .prepare_cached(POST)?
        .query_row([key.as_str()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .optional()?
    else {
        return Ok(());
    };
    let claim: ReviewClaim =
        serde_json::from_str(&raw).map_err(|e| StoreError::decode("review binding", e))?;
    if source == claim.source {
        conn.prepare_cached(
            "INSERT INTO review_posts
           (action_key,call,generation,bridge_id,source,subject,posted_at,through_seq)
           VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
           ON CONFLICT(action_key) DO UPDATE SET call=excluded.call,posted_at=excluded.posted_at,
           through_seq=excluded.through_seq,candidate=NULL,candidate_seq=NULL",
        )?
        .execute(params![
            key.as_str(),
            call,
            i64::try_from(claim.key.sequence)
                .map_err(|e| StoreError::decode("review sequence", e))?,
            claim.key.bridge.as_str(),
            source,
            claim.key.change.as_str(),
            super::super::ns(now)?,
            events::last_change(conn)?
        ])?;
    }
    Ok(())
}

pub(in crate::store::proposals) fn discard(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<(), StoreError> {
    conn.prepare_cached("DELETE FROM review_posts WHERE action_key=?1")?
        .execute([key.as_str()])?;
    Ok(())
}

const HUMAN: &str = "SELECT e.link_source,e.change_seq,e.id FROM events e
 JOIN bridges b ON b.bridge_id=e.bridge_id AND b.link_source=e.link_source
 JOIN hellos h ON h.bridge_id=b.bridge_id
 WHERE e.rowid=?1 AND e.deleted=0 AND e.kind='change.commented' AND b.removing=0
 AND e.bridge_id=?2 AND e.subject=?3 AND e.occurred_at>=?4
 AND NOT EXISTS(SELECT 1 FROM awaiting_hello WHERE bridge_id=b.bridge_id)
 AND json_extract(e.event,'$.actor.id') IS NOT NULL
 AND json_extract(e.event,'$.actor.id') IS NOT json_extract(h.hello,'$.account.id')
 AND coalesce(json_extract(e.event,'$.actor.is_me'),0)=0
 AND coalesce(json_extract(e.event,'$.actor.is_bot'),0)=0
 AND NOT EXISTS(SELECT 1 FROM action_results WHERE event=e.rowid)";

// A bridge can refresh the subject, actor and source timestamp without
// changing the event revision. Re-read those even on a matching sequence.
fn human(
    conn: &Connection,
    rowid: i64,
    bridge: &BridgeId,
    subject: &Ref,
    since: i64,
) -> Result<Option<(Vec<u8>, i64, String)>, StoreError> {
    Ok(conn
        .prepare_cached(HUMAN)?
        .query_row(
            params![rowid, bridge.as_str(), subject.as_str(), since],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

const CAPTURE: &str = "UPDATE review_posts SET candidate=?4,candidate_seq=?5
 WHERE bridge_id=?1 AND subject=?2 AND source=?3 AND posted_at<=?6 AND through_seq<?5";
const WATCHING: &str = "SELECT w.id,w.workstream_id,w.proposal_id,w.watch,w.created_at,w.newest_at
 FROM watches w JOIN actions a ON a.idempotency_key=w.review_key
 WHERE w.review_bridge=?1 AND w.subject=?2 AND w.review_source=?3 AND w.ended IS NULL
 AND w.review_posted<=?4 AND w.expires_at>?5 AND a.receipt_ref IS NOT ?6";

/// Only new events reach this function. Use ingestion order for ties
/// and the POST time to exclude backfill even inside the usual watch grace.
pub(super) fn arrived(
    conn: &Connection,
    bridge: &BridgeId,
    rowid: i64,
    event: &Event,
    at: i64,
    hits: &mut Vec<Live>,
) -> Result<(), StoreError> {
    if event.kind.as_str() != "change.commented" {
        return Ok(());
    }
    let Some((source, seq, id)) = human(conn, rowid, bridge, &event.subject, i64::MIN)? else {
        return Ok(());
    };
    let occurred = super::super::ns(event.occurred_at)?;
    conn.prepare_cached(CAPTURE)?.execute(params![
        bridge.as_str(),
        event.subject.as_str(),
        source,
        rowid,
        seq,
        occurred
    ])?;
    let mut stmt = conn.prepare_cached(WATCHING)?;
    let mut rows = stmt.query(params![
        bridge.as_str(),
        event.subject.as_str(),
        source,
        occurred,
        at,
        id
    ])?;
    while let Some(row) = rows.next()? {
        hits.push(read_live(row)?);
    }
    Ok(())
}

const WINNER: &str = "SELECT r.generation,r.bridge_id,r.subject,r.source,r.posted_at,
 w.id,w.state,r.candidate,r.candidate_seq,a.receipt_ref
 FROM review_posts r JOIN actions a ON a.idempotency_key=r.action_key
 JOIN review_completions c ON c.generation=r.generation
 JOIN proposals p ON p.id=a.proposal_id JOIN workstreams w ON w.id=p.workstream_id
 JOIN bridges b ON b.bridge_id=r.bridge_id AND b.link_source=r.source
 WHERE r.action_key=?1 AND c.watch_key IS NULL AND p.orphaned=0 AND a.orphaned_at IS NULL
 AND EXISTS(SELECT 1 FROM json_each(c.proposals) WHERE value=p.id)";

/// Only an authoritative bridge success comes here. A manual answer
/// still leaves the action Unknown. The winning key outlives the watch.
pub(in crate::store::proposals) fn succeeded(
    conn: &Connection,
    key: &IdempotencyKey,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(WINNER)?;
    let mut rows = stmt.query([key.as_str()])?;
    let Some(r) = rows.next()? else { return Ok(()) };
    let generation: i64 = r.get(0)?;
    let bridge: BridgeId = checked("bridge", r.get(1)?)?;
    let watch = WatchFor {
        subject: checked("change", r.get(2)?)?,
        kinds: vec![checked("kind", "change.commented".into())?],
        by: None,
    };
    let source: Vec<u8> = r.get(3)?;
    let posted: i64 = r.get(4)?;
    let ws: WorkstreamId = checked("workstream", r.get(5)?)?;
    let state: String = r.get(6)?;
    let candidate: Option<i64> = r.get(7)?;
    let seq: Option<i64> = r.get(8)?;
    let receipt: Option<String> = r.get(9)?;
    drop(rows);
    conn.prepare_cached("UPDATE review_completions SET watch_key=?2 WHERE generation=?1")?
        .execute(params![generation, key.as_str()])?;
    conn.prepare_cached("DELETE FROM review_posts WHERE generation=?1")?
        .execute([generation])?;
    if matches!(state.as_str(), "done" | "archived") {
        return Ok(());
    }
    let at = now_ns(now)?;
    // Never lose an authoritative answer to an unrepresentable future expiry.
    let Some(expiry) = now
        .checked_add(WATCH_LIFE)
        .ok()
        .and_then(|t| crate::store::time::to_ns(t.into()))
    else {
        return Ok(());
    };
    let id = crate::ids::watch_id(now)?;
    conn.prepare_cached(
        "INSERT INTO watches
      (id,workstream_id,subject,watch,created_at,expires_at,review_bridge,review_source,review_posted,review_key)
      VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )?
    .execute(params![
        id.as_str(), ws.as_str(), watch.subject.as_str(), json("watch", &watch)?,
        at, expiry, bridge.as_str(), source, posted, key.as_str()
    ])?;
    if let Some(rowid) = candidate
        && let Some((current, change, event)) = human(conn, rowid, &bridge, &watch.subject, posted)?
        && current == source
        && Some(change) == seq
        && receipt.as_ref() != Some(&event)
    {
        let live = Live {
            id,
            workstream: Some(ws),
            proposal: None,
            watch,
            created_at: at,
            newest: None,
        };
        let event: EventId = checked("event", event)?;
        fire_one(conn, live, &bridge, rowid, &event, now, out)?;
    } else {
        touch(conn, &ws, now)?;
        out.touched(&ws);
        out.effects.push(Effect::WakeAt {
            at: from_ns(expiry),
        });
    }
    Ok(())
}

const RETIRE: &str = "UPDATE watches SET ended='withdrawn',ended_at=?2
 WHERE review_bridge=?1 AND ended IS NULL RETURNING workstream_id";

pub(in crate::store::proposals) fn retire(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    conn.prepare_cached("DELETE FROM review_posts WHERE bridge_id=?1")?
        .execute([bridge.as_str()])?;
    let mut stmt = conn.prepare_cached(RETIRE)?;
    for id in stmt.query_map(params![bridge.as_str(), now_ns(now)?], |r| r.get(0))? {
        let ws = checked("workstream", id?)?;
        touch(conn, &ws, now)?;
        out.touched(&ws);
    }
    Ok(())
}

/// A V34 POST may still settle. Its call log proves the boundary in
/// source time only. Don't guess the ordering of pre-upgrade arrivals.
pub(in crate::store) fn upgrade_review_posts(conn: &Connection) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT a.idempotency_key,l.n,l.at
      FROM review_completions c CROSS JOIN json_each(c.proposals) p
      CROSS JOIN actions a ON a.proposal_id=p.value
      JOIN action_calls l ON l.idempotency_key=a.idempotency_key AND l.n=(
        SELECT n FROM action_calls WHERE idempotency_key=a.idempotency_key AND call='post'
        ORDER BY n DESC LIMIT 1)
      WHERE c.watch_key IS NULL AND a.state IN ('sent','accepted','unknown','expired','not_sent')
        AND l.answer IS NOT 'not_delivered'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        posting(
            conn,
            &checked("key", r.get(0)?)?,
            r.get(1)?,
            from_ns(r.get(2)?),
        )?;
    }
    Ok(())
}

#[test]
fn review_watch_uses_only_the_key_change_and_live_indexes() {
    let s = crate::store::tests::blank();
    for (sql, expected) in [
        (POST, "sqlite_autoindex_actions"),
        (HUMAN, "INTEGER PRIMARY KEY"),
        (CAPTURE, "review_posts_by_change"),
        (WATCHING, "review_watching"),
        (WINNER, "sqlite_autoindex_review_posts"),
        (RETIRE, "review_watching"),
    ] {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let values = vec![0; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(values), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains(expected)
                && plan
                    .lines()
                    .all(|l| !l.starts_with("SCAN ") || l.starts_with("SCAN json_each "))
                && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
}
