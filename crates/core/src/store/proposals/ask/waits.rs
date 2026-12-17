//! A person waiting for a reply or review is different from a watch or an agent asking for
//! permission. Never infer the requester from prose, a display name or a nearby message.
use super::super::{Cause, ROW_COLUMNS, Row, ns, read_row, workstream_title};
use super::{Actor, AskCitation, AskContext, Connection, Kind, StoreError, actor, evidence, json};
use crate::store::events::EVENT_COLUMNS;
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::{BridgeId, Timestamp};
use rusqlite::params;

const CANDIDATES: &str = "FROM proposals WHERE state_name='pending' AND orphaned=0
    AND kind IN ('message.reply','change.comment','change.approve') ORDER BY seq DESC LIMIT 101";
const ACCOUNT: &str = "SELECT json_extract(h.hello,'$.account.id') FROM bridges b
    JOIN hellos h ON h.bridge_id=b.bridge_id WHERE b.bridge_id=?1 AND b.enabled=1 AND b.removing=0
    AND NOT EXISTS (SELECT 1 FROM awaiting_hello WHERE bridge_id=b.bridge_id)";

struct Wait {
    row: Row,
    target: String,
    by: Actor,
    since: Timestamp,
    event: Option<(AskCitation, armageddon_proto::EventKind)>,
}

pub(super) fn collect(conn: &Connection, out: &mut AskContext, now: i64) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(&format!("SELECT {ROW_COLUMNS},target {CANDIDATES}"))?;
    let mut rows = stmt.query([])?;
    let mut waits = Vec::new();
    for i in 0..=100 {
        let Some(r) = rows.next()? else {
            break;
        };
        if i == 100 {
            out.omit("wait_candidates");
            break;
        }
        let row = read_row(r)?;
        let Some(target) = r.get::<_, Option<String>>(14)? else {
            continue;
        };
        if let Some(w) = corroborate(conn, row, target, now)? {
            waits.push(w);
        }
    }
    waits.sort_by_key(|w| w.since);
    if waits.len() > 20 {
        out.omit("waits");
    }
    for w in waits.into_iter().take(20) {
        let Kind::Action {
            bridge,
            kind,
            revision,
        } = w.row.what
        else {
            continue;
        };
        let stream = workstream_title(conn, w.row.workstream.as_ref())?;
        out.add("waits", |c| json!({
            "source":c.source(AskCitation::Proposal{id:w.row.id,revision}),
            "bridge":bridge,"kind":kind,"target":w.target,"by":actor(&w.by),"since":w.since,
            "place":w.row.place.map(|p|p.label),
            "workstream":stream.map(|s|json!({"source":c.stream(&s.id),"title":s.title})),
            "card_only":w.event.is_none(),
            "request":w.event.map(|(citation,kind)|json!({"source":c.source(citation),"kind":kind,"at":w.since}))
        }));
    }
    Ok(())
}

fn corroborate(
    conn: &Connection,
    row: Row,
    target: String,
    now: i64,
) -> Result<Option<Wait>, StoreError> {
    let Kind::Action { bridge, kind, .. } = &row.what else {
        return Ok(None);
    };
    let reply = kind.as_str() == "message.reply";
    let cause = match (&row.cause, reply) {
        (Some(Cause::Asked { by, at }), true)
        | (Some(Cause::ReviewRequested { by, at }), false) => Some((by, *at)),
        (None, _) => None,
        _ => return Ok(None),
    };
    // A packet can carry source dates outside SQLite's nanosecond range.
    if cause.is_some_and(|(_, at)| super::super::to_ns(at).is_none()) {
        return Ok(None);
    }
    let mut account = conn.prepare_cached(ACCOUNT)?;
    let mut rows = account.query([bridge.as_str()])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let me: Option<String> = r.get(0)?;
    let human = |a: &Actor| !a.is_me && !a.is_bot && me.as_deref() != Some(a.id.as_str());
    if cause.is_some_and(|(by, _)| !human(by)) {
        return Ok(None);
    }
    let event = request(conn, &row, bridge, &target, reply, cause)?;
    let (by, since) = match (&event, cause) {
        (Some(e), _) => {
            let Some(by) = e.event.actor.as_ref().filter(|a| human(a)) else {
                return Ok(None);
            };
            (by, e.event.occurred_at)
        }
        // A review card can have an explicit request but only an MR object in its packet.
        // Keep that attribution on the proposal alone. Never invent an event for it.
        (None, Some((by, at))) if !reply && human(by) => (by, at),
        _ => return Ok(None),
    };
    let subject = event
        .as_ref()
        .map_or(target.as_str(), |e| e.event.subject.as_str());
    if ns(since)? > now
        || conn
            .prepare_cached(
                "SELECT 1 FROM events e JOIN bridges b ON b.bridge_id=e.bridge_id
         WHERE e.bridge_id=?1 AND e.subject=?2 AND e.deleted=0 AND e.occurred_at>?3
           AND e.link_source=b.link_source AND (json_extract(e.event,'$.actor.is_me')=1
             OR json_extract(e.event,'$.actor.id')=?4) LIMIT 1",
            )?
            .exists(params![bridge.as_str(), subject, ns(since)?, me])?
    {
        return Ok(None);
    }
    let by = by.clone();
    Ok(Some(Wait {
        row,
        target,
        by,
        since,
        event: event.map(|f| (evidence::citation(&f), f.event.kind)),
    }))
}

fn request(
    conn: &Connection,
    row: &Row,
    bridge: &BridgeId,
    target: &str,
    reply: bool,
    cause: Option<(&Actor, Timestamp)>,
) -> Result<Option<FoundEvent>, StoreError> {
    let mut stmt = conn.prepare_cached(&request_sql(reply, cause.is_some()))?;
    let mut rows = stmt.query(params![
        bridge.as_str(),
        target,
        row.id.as_str(),
        cause.map(|(_, at)| ns(at)).transpose()?,
        cause.map(|(a, _)| a.id.as_str())
    ])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let event = super::super::found(r)?;
    Ok((rows.next()?.is_none() && evidence::safe_id(&event)).then_some(event))
}

// An explicitly dated review is a point in the thread index. Without a date, start
// with the bounded packet links instead of going through a long thread.
fn request_sql(reply: bool, dated: bool) -> String {
    let (from, filter, order) = if !reply && dated {
        (
            "events e",
            "e.subject=?2 AND e.kind='change.review_requested' AND e.occurred_at=?4",
            "",
        )
    } else {
        (
            "attention_sources s CROSS JOIN events e ON e.bridge_id=s.bridge_id AND e.id=s.event_id",
            if reply {
                "s.proposal_id=?3 AND e.id=?2 AND (e.kind IN ('message.mention','message.dm') OR
              (e.kind LIKE 'message.%' AND json_extract(e.event,'$.mentions_me')=1))"
            } else {
                "s.proposal_id=?3 AND e.subject=?2 AND e.kind='change.review_requested'"
            },
            "ORDER BY s.position",
        )
    };
    format!(
        "SELECT {EVENT_COLUMNS} FROM {from} JOIN bridges b ON b.bridge_id=e.bridge_id
        WHERE e.bridge_id=?1 AND {filter} AND {}
        AND (?4 IS NULL OR (e.occurred_at=?4 AND json_extract(e.event,'$.actor.id')=?5)) {order} LIMIT 2",
        evidence::LIVE
    )
}

#[test]
fn ask_wait_plans_use_the_state_packet_and_thread_indexes() {
    let store = super::super::tests::world();
    for (sql, index) in [
        (
            format!("SELECT {ROW_COLUMNS},target {CANDIDATES}"),
            "proposals_by_state",
        ),
        (request_sql(true, true), "attention_sources"),
        (request_sql(false, false), "attention_sources"),
        (request_sql(false, true), "events_by_thread"),
    ] {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let params = rusqlite::params_from_iter(vec![0; stmt.parameter_count()]);
        let plan = stmt
            .query_map(params, |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains(index) && !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
            "{plan}"
        );
    }
}
