//! Read through the same registration boundary as Inbox attention. A card
//! loses its source links forever on removal. Recent thread events may be
//! refreshed by a genuine duplicate from a replacement registration.

use super::super::found;
use super::{
    Account, BridgeId, CallError, Connection, Context, EventId, FoundEvent, Ref, Row, params,
    refused,
};
use crate::store::{MAX_INTAKE_BYTES, events::EVENT_COLUMNS};
use armageddon_proto::Event;
use armageddon_proto::local_api::proposals::MAX_CONTEXT_EVENTS;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Thread {
    pub bridge: BridgeId,
    pub target: EventId,
    pub subject: Ref,
    pub events: Vec<FoundEvent>,
    pub citations: Vec<EventId>,
    pub replaced_at: i64,
    changes: Vec<i64>,
    watermark: i64,
}

const LIVE: &str = "e.deleted=0 AND (
    e.change_seq > coalesce((SELECT last_change FROM attention_detached WHERE bridge_id=e.bridge_id),0)
    OR EXISTS (SELECT 1 FROM attention_refreshed WHERE bridge_id=e.bridge_id AND event_id=e.id))";

const CITED: &str = "FROM attention_sources a
    JOIN events e ON e.bridge_id=a.bridge_id AND e.id=a.event_id
    WHERE a.proposal_id=?1 AND a.position=?2";
const RECENT: &str = "FROM events e WHERE e.bridge_id=?1 AND e.subject=?2";
const ORDER: &str = "ORDER BY e.occurred_at DESC, e.id DESC LIMIT ?3";

fn select(from: &str, order: &str) -> String {
    format!(
        "SELECT {EVENT_COLUMNS}, e.change_seq, length(CAST(e.event AS BLOB))
        {from} AND {LIVE} {order}"
    )
}

// Include tombstones and messages outside the prompt. A new message can
// arrive and disappear between the two reads, even at the same instant.
const WATERMARK: &str = "SELECT max(change_seq) FROM events INDEXED BY events_by_subject
    WHERE subject=?1 AND bridge_id=?2";
const REPLACED: &str = "SELECT max(v.replaced_at) FROM events e
    JOIN event_revisions v ON v.event=e.rowid WHERE e.bridge_id=?1 AND e.id=?2";

pub(super) fn same_audience(before: &Event, after: &Event, account: Option<&Account>) -> bool {
    let other = |event: &Event| {
        event
            .actor
            .as_ref()
            .is_none_or(|a| !a.is_me && account.is_none_or(|me| me.id != a.id))
    };
    matches!(
        after.kind.as_str(),
        "message.dm" | "message.mention" | "message.channel" | "message.thread_reply"
    ) && other(before)
        && other(after)
        && before.subject == after.subject
        && before.kind == after.kind
        && before.scope == after.scope
        && before.actor.as_ref().map(|a| &a.id) == after.actor.as_ref().map(|a| &a.id)
        && before.location.as_ref().map(|l| &l.r#ref) == after.location.as_ref().map(|l| &l.r#ref)
}

pub(super) fn read(
    conn: &Connection,
    row: &Row,
    bridge: &BridgeId,
    target: &EventId,
    context: &Context,
    account: Option<&Account>,
) -> Result<Thread, CallError> {
    let subject = &context
        .events
        .iter()
        .find(|f| &f.event.id == target)
        .ok_or_else(|| refused(row))?
        .event
        .subject;
    let mut cited = conn.prepare_cached(&select(CITED, ""))?;
    let mut live = Vec::new();
    let mut bytes = 0i64;
    for (position, old) in context.events.iter().enumerate() {
        let mut rows = cited.query(params![row.id.as_str(), position as i64])?;
        let r = rows.next()?.ok_or_else(|| refused(row))?;
        let new = found(r)?;
        if &old.bridge != bridge
            || &new.bridge != bridge
            || new.event.id != old.event.id
            || old.event.subject != *subject
            || new.event.subject != *subject
            || (&new.event.id == target && !same_audience(&old.event, &new.event, account))
        {
            return Err(refused(row));
        }
        bytes += r.get::<_, i64>(9)?;
        if bytes > MAX_INTAKE_BYTES as i64 {
            return Err(refused(row));
        }
        live.push((new, r.get::<_, i64>(8)?, true));
    }
    let mut recent = conn.prepare_cached(&select(RECENT, ORDER))?;
    let mut rows = recent.query(params![
        bridge.as_str(),
        subject.as_str(),
        MAX_CONTEXT_EVENTS as i64
    ])?;
    while live.len() < MAX_CONTEXT_EVENTS
        && let Some(r) = rows.next()?
    {
        let event = found(r)?;
        if live.iter().any(|(f, _, _)| f.event.id == event.event.id) {
            continue;
        }
        bytes += r.get::<_, i64>(9)?;
        if bytes > MAX_INTAKE_BYTES as i64 {
            break;
        }
        live.push((event, r.get(8)?, false));
    }
    live.sort_by(|(a, _, _), (b, _, _)| {
        (a.event.occurred_at, &a.event.id).cmp(&(b.event.occurred_at, &b.event.id))
    });
    let citations = live
        .iter()
        .filter(|(_, _, c)| *c)
        .map(|(f, _, _)| f.event.id.clone())
        .collect();
    let (events, changes) = live.into_iter().map(|(f, seq, _)| (f, seq)).unzip();
    let watermark = conn
        .prepare_cached(WATERMARK)?
        .query_row(params![subject.as_str(), bridge.as_str()], |r| r.get(0))?;
    let replaced_at = conn
        .prepare_cached(REPLACED)?
        .query_row(params![bridge.as_str(), target.as_str()], |r| {
            r.get::<_, Option<i64>>(0)
        })?
        .ok_or_else(|| refused(row))?;
    Ok(Thread {
        bridge: bridge.clone(),
        target: target.clone(),
        subject: subject.clone(),
        events,
        citations,
        replaced_at,
        changes,
        watermark,
    })
}

#[test]
fn recheck_evidence_uses_indexed_ranges_including_tombstones() {
    let store = crate::store::Store::open_in_memory().unwrap();
    for sql in [
        super::TASK,
        super::ENVIRONMENT,
        WATERMARK,
        REPLACED,
        &select(CITED, ""),
        &select(RECENT, ORDER),
    ] {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let params = vec![1; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(params), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("SEARCH") && !plan.contains("SCAN") && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
}
