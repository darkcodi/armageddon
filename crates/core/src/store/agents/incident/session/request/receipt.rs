//! Capture deliveries at ingest. The public event row can be refreshed
//! by later pushes, even without changing its revision.
use super::*;
use crate::store::{events::EVENT_COLUMNS, proposals};
use armageddon_proto::{BridgeId, events::FieldValue, requests::RequestStatus};
use std::collections::HashSet;

// Transport redelivery can also follow the final outcome. It confirms
// neither a new hit nor a new incident. A changed event was already
// invalidated by incident_edited during refresh.
const ECHO: &str =
    "SELECT 1 FROM incident_sessions i JOIN incident_reads d ON d.session_id=i.session_id
 JOIN incident_intake t ON t.seq=i.generation AND t.event_id=?3
 WHERE i.generation=?1 AND i.terminal IS NULL AND i.request=?2 AND d.request=?2
 AND d.state IN ('pending','ready') AND d.attempts>0";
pub(in crate::store::agents::incident) fn echo(
    conn: &Connection,
    seq: i64,
    request: &RequestId,
    event: &EventId,
) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached(ECHO)?
        .exists(params![seq, request.as_str(), event.as_str()])?)
}

const MEMBER: &str = "SELECT {EVENT_COLUMNS},d.started,i.deadline,d.attempts,
 e.link_source=b.link_source AND coalesce(nullif(b.link_source,x''),a.registration)=t.registration
 AND t.stage='ready' AND e.scope=t.scope AND e.subject=t.subject AND e.request_id=d.request, e.rowid
 FROM incident_reads d JOIN incident_sessions i ON i.session_id=d.session_id
 JOIN incident_intake t ON t.seq=i.generation AND t.bridge_id=?2
 JOIN events e ON e.bridge_id=t.bridge_id AND e.id=?3
 LEFT JOIN bridges b ON b.bridge_id=t.bridge_id
 LEFT JOIN commitment_alias a ON a.bridge_id=t.bridge_id
 WHERE d.request=?1 AND d.state='pending'";

const TOTAL: &str = "SELECT count(*),coalesce(sum(length(CAST(body AS BLOB))),0)
 FROM incident_hits WHERE request=?1";

fn end(conn: &Connection, id: &RequestId, state: &str) -> Result<(), StoreError> {
    conn.prepare_cached("UPDATE incident_reads SET state=?2 WHERE request=?1 AND state='pending'")?
        .execute(params![id.as_str(), state])?;
    Ok(())
}

pub(in crate::store) fn capture(
    conn: &Connection,
    bridge: &BridgeId,
    id: &RequestId,
    event: &EventId,
    now: i64,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(&MEMBER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS))?;
    let mut rows = stmt.query(params![id.as_str(), bridge.as_str(), event.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(());
    };
    if now >= row.get::<_, i64>(9)? {
        return end(conn, id, "expired");
    }
    if now < row.get::<_, i64>(8)?
        || row.get::<_, u32>(10)? == 0
        || row.get::<_, Option<bool>>(11)? != Some(true)
    {
        return end(conn, id, "stale");
    }
    let hit = proposals::found(row)?;
    let body = serde_json::to_string(&hit).map_err(|_| corrupt())?;
    let prior: Option<String> = conn
        .prepare_cached("SELECT body FROM incident_hits WHERE request=?1 AND event_id=?2")?
        .query_row(params![id.as_str(), event.as_str()], |r| r.get(0))
        .optional()?;
    if let Some(prior) = prior {
        let mut first: FoundEvent = serde_json::from_str(&prior).map_err(|_| corrupt())?;
        first.observed_at = hit.observed_at;
        first.event.observed_at = hit.event.observed_at;
        first.event.scan_id = hit.event.scan_id.clone();
        return if first == hit {
            Ok(())
        } else {
            end(conn, id, "failed")
        };
    }
    let (count, size): (u32, i64) = conn
        .prepare_cached(TOTAL)?
        .query_row([id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if count >= 50
        || body
            .len()
            .saturating_add(usize::try_from(size).unwrap_or(usize::MAX))
            > crate::store::MAX_INTAKE_BYTES
    {
        return end(conn, id, "failed");
    }
    conn.prepare_cached(
        "INSERT INTO incident_hits(request,event_id,body,pending_row) VALUES(?1,?2,?3,?4)",
    )?
    .execute(params![
        id.as_str(),
        event.as_str(),
        body,
        row.get::<_, i64>(12)?
    ])?;
    Ok(())
}

pub(in crate::store::agents::incident::session) fn valid(
    g: &IncidentGrant,
    hits: &[FoundEvent],
) -> bool {
    let Some(m) = g.evidence.mapping.as_ref() else {
        return false;
    };
    let mut times = HashSet::new();
    for row in hits {
        let e = &row.event;
        if row.bridge != g.claim.key.bridge
            || e.scope.as_ref() != Some(&g.claim.scope)
            || e.subject != g.claim.key.subject
            || e.request_id.as_ref() != Some(&g.call.request_id)
            || e.id.system() != "splunk"
            || e.deleted
            || e.truncated
            || row.revision == 0
            || row.observed_at > g.now
            || row.revised_at > g.now
            || row.received_at > row.revised_at
            || e.occurred_at > g.now
            || e.edited_at.is_some_and(|t| t < e.occurred_at || t > g.now)
        {
            return false;
        }
        match e.kind.as_str() {
            "alert.fired" | "alert.resolved" | "query.threshold_breached" => continue,
            "query.result" => {}
            _ => return false,
        }
        let at = e.occurred_at;
        let offset = at.as_jiff().as_nanosecond() - g.window.from().as_jiff().as_nanosecond();
        if e.id == g.claim.alert.event
            || !g.window.contains(at)
            || offset % 60_000_000_000 != 0
            || !times.insert(at)
            || !matches!(e.fields.get("metric"),Some(FieldValue::String(s)) if s.as_str()==m.config.metric.as_str())
            || !matches!(e.fields.get("unit"),Some(FieldValue::String(s)) if s.as_str()==m.config.unit.as_str())
            || !matches!(e.fields.get("span_seconds"),Some(FieldValue::Number(n)) if n.as_u64()==Some(60))
            || !matches!(e.fields.get("value"), Some(FieldValue::Number(_)))
        {
            return false;
        }
    }
    true
}

const FIRST:&str="SELECT d.session_id,d.started,d.attempts,q.state,q.finished_at,q.deadline,q.outcome
 FROM incident_reads d JOIN requests q ON q.request_id=d.request WHERE d.request=?1 AND d.state='pending'";

/// Invoked inside the ordinary first-resolution transaction, including
/// local delivery failure and expiry. Later public outcomes cannot undo it.
pub(in crate::store) fn settle(conn: &Connection, id: &RequestId) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(FIRST)?;
    let mut rows = stmt.query([id.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(());
    };
    let state: String = row.get(3)?;
    let received: i64 = row.get(4)?;
    if state == "expired" || received >= row.get::<_, i64>(5)? {
        return end(conn, id, "expired");
    }
    if state != "completed" || row.get::<_, u32>(2)? == 0 {
        return end(conn, id, "failed");
    }
    let started = from_ns(row.get(1)?);
    let now = from_ns(received);
    let session = SessionId::try_from(row.get::<_, String>(0)?).map_err(|_| corrupt())?;
    let g = match grant(conn, &session, started, now) {
        Ok(Some(g))
            if g.call.request_id == *id && now < g.call.deadline && matches_queue(conn, &g)? =>
        {
            g
        }
        Err(AgentsError::Store(StoreError::Sqlite(e))) => return Err(e.into()),
        _ => return end(conn, id, "stale"),
    };
    let raw: String = row.get(6)?;
    let result: RequestOutcome = serde_json::from_str(&raw).map_err(|_| corrupt())?;
    let rows = hits(conn, id)?;
    if result.request_id != *id
        || result.at < started
        || result.at > now
        || result.status != RequestStatus::Completed
        || result.result.is_some()
        || result.error.is_some()
        || usize::try_from(result.events).ok() != Some(rows.len())
        || !valid(&g, &rows)
    {
        return end(conn, id, "failed");
    }
    conn.execute("UPDATE incident_reads SET state='ready',received=?2,outcome=?3 WHERE request=?1 AND state='pending'",params![id.as_str(),received,raw])?;
    Ok(())
}

#[test]
fn incident_reservations_hits_and_settlements_use_bounded_indexes() {
    let s = Store::open_in_memory().unwrap();
    for sql in [
        PLAN,
        READ,
        DELIVERY,
        FIRST,
        HITS,
        TOTAL,
        MEMBER,
        ECHO,
        "SELECT request FROM incident_hits WHERE pending_row=?1",
        "UPDATE incident_reads SET state='stale' WHERE request IN (SELECT request FROM incident_hits WHERE pending_row=?1) AND state='pending'",
        "DELETE FROM incident_hits WHERE request=?1",
    ] {
        let sql = sql.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = stmt
            .query_map(
                rusqlite::params_from_iter(vec![0; stmt.parameter_count()]),
                |r| r.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("SEARCH ") && !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
}
