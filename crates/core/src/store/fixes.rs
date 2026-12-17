//! Resolve the two object reads for an observed pipeline in one snapshot.
//! A workstream's timeline includes mentions. Only the exact links chosen
//! by the person identify the two registrations for this playbook.

pub(super) mod intake;
mod queue;
pub(super) use queue::ready;
pub use queue::{FixId, FixStep};

use super::{Store, StoreError, events, proposals};
use crate::move_on_fix::{Fix, destination};
use armageddon_proto::{
    BridgeId, CommitSha, Hello, Ref,
    local_api::{WorkstreamId, events::FoundEvent},
};
use rusqlite::{Connection, OptionalExtension, params};

/// The unique current pair for a pipeline. This is evidence, never
/// permission to post a request or to move the ticket.
#[derive(Debug, PartialEq, Eq)]
pub struct FixLink {
    pub workstream: WorkstreamId,
    pub gitlab: BridgeId,
    pub change: Ref,
    pub head: CommitSha,
    pub jira: BridgeId,
    pub ticket: Ref,
}

const PIPELINE: &str = "SELECT {EVENT_COLUMNS},b.link_source,h.hello
 FROM events e JOIN bridges b ON b.bridge_id=e.bridge_id AND b.link_source=e.link_source
 JOIN hellos h ON h.bridge_id=b.bridge_id
 JOIN scopes s ON s.bridge_id=b.bridge_id AND s.scope=e.scope
 WHERE e.change_seq=?1 AND e.revision=1 AND e.kind='pipeline.succeeded'
 AND b.enabled=1 AND b.removing=0 AND e.deleted=0
 AND e.occurred_at>=max(b.watched_since,s.declared_at)
 AND NOT EXISTS(SELECT 1 FROM awaiting_hello WHERE bridge_id=b.bridge_id)";

// Restrict to openings before applying the limit. Another opening can
// arrive late, after arbitrarily many comments on the same change.
const OPENING: &str = "SELECT {EVENT_COLUMNS} FROM events e
    WHERE e.bridge_id=?1 AND e.subject=?2 AND e.deleted=0
      AND e.link_source=?3 AND e.kind='change.opened' LIMIT 2";
const LATEST: &str = "SELECT 1 FROM fix_pipelines
 WHERE gitlab=?1 AND change_ref=?2 AND source=?3 AND at=?4 AND winner=?5";

// Count every live pair, including a newer one. Only a pair that already
// existed at the trigger can be selected, even if it is the only one.
const PAIR: &str = "SELECT w.id,j.source_bridge,j.source_identity,w.created_at
 FROM workstream_links g CROSS JOIN workstream_links j ON j.workstream_id=g.workstream_id
 JOIN workstreams w ON w.id=g.workstream_id
 WHERE g.ref=?1 AND j.ref=?2 AND g.source_bridge=?3 AND g.source_identity=?4
 AND j.source_bridge IS NOT NULL AND w.state NOT IN ('done','archived')
        LIMIT 2";

const JIRA: &str = "SELECT h.hello
 FROM bridges b JOIN hellos h ON h.bridge_id=b.bridge_id
 WHERE b.bridge_id=?1 AND b.enabled=1 AND b.removing=0 AND b.link_source=?2
 AND NOT EXISTS(SELECT 1 FROM awaiting_hello WHERE bridge_id=b.bridge_id)
 AND EXISTS(SELECT 1 FROM events e JOIN scopes s ON s.bridge_id=e.bridge_id AND e.scope=s.scope
  WHERE e.bridge_id=b.bridge_id AND e.link_source=b.link_source AND e.subject=?3
   AND e.deleted=0 AND e.kind GLOB 'ticket.*' AND e.request_id IS NULL)";

const CLOSED: &str = "SELECT 1 FROM events
 WHERE bridge_id=?1 AND subject=?2 AND link_source=?3 AND occurred_at>=?4
 AND deleted=0 AND kind GLOB 'change.*' AND (kind IN ('change.closed','change.merged')
 OR json_extract(event,'$.fields.state') IN ('closed','merged'))";

const HEAD: &str = "SELECT 1 FROM change_heads
 WHERE bridge_id=?1 AND subject=?2 AND link_source=?3 AND sha=?4
 AND (last_other_at IS NULL OR last_other_at<?5)";

fn registered(raw: String) -> Result<Hello, StoreError> {
    serde_json::from_str(&raw).map_err(|e| StoreError::decode("hello", e))
}

fn opening(
    conn: &Connection,
    pipeline: &FoundEvent,
    source: &[u8],
) -> Result<Option<FoundEvent>, StoreError> {
    let Some(mr) = pipeline.event.refs.iter().find(|r| r.ref_type() == "mr") else {
        return Ok(None);
    };
    let mut stmt =
        conn.prepare_cached(&OPENING.replace("{EVENT_COLUMNS}", events::EVENT_COLUMNS))?;
    let mut rows = stmt.query(params![pipeline.bridge.as_str(), mr.as_str(), source])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let event = proposals::found(row)?;
    Ok(rows.next()?.is_none().then_some(event))
}

struct Observations {
    link: FixLink,
    start: FoundEvent,
    pipeline: FoundEvent,
    gitlab: Hello,
    jira: Hello,
}

fn resolve(conn: &Connection, seq: i64) -> Result<Option<FixLink>, StoreError> {
    Ok(observe(conn, seq)?.map(|o| o.link))
}

fn observe(conn: &Connection, seq: i64) -> Result<Option<Observations>, StoreError> {
    let mut stmt =
        conn.prepare_cached(&PIPELINE.replace("{EVENT_COLUMNS}", events::EVENT_COLUMNS))?;
    let mut rows = stmt.query([seq])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let pipeline = proposals::found(row)?;
    let source: Vec<u8> = row.get(8)?;
    let gitlab = registered(row.get(9)?)?;
    drop(rows);
    let Some(start) = opening(conn, &pipeline, &source)? else {
        return Ok(None);
    };
    let Some(fix) = Fix::select(&start, &pipeline, &gitlab) else {
        return Ok(None);
    };
    let bridge = pipeline.bridge.as_str();
    let mr = fix.change().as_str();
    let ticket = fix.ticket().as_str();
    let Some(at) = super::time::to_ns(pipeline.event.occurred_at) else {
        return Ok(None);
    };
    let Some(opened) = super::time::to_ns(start.event.occurred_at) else {
        return Ok(None);
    };
    if conn
        .prepare_cached(CLOSED)?
        .exists(params![bridge, mr, source, opened])?
        || !conn
            .prepare_cached(LATEST)?
            .exists(params![bridge, mr, source, at, seq])?
        || !conn.prepare_cached(HEAD)?.exists(params![
            bridge,
            mr,
            source,
            fix.head().as_str(),
            at
        ])?
    {
        return Ok(None);
    }

    let mut pairs = conn.prepare_cached(PAIR)?;
    let mut rows = pairs.query(params![mr, ticket, bridge, source])?;
    let Some(pair) = rows.next()? else {
        return Ok(None);
    };
    let created: i64 = pair.get(3)?;
    if created > at || super::time::to_ns(pipeline.received_at).is_none_or(|t| created > t) {
        return Ok(None);
    }
    let id: String = pair.get(0)?;
    let jira: String = pair.get(1)?;
    let Some(identity) = pair.get::<_, Option<Vec<u8>>>(2)? else {
        return Ok(None);
    };
    if rows.next()?.is_some() {
        return Ok(None);
    }
    let Some(hello) = conn
        .prepare_cached(JIRA)?
        .query_row(params![jira, identity, ticket], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
    else {
        return Ok(None);
    };
    let jira_hello = registered(hello)?;
    if destination(&jira_hello).is_none() {
        return Ok(None);
    }
    let link = FixLink {
        workstream: id
            .try_into()
            .map_err(|e| StoreError::decode("workstream", e))?,
        gitlab: pipeline.bridge.clone(),
        change: fix.change().clone(),
        head: fix.head().clone(),
        jira: jira
            .try_into()
            .map_err(|e| StoreError::decode("ticket bridge", e))?,
        ticket: fix.ticket().clone(),
    };
    Ok(Some(Observations {
        link,
        start,
        pipeline,
        gitlab,
        jira: jira_hello,
    }))
}

impl Store {
    /// Check the pipeline intake sequence against the current links. No
    /// network operation or reservation is implied by this read.
    pub fn linked_fix(&self, seq: i64) -> Result<Option<FixLink>, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let answer = resolve(&tx, seq)?;
        tx.commit()?;
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fix_reads_use_the_trigger_subject_and_link_indexes() {
        let store = Store::open_in_memory().unwrap();
        for sql in [PIPELINE, OPENING, LATEST, PAIR, JIRA, CLOSED, HEAD] {
            let sql = sql.replace("{EVENT_COLUMNS}", events::EVENT_COLUMNS);
            let mut stmt = store
                .connection()
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let params = vec![0; stmt.parameter_count()];
            let steps = stmt
                .query_map(rusqlite::params_from_iter(params), |r| {
                    r.get::<_, String>(3)
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert!(
                steps
                    .iter()
                    .all(|s| !s.contains("SCAN") && !s.contains("TEMP B-TREE")),
                "{sql}: {steps:?}"
            );
        }
    }
}
