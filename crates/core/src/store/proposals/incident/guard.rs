//! An incident post keeps its destination and generation through every
//! revision. A later grant cannot revive an old observation.
use super::super::autonomy::{Decided, scoped_level};
use super::super::{checked, ns};
use crate::store::StoreError;
use armageddon_proto::{
    ActionKind, BridgeId, Ref, ScopeId,
    local_api::{Approver, ProposalId, autonomy::Level},
};
use rusqlite::Connection;
use serde_json::Value;

const POST:&str="SELECT p.bridge,p.scope,p.target,i.subject,i.expires,
  i.stage='ready' AND s.retired IS NULL AND s.id IS NOT NULL AND s.generation=i.generation
  AND s.registration=i.registration AND json_extract(s.config,'$.channel.bridge')=p.bridge
  AND json_extract(s.config,'$.channel.scope')=p.scope AND json_extract(s.config,'$.channel.to')=p.target
  AND a.bridge_id=p.bridge AND a.target=p.target AND a.workstream_id=i.workstream
 FROM incident_posts p JOIN incident_intake i ON i.seq=p.generation
 JOIN proposals a ON a.id=p.proposal LEFT JOIN incident_searches s ON s.bridge_id=i.bridge_id AND s.id=i.mapping
 WHERE p.proposal=?1";

struct Binding {
    bridge: BridgeId,
    scope: ScopeId,
    target: String,
    subject: Ref,
    expires: i64,
    live: bool,
}

fn binding(conn: &Connection, id: &ProposalId) -> Result<Option<Binding>, StoreError> {
    let mut stmt = conn.prepare_cached(POST)?;
    let mut rows = stmt.query([id.as_str()])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(Binding {
        bridge: checked("bridge", r.get(0)?)?,
        scope: checked("scope", r.get(1)?)?,
        target: r.get(2)?,
        subject: checked("incident", r.get(3)?)?,
        expires: r.get(4)?,
        live: r.get::<_, Option<bool>>(5)? == Some(true),
    }))
}

pub(in crate::store::proposals) fn changed(
    conn: &Connection,
    id: &ProposalId,
    now: jiff::Timestamp,
) -> Result<Option<Ref>, StoreError> {
    let at = ns(now.into())?;
    Ok(binding(conn, id)?
        .filter(|b| !b.live || b.expires <= at)
        .map(|b| b.subject))
}

pub(in crate::store::proposals) fn keeps_target(
    conn: &Connection,
    id: &ProposalId,
    payload: &Value,
) -> Result<bool, StoreError> {
    Ok(binding(conn, id)?.is_none_or(|b| payload["to"] == b.target))
}

pub(in crate::store::proposals) fn level(
    conn: &Connection,
    id: &ProposalId,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
) -> Result<Level, StoreError> {
    Ok(decided(conn, id, bridge, kind, payload)?.level)
}

/// The level `id` gets now, in its incident route's scope when it has one, and the `ask` rule
/// that holds it.
pub(in crate::store::proposals) fn decided(
    conn: &Connection,
    id: &ProposalId,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
) -> Result<Decided, StoreError> {
    let exact = if kind.as_str() == "message.send" {
        binding(conn, id)?.map(|b| b.scope)
    } else {
        None
    };
    scoped_level(conn, bridge, kind, payload, exact.as_ref())
}

// Already attempted work can always be checked. Every new POST, including
// a retry, needs the original destination and a current authority.
pub(in crate::store::proposals) fn allowed(
    conn: &Connection,
    id: &ProposalId,
    by: Approver,
    now: Option<jiff::Timestamp>,
) -> Result<bool, StoreError> {
    let Some(b) = binding(conn, id)? else {
        return Ok(true);
    };
    let Some(now) = now else { return Ok(false) };
    if !b.live || b.expires <= ns(now.into())? {
        return Ok(false);
    }
    let kind: ActionKind = checked("kind", "message.send".to_owned())?;
    let policy = scoped_level(
        conn,
        &b.bridge,
        &kind,
        &serde_json::json!({"to":b.target}),
        Some(&b.scope),
    )?
    .level;
    Ok(match by {
        Approver::Auto => policy == Level::Auto,
        Approver::Countdown => matches!(policy, Level::Countdown { .. }),
        Approver::You => true,
    })
}

#[test]
fn post_checks_use_the_proposal_and_generation_keys() {
    let s = crate::store::tests::blank();
    let mut stmt = s
        .connection()
        .prepare(&format!("EXPLAIN QUERY PLAN {POST}"))
        .unwrap();
    let plan = stmt
        .query_map(["card"], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");
    assert!(
        plan.contains("proposal=?") && !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
}
