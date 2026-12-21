//! Re-evaluating stored proposals when a rule crosses enabled-ness (M9-rules-reeval, rule 2):
//!
//! - **On** (added enabled, enabled, undone to enabled and listed):
//!   - `hide`: hides still-current pending proposals of its kind and bridge whose current
//!     revision's packet names one of its hideable findings.
//!   - `never`: hides still-current pending proposals and withdraws running countdowns (any
//!     approver) to its target on its bridge.
//!   - `ask`: withdraws covered policy-started running countdowns back to `pending`, counted
//!     `held`; pending proposals wait for dispatch.
//! - **Off** (disabled, removed, undone away): brings back still-current proposals hidden by that
//!   rule through `dispositions::restore_target`. A card another enabled rule now covers stays
//!   hidden, re-pointed to that rule (as arrival would have written it), and is not counted
//!   `shown`. Re-evaluation never lowers a rule's `applied` count.
//!
//! Each change that moves at least one card writes one `Happened::Rule` Activity row with its
//! counts and names it in [`Executed::activity`]; a no-op writes none.

use std::collections::BTreeMap;

use armageddon_proto::IdempotencyKey;
use armageddon_proto::local_api::proposals::Packet;
use armageddon_proto::local_api::rules::RulePart;
use armageddon_proto::local_api::{ProposalId, ProposalState, WorkstreamId};
use rusqlite::{Connection, OptionalExtension, params};

use super::activity::add_rule_activity;

use super::dispositions::restore_target;
use super::{Kind, Row, StoreError, checked, countdown, load, revision, set_state};
use crate::effects::Executed;
use crate::store::rules::{self, RuleHit};

/// Pending proposals of a kind (and optional bridge) on a live bridge that carry a packet finding.
const HIDE_CANDIDATES: &str = "SELECT p.id, r.packet
 FROM proposals p
 JOIN bridges b ON b.bridge_id = p.bridge_id AND b.removing = 0
 JOIN revisions r ON r.proposal_id = p.id AND r.n = p.revision
 WHERE p.orphaned = 0
   AND p.state_name = 'pending'
   AND p.kind = ?1
   AND (?2 IS NULL OR p.bridge_id = ?2)
   AND json_extract(r.packet, '$.finding') IS NOT NULL
 ORDER BY p.seq";

/// Still-current pending or counting-down proposals to a `never` rule's target, via
/// `proposals_by_target` (orphaned cards are filtered in Rust so SQLite picks `proposals_by_target`
/// over `proposals_by_registration`).
pub(super) const NEVER_CANDIDATES: &str = "SELECT p.id
 FROM proposals p
 JOIN bridges b ON b.bridge_id = p.bridge_id AND b.removing = 0
 WHERE p.bridge_id = ?1
   AND p.target IS NOT NULL
   AND p.target = ?2
   AND p.state_name IN ('pending', 'counting_down')
 ORDER BY p.seq";

/// Still-current pending `git.push` proposals whose `pushes.branch` matches a `never` rule's
/// target (since `proposals.target` holds `change` for `git.push`).
const NEVER_PUSH_PROJECT_CANDIDATES: &str = "SELECT p.id
 FROM pushes s
 JOIN proposals p ON p.id = s.proposal_id
 JOIN bridges b ON b.bridge_id = p.bridge_id AND b.removing = 0
 WHERE p.bridge_id = ?1
   AND s.branch = ?2
   AND p.state_name = 'pending'
 ORDER BY p.seq";

/// Live policy-started countdowns on a bridge and kind, for an `ask` rule turning on.
const ASK_CANDIDATES: &str = "SELECT c.idempotency_key, c.proposal_id
 FROM countdowns c
 JOIN approvals a USING (idempotency_key)
 JOIN proposals p ON p.id = c.proposal_id
 JOIN bridges b ON b.bridge_id = p.bridge_id AND b.removing = 0
 WHERE a.by = 'countdown'
   AND p.bridge_id = ?1
   AND p.kind = ?2
   AND p.orphaned = 0
 ORDER BY c.sends_at, c.idempotency_key";

/// Proposals currently hidden by one rule id, with their target and current revision's packet.
const HIDDEN_BY_RULE: &str = "SELECT p.id, p.target, r.packet
 FROM proposals p
 LEFT JOIN revisions r ON r.proposal_id = p.id AND r.n = p.revision
 WHERE p.state_name = 'hidden'
   AND json_extract(p.state, '$.rule.id') = ?1
 ORDER BY p.seq";

/// Re-evaluates what's already stored when `hit` just became live (`enabled && !removed`).
pub(in crate::store) fn on(
    tx: &Connection,
    hit: &RuleHit,
    does: &RulePart,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let mut per_ws: BTreeMap<WorkstreamId, (u32, u32)> = BTreeMap::new();
    match does {
        RulePart::Hide {
            kind,
            bridge,
            findings,
        } => {
            let candidates: Vec<(String, String)> = {
                let mut stmt = tx.prepare_cached(HIDE_CANDIDATES)?;
                stmt.query_map(
                    params![kind.as_str(), bridge.as_ref().map(|b| b.as_str())],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
                .collect::<Result<_, _>>()?
            };
            let hidden_state = ProposalState::Hidden {
                rule: hit.title.clone(),
            };
            for (id, packet_json) in candidates {
                let packet: Packet = serde_json::from_str(&packet_json)
                    .map_err(|e| StoreError::decode("packet", e))?;
                let Some(finding) = &packet.finding else {
                    continue;
                };
                if !finding.hideable() || !findings.contains(finding) {
                    continue;
                }
                let id: ProposalId = checked("proposal id", id)?;
                let Some(row) = load(tx, &id)? else {
                    continue;
                };
                set_state(tx, &row.id, &hidden_state, now)?;
                rules::applied(tx, hit)?;
                out.withdrawn.push(row.id.clone());
                if let Some(ws) = &row.workstream {
                    out.touched(ws);
                    let entry = per_ws.entry(ws.clone()).or_default();
                    entry.0 = entry.0.saturating_add(1);
                }
            }
            super::suggest::withdraw_covered_rule_suggestions(
                tx,
                kind,
                bridge.as_ref(),
                findings,
                now,
                out,
            )?;
        }
        RulePart::Never { bridge, target } => {
            let mut ids: Vec<String> = {
                let mut stmt = tx.prepare_cached(NEVER_CANDIDATES)?;
                stmt.query_map(params![bridge.as_str(), target.as_str()], |r| r.get(0))?
                    .collect::<Result<_, _>>()?
            };
            let push_ids: Vec<String> = {
                let mut stmt = tx.prepare_cached(NEVER_PUSH_PROJECT_CANDIDATES)?;
                stmt.query_map(params![bridge.as_str(), target.as_str()], |r| r.get(0))?
                    .collect::<Result<_, _>>()?
            };
            for id in push_ids {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let hidden_state = ProposalState::Hidden {
                rule: hit.title.clone(),
            };
            for id in ids {
                let id: ProposalId = checked("proposal id", id)?;
                let Some(row) = load(tx, &id)? else {
                    continue;
                };
                if row.orphaned {
                    continue;
                }
                match &row.state {
                    ProposalState::CountingDown { approval, .. } => {
                        countdown::withdraw(
                            tx,
                            &row.id,
                            &approval.idempotency_key,
                            &hidden_state,
                            now,
                            out,
                        )?;
                    }
                    ProposalState::Pending => {
                        set_state(tx, &row.id, &hidden_state, now)?;
                        out.withdrawn.push(row.id.clone());
                    }
                    _ => continue,
                }
                rules::applied(tx, hit)?;
                if let Some(ws) = &row.workstream {
                    out.touched(ws);
                    let entry = per_ws.entry(ws.clone()).or_default();
                    entry.0 = entry.0.saturating_add(1);
                }
            }
        }
        RulePart::Ask { bridge, kind, .. } => {
            let candidates: Vec<(String, String)> = {
                let mut stmt = tx.prepare_cached(ASK_CANDIDATES)?;
                stmt.query_map(params![bridge.as_str(), kind.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<_, _>>()?
            };
            for (key, id) in candidates {
                let key: IdempotencyKey = checked("idempotency key", key)?;
                let id: ProposalId = checked("proposal id", id)?;
                let Some(row) = load(tx, &id)? else {
                    continue;
                };
                let ProposalState::CountingDown { approval, .. } = &row.state else {
                    continue;
                };
                let payload = revision(tx, &id, approval.revision)?.payload;
                let decided = super::autonomy::level_of(tx, bridge, kind, &payload)?;
                if decided.held.as_ref().is_some_and(|r| r.seq == hit.seq) {
                    countdown::withdraw(tx, &id, &key, &ProposalState::Pending, now, out)?;
                    rules::applied(tx, hit)?;
                    if let Some(ws) = &row.workstream {
                        out.touched(ws);
                        let entry = per_ws.entry(ws.clone()).or_default();
                        entry.1 = entry.1.saturating_add(1);
                    }
                }
            }
        }
        RulePart::Guide { .. } | RulePart::Other => {}
    }
    for (ws, (hidden, held)) in per_ws {
        out.activity
            .push(add_rule_activity(tx, &ws, hit.seq, hidden, held, 0, now)?);
    }
    Ok(())
}

/// Re-evaluates proposals hidden by `hit` when `hit` just stopped being live.
pub(in crate::store) fn off(
    tx: &Connection,
    hit: &RuleHit,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let rows: Vec<(String, Option<String>, Option<String>)> = {
        let mut stmt = tx.prepare_cached(HIDDEN_BY_RULE)?;
        stmt.query_map([hit.title.id.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?
    };
    let mut shown_per_ws: BTreeMap<WorkstreamId, u32> = BTreeMap::new();
    for (id, target, packet_json) in rows {
        let id: ProposalId = checked("proposal id", id)?;
        let Some(row) = load(tx, &id)? else {
            continue;
        };
        let Ok(restored) = restore_target(tx, &row, now)? else {
            continue;
        };
        if let Some(other) = covering_rule(tx, &row, target.as_deref(), packet_json.as_deref())? {
            let state = ProposalState::Hidden {
                rule: other.title.clone(),
            };
            if other.seq == hit.seq {
                // Same rule still covers this card after an active edit/undo: keep it hidden
                // without double-counting `applied` or churning `withdrawn`.
                if row.state != state {
                    set_state(tx, &row.id, &state, now)?;
                }
                continue;
            }
            set_state(tx, &row.id, &state, now)?;
            rules::applied(tx, &other)?;
            out.withdrawn.push(row.id.clone());
            if let Some(ws) = &row.workstream {
                out.touched(ws);
            }
            continue;
        }
        set_state(tx, &row.id, &restored, now)?;
        out.returned.push(row.id.clone());
        if let Some(ws) = &row.workstream {
            out.touched(ws);
            let entry = shown_per_ws.entry(ws.clone()).or_default();
            *entry = entry.saturating_add(1);
        }
    }
    for (ws, shown) in shown_per_ws {
        out.activity
            .push(add_rule_activity(tx, &ws, hit.seq, 0, 0, shown, now)?);
    }
    Ok(())
}

/// Another enabled rule that now covers `row`, in arrival order (`never` before `hide`).
fn covering_rule(
    tx: &Connection,
    row: &Row,
    target: Option<&str>,
    packet_json: Option<&str>,
) -> Result<Option<RuleHit>, StoreError> {
    let Kind::Action { bridge, kind, .. } = &row.what else {
        return Ok(None);
    };
    if let Some(target) = target
        && let Some(rule) = rules::never_to(tx, bridge, target)?
    {
        return Ok(Some(rule));
    }
    if let Some(packet_json) = packet_json {
        let packet: Packet =
            serde_json::from_str(packet_json).map_err(|e| StoreError::decode("packet", e))?;
        if let Some(finding) = &packet.finding
            && let Some(rule) = rules::hiding(tx, bridge, kind, finding)?
        {
            return Ok(Some(rule));
        }
    }
    Ok(None)
}

/// Tallies one proposal hidden on arrival against the open run of its agent session, if any.
pub(super) fn record_agent_hide(
    tx: &Connection,
    id: &ProposalId,
    rule_seq: i64,
) -> Result<(), StoreError> {
    let run: Option<i64> = tx
        .prepare_cached(
            "SELECT r.seq FROM proposals p
             JOIN agent_runs r ON r.session_seq = p.agent_session AND r.ended_at IS NULL
             WHERE p.id = ?1",
        )?
        .query_row([id.as_str()], |row| row.get(0))
        .optional()?;
    if let Some(run_seq) = run {
        tx.prepare_cached(
            "INSERT INTO agent_rule_hides (run_seq, rule, hidden) VALUES (?1, ?2, 1)
             ON CONFLICT(run_seq, rule) DO UPDATE SET hidden = min(hidden + 1, 4294967295)",
        )?
        .execute(params![run_seq, rule_seq])?;
    }
    Ok(())
}
