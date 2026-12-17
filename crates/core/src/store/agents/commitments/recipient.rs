//! Local proof only. A mention, a nearby comment, a model guess or a
//! manually resolved action is never evidence of the recipient.
use super::{CommitmentInput, finish::touch, source};
use crate::{effects::Executed, store::StoreError, token::mask_all};
use armageddon_proto::{
    Actor, BridgeId, Event, TextFormat,
    local_api::{Context, bounds::MAX_LABEL_CHARS},
    payloads::MessageReply,
    text::is_escaped,
};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) const ACTION: &str =
    "SELECT a.idempotency_key FROM actions a INDEXED BY actions_by_receipt
 WHERE a.bridge_id=?1 AND a.receipt_ref=?2 AND a.state='succeeded' LIMIT 2";
pub(super) const PROOF: &str = "SELECT r.payload,t.rowid,t.event,
 (SELECT context FROM revisions WHERE proposal_id=p.id AND n<=a.revision AND context IS NOT NULL ORDER BY n DESC LIMIT 1)
 FROM actions a JOIN proposals p ON p.id=a.proposal_id AND p.bridge_id=a.bridge_id
 JOIN approvals u ON u.idempotency_key=a.idempotency_key AND u.withdrawn_at IS NULL
 JOIN revisions r ON r.proposal_id=p.id AND r.n=a.revision
 JOIN proposal_targets pt ON pt.proposal_id=p.id AND pt.n=r.n
 JOIN bridges b ON b.bridge_id=a.bridge_id
 JOIN events t ON t.bridge_id=b.bridge_id AND t.id=pt.target AND t.link_source=b.link_source
 JOIN workstream_events w ON w.event=t.rowid AND w.workstream_id=?2
 LEFT JOIN attention_detached d ON d.bridge_id=t.bridge_id
 WHERE a.idempotency_key=?1 AND a.orphaned_at IS NULL AND p.orphaned=0 AND p.kind='message.reply'
 AND (p.workstream_id IS NULL OR p.workstream_id=?2)
 AND json_extract(a.outcome,'$.status')='succeeded' AND json_extract(a.outcome,'$.error') IS NULL
 AND json_extract(a.outcome,'$.receipt.ref')=a.receipt_ref
 AND t.revision=pt.event_revision AND t.deleted=0 AND t.request_id IS NULL
 AND (d.last_change IS NULL OR t.change_seq>d.last_change OR EXISTS
 (SELECT 1 FROM attention_refreshed WHERE bridge_id=b.bridge_id AND event_id=t.id))";
pub(super) const POSTED: &str = "SELECT seq,commitment FROM commitment_intake WHERE bridge_id=?1 AND event_id=?2 AND stage='published'";

fn recipient(conn: &Connection, i: &CommitmentInput) -> Result<Option<(i64, Actor)>, StoreError> {
    let e = &i.message.event;
    if e.kind.as_str() != "message.thread_reply" {
        return Ok(None);
    }
    let mut stmt = conn.prepare_cached(ACTION)?;
    let mut keys = stmt.query(params![i.message.bridge.as_str(), e.id.as_str()])?;
    let Some(key) = keys.next()? else {
        return Ok(None);
    };
    let key: String = key.get(0)?;
    if keys.next()?.is_some() {
        return Ok(None);
    }
    let mut proof = conn.prepare_cached(PROOF)?;
    let mut rows = proof.query(params![key, i.workstream.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let reply: MessageReply = serde_json::from_str(&row.get::<_, String>(0)?)
        .map_err(|err| StoreError::decode("approved reply", err))?;
    let target: Event = serde_json::from_str(&row.get::<_, String>(2)?)
        .map_err(|err| StoreError::decode("target", err))?;
    let Some(actor) = target.actor else {
        return Ok(None);
    };
    let safe = |label: &str| {
        label.chars().count() <= MAX_LABEL_CHARS
            && !label.chars().any(is_escaped)
            && mask_all(label) == label
    };
    if reply.broadcast
        || reply.text_format.unwrap_or_default() != TextFormat::Plain
        || e.text.as_ref().map(|t| t.as_str()) != Some(reply.text.as_str())
        || reply.r#in != target.id
        || target.id == e.id
        || target.subject != e.subject
        || target.occurred_at > e.occurred_at
        || target.truncated
        || target.id.system() != "slack"
        || target.id.ref_type() != "msg"
        || !i.kinds.contains(&target.kind)
        || !target.scope.as_ref().is_some_and(|s| i.watched.contains(s))
        || actor.is_me
        || actor.is_bot
        || actor.id == i.account
        || !safe(actor.id.as_str())
        || !safe(&actor.name)
        || actor
            .display_name
            .as_deref()
            .is_some_and(|label| !safe(label))
    {
        return Ok(None);
    }
    // Actor and subject can change silently on a metadata refresh.
    let context: Context = serde_json::from_str(&row.get::<_, String>(3)?)
        .map_err(|err| StoreError::decode("approved context", err))?;
    if !context.events.iter().any(|f| {
        f.bridge == i.message.bridge
            && f.event.id == target.id
            && f.event.subject == e.subject
            && f.event
                .actor
                .as_ref()
                .is_some_and(|a| a.id == actor.id && !a.is_me && !a.is_bot)
    }) {
        return Ok(None);
    }
    Ok(Some((row.get(1)?, actor)))
}

pub(super) fn refresh(
    conn: &Connection,
    i: &CommitmentInput,
    id: &str,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let (target, to) = match recipient(conn, i)? {
        Some((row, actor)) => (
            Some(row),
            Some(serde_json::to_string(&actor).map_err(|e| StoreError::decode("actor", e))?),
        ),
        None => (None, None),
    };
    if conn
        .prepare_cached("UPDATE commitments SET to_actor=?2 WHERE id=?1 AND to_actor IS NOT ?2")?
        .execute(params![id, to])?
        == 1
    {
        conn.prepare_cached("UPDATE commitment_intake SET target=?2 WHERE seq=?1")?
            .execute(params![i.seq, target])?;
        touch(conn, &i.workstream, now, out)?;
    }
    Ok(())
}

pub(in crate::store) fn settled(
    conn: &Connection,
    bridge: &BridgeId,
    receipt: &str,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let posted = conn
        .prepare_cached(POSTED)?
        .query_row(params![bridge.as_str(), receipt], |r| {
            Ok((r.get(0)?, r.get::<_, String>(1)?))
        })
        .optional()?;
    if let Some((seq, id)) = posted
        && let Some(i) = source::read(conn, seq)?
    {
        refresh(conn, &i, &id, now, out)?;
    }
    Ok(())
}
