//! The prepared packet is historical. A navigable event must also resolve locally now.
use super::super::{self as proposals, found};
use super::{
    AskCitation, AskContext, CallError, Connection, Kind, StoreError, Value, WorkstreamId, actor,
    json, mask_all,
};
use crate::store::events::EVENT_COLUMNS;
use armageddon_proto::local_api::proposals::Packet;
use armageddon_proto::local_api::{Context, ProposalId, events::FoundEvent};
use armageddon_proto::{BridgeId, FieldValue};
use rusqlite::params;

pub(super) const LIVE:&str = "e.deleted=0 AND e.link_source=b.link_source AND b.enabled=1 AND b.removing=0
  AND EXISTS(SELECT 1 FROM hellos h WHERE h.bridge_id=e.bridge_id)
  AND NOT EXISTS(SELECT 1 FROM awaiting_hello a WHERE a.bridge_id=e.bridge_id)
  AND (e.change_seq>coalesce((SELECT last_change FROM attention_detached WHERE bridge_id=e.bridge_id),0)
    OR EXISTS(SELECT 1 FROM attention_refreshed WHERE bridge_id=e.bridge_id AND event_id=e.id))
  AND NOT EXISTS(SELECT 1 FROM action_results WHERE event=e.rowid)";

pub(super) fn citation(f: &FoundEvent) -> AskCitation {
    AskCitation::Event {
        bridge: f.bridge.clone(),
        id: f.event.id.clone(),
        revision: f.revision,
    }
}

pub(super) fn safe_id(f: &FoundEvent) -> bool {
    let id = f.event.id.as_str();
    mask_all(id) == id && mask_all(f.bridge.as_str()) == f.bridge.as_str()
}

fn event(out: &mut AskContext, f: FoundEvent, saved: Option<u32>) {
    if !safe_id(&f) {
        out.omit("events");
        return;
    }
    let e = &f.event;
    out.add("events", |c| {
        json!({"source":c.source(citation(&f)),"bridge":f.bridge,"subject":e.subject,"kind":e.kind,
        "actor":e.actor.as_ref().map(actor),"at":e.occurred_at,"title":e.title,"text":e.text,
        "revision":f.revision,"packet_revision":saved,"truncated":e.truncated,"late":f.late})
    });
}

pub(super) fn recent(
    conn: &Connection,
    out: &mut AskContext,
    id: &WorkstreamId,
) -> Result<(), StoreError> {
    let mut stmt=conn.prepare_cached(&format!("SELECT {EVENT_COLUMNS},({LIVE})
        FROM workstream_events w JOIN events e ON e.rowid=w.event LEFT JOIN bridges b ON b.bridge_id=e.bridge_id
        WHERE w.workstream_id=?1 ORDER BY w.occurred_at DESC,w.event DESC LIMIT 11"))?;
    let mut rows = stmt.query([id.as_str()])?;
    for i in 0..=10 {
        let Some(r) = rows.next()? else {
            break;
        };
        if i == 10 || r.get::<_, Option<bool>>(8)? != Some(true) {
            out.omit("events");
            continue;
        }
        event(out, found(r)?, None);
    }
    Ok(())
}

fn review(bridge: &BridgeId, rev: &proposals::Revision, context: &Context) -> Option<Value> {
    let target = rev.payload.get("change")?.as_str()?;
    let head = rev.preconditions.change_head_sha()?.ok()?;
    let object = context
        .objects
        .iter()
        .find(|o| &o.bridge == bridge && o.object.r#ref.as_str() == target)?;
    let FieldValue::String(sha) = object.object.fields.get("head_sha")? else {
        return None;
    };
    let diff = context.diff.as_ref()?;
    if &diff.bridge != bridge || diff.diff.head_sha != head || sha.as_str() != head.as_str() {
        return None;
    }
    let position = rev.payload.get("position")?;
    let path = position.get("path")?.as_str()?;
    let file = diff.diff.files.iter().find(|f| f.path.as_str() == path)?;
    Some(
        json!({"head":head,"base":diff.diff.base_sha,"fetched_at":diff.fetched_at,"title":object.object.title,
        "text":object.object.text,"path":path,"line":position["line"].as_u64(),"side":position["side"].as_str(),"diff":file.diff}),
    )
}

pub(super) fn proposal(
    conn: &Connection,
    out: &mut AskContext,
    id: &ProposalId,
    n: u32,
) -> Result<(), CallError> {
    if n == 0 {
        return Err(proposals::invalid("selection.revision", "starts at 1"));
    }
    let row = proposals::load_or_not_found(conn, id)?;
    let Kind::Action {
        bridge,
        kind,
        revision,
    } = &row.what
    else {
        return Err(proposals::conflict(vec![row.conflict()]));
    };
    if n != *revision || row.orphaned {
        return Err(proposals::conflict(vec![row.conflict()]));
    }
    let rev = proposals::revision(conn, id, n)?;
    let stream = proposals::workstream_title(conn, row.workstream.as_ref())?;
    let (prepared, packet, context): (u32, String, String) = conn.query_row(
        "SELECT n,packet,context FROM revisions WHERE proposal_id=?1 AND n<=?2 AND packet IS NOT NULL ORDER BY n DESC LIMIT 1",
        (id.as_str(), n),
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let packet: Packet = serde_json::from_str(&packet)
        .map_err(|_| StoreError::decode("packet", "invalid packet"))?;
    let context: Context = serde_json::from_str(&context)
        .map_err(|_| StoreError::decode("context", "invalid context"))?;
    let review = review(bridge, &rev, &context).filter(|_| kind.as_str() == "change.comment");
    if kind.as_str() == "change.comment" && review.is_none() {
        out.omit("review");
    }
    let text = crate::basis::target_field(kind).and_then(|_| rev.payload["text"].as_str());
    let transition = (kind.as_str() == "ticket.transition").then(|| {
        json!({
            "from":rev.preconditions.ticket_status().and_then(Result::ok),
            "to":rev.payload["to_status"].as_str(),
            "comment":rev.payload["comment"].as_str()
        })
    });
    let claims: Vec<_> = packet
        .checked
        .iter()
        .take(6)
        .map(|a| json!({"text":a.text,"verified":a.verified}))
        .collect();
    let refs: Vec<_> = packet
        .sources
        .iter()
        .take(4)
        .map(|a| json!({"label":a.label,"note":a.note}))
        .collect();
    if packet.checked.len() > claims.len() || packet.sources.len() > refs.len() {
        out.omit("packet");
    }
    out.kind = Some(kind.clone());
    out.add("selection", |c| json!({
        "source":c.source(AskCitation::Proposal{id:id.clone(),revision:n}),
        "workstream":stream.map(|w|json!({"source":c.stream(&w.id),"title":w.title})),
        "bridge":bridge,"kind":kind,"state":row.state.name(),"revision":n,"at":rev.at,
        "target":crate::basis::target(kind,&rev.payload),"text":text,"transition":transition,
        "packet":{"revision":prepared,"at":packet.prepared_at,"why_now":packet.why_now,"summary":packet.summary,
          "claims":claims,"risk":packet.risk,"references":refs,"review":review}
    }));
    let mut stmt=conn.prepare_cached(&format!("SELECT {EVENT_COLUMNS} FROM attention_sources s
        JOIN events e ON e.bridge_id=s.bridge_id AND e.id=s.event_id JOIN bridges b ON b.bridge_id=e.bridge_id
        WHERE s.proposal_id=?1 AND s.position=?2 AND s.bridge_id=?3 AND s.event_id=?4 AND {LIVE}"))?;
    if context.events.len() > 10 {
        out.omit("events");
    }
    for (position, f) in context.events.iter().enumerate().rev().take(10) {
        let mut rows = stmt.query(params![
            id.as_str(),
            position as i64,
            f.bridge.as_str(),
            f.event.id.as_str()
        ])?;
        if let Some(r) = rows.next()? {
            event(out, found(r)?, Some(f.revision));
        } else {
            out.omit("events");
        }
    }
    Ok(())
}
