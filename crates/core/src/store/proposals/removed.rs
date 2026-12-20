//! A removed bridge’s or superseded sender’s proposals: they can never be sent, so each that waits for you or for a
//! time is withdrawn and leaves the Inbox. What may have reached the bridge keeps its state
//! (I3): its answer, or yours, decides.
//!
//! - **Withdrawn:** pending, stale, deferred (its watch ends), hidden, counting down (yours or
//!   by autonomy: its approval withdrawn), failed, not sent, expired, and a send that nothing
//!   may have reached ([`may_have_gone`]): its action stops, `not_sent`.
//! - **Kept:** unknown, a send that may have gone, and everything decided.
//! - A suggestion is never one of these: the bridge's setup card is withdrawn by
//!   [`super::needs_settings`].

use armageddon_proto::local_api::{ProposalId, ProposalState};
use armageddon_proto::{BridgeId, IdempotencyKey, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

use super::{Kind, checked, countdown, load, ns, set_state};
use crate::effects::Executed;
use crate::store::StoreError;

pub(super) const CURRENT: &str = "SELECT id FROM proposals
    WHERE bridge_id = ?1 AND orphaned = 0 AND state_name IN
      ('pending', 'stale', 'deferred', 'hidden', 'counting_down',
       'failed', 'not_sent', 'expired', 'sending')
    ORDER BY seq";

pub(super) const MARK: &str = "UPDATE proposals SET orphaned = 1
    WHERE bridge_id = ?1 AND orphaned = 0";

pub(super) const WAITING: &str = "SELECT id FROM proposals WHERE orphaned = 1
    AND state_name IN ('pending', 'stale', 'deferred', 'hidden', 'counting_down', 'sending')
    ORDER BY seq";

/// `bridge` is being forgotten: each of its proposals that can't be sent any more, withdrawn
/// (named in `changed` for a countdown, in `withdrawn` otherwise). Its scope evidence, levels
/// and overrides go. Even a send kept because it may have gone belongs to this registration
/// alone. Mark it in the same transaction that removes the bridge.
pub(in crate::store) fn forget(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    retire(conn, bridge, now, out, MARK)?;
    for table in [
        "autonomy_levels",
        "autonomy_overrides",
        "autonomy_request_levels",
        "target_scopes",
    ] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE bridge_id = ?1"),
            [bridge.as_str()],
        )?;
    }
    Ok(())
}

/// The same registration now sends as somebody else. Keep negative evidence
/// and restrictions. Auto and Countdown require a new decision, even if the
/// account later switches back. A positive exception to Never falls back to Never.
pub(in crate::store) fn sender_changed(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    conn.prepare_cached("UPDATE bridges SET link_source=randomblob(16) WHERE bridge_id=?1")?
        .execute([bridge.as_str()])?;
    retire(
        conn,
        bridge,
        now,
        out,
        "UPDATE proposals SET orphaned = 1, sender_changed = 1
         WHERE bridge_id = ?1 AND orphaned = 0",
    )?;
    limit_authority(conn, bridge)
}

pub(super) fn limit_authority(conn: &Connection, bridge: &BridgeId) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE autonomy_levels SET level = 'ask', seconds = NULL, confirmed = 0
         WHERE bridge_id = ?1 AND level IN ('auto', 'countdown')",
    )?
    .execute([bridge.as_str()])?;
    conn.prepare_cached(
        "UPDATE autonomy_overrides AS o SET level = CASE WHEN EXISTS (
             SELECT 1 FROM autonomy_levels l WHERE l.bridge_id = o.bridge_id
               AND l.kind = o.kind AND l.level = 'never'
         ) THEN 'never' ELSE 'ask' END, seconds = NULL, confirmed = 0
         WHERE bridge_id = ?1 AND level IN ('auto', 'countdown')",
    )?
    .execute([bridge.as_str()])?;
    // V21: these memberships can still restrict a decision. Only a fresh
    // report (including a duplicate) can prove each one again.
    conn.prepare_cached("UPDATE target_scopes SET proven = 0 WHERE bridge_id = ?1 AND proven = 1")?
        .execute([bridge.as_str()])?;
    Ok(())
}

fn retire(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
    mark: &str,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE actions SET orphaned_at = ?2 WHERE bridge_id = ?1 AND orphaned_at IS NULL",
    )?
    .execute(params![bridge.as_str(), ns(Timestamp::from(now))?])?;
    // Only this registration's cards. A late answer on an older registration
    // stays as it is when its replacement is removed.
    let ids: Vec<String> = conn
        .prepare_cached(CURRENT)?
        .query_map([bridge.as_str()], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    conn.prepare_cached(mark)?.execute([bridge.as_str()])?;
    for id in ids {
        let id: ProposalId = checked("proposal id", id)?;
        withdraw(conn, &id, now, out)?;
    }
    Ok(())
}

/// An upgrade can identify old cards even when the bridge id has since been
/// registered again. Withdraw just those cards, leaving the new registration
/// and all settled outcomes alone.
pub(in crate::store) fn withdraw_marked(
    conn: &Connection,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let ids = conn
        .prepare_cached(WAITING)?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        withdraw(conn, &checked("proposal id", id)?, now, out)?;
    }
    Ok(())
}

/// The bridges that have proposals but no registration: removed before their proposals were
/// withdrawn with them.
pub(in crate::store) fn orphans(conn: &Connection) -> Result<Vec<BridgeId>, StoreError> {
    conn.prepare_cached(
        "SELECT DISTINCT p.bridge_id FROM proposals p
         WHERE p.bridge_id IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM bridges b WHERE b.bridge_id = p.bridge_id)
         ORDER BY p.bridge_id",
    )?
    .query_map([], |row| row.get::<_, String>(0))?
    .map(|id| checked("bridge id", id?))
    .collect()
}

/// Read the durable cause even if an old attempt was put away after
/// detachment. No inference from the currently registered sender.
pub(super) fn bridge_change(
    conn: &Connection,
    id: &ProposalId,
) -> Result<Option<armageddon_proto::local_api::wire::BridgeChange>, StoreError> {
    use armageddon_proto::local_api::wire::BridgeChange;
    let (sender, review): (bool, bool) = conn
        .prepare_cached("SELECT sender_changed, upgrade_review FROM proposals WHERE id = ?1")?
        .query_row([id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(if sender {
        Some(BridgeChange::SenderChanged)
    } else if review {
        Some(BridgeChange::UpgradeReview)
    } else {
        None
    })
}

/// Withdraw an unsendable proposal. Preserve anything that may have gone.
pub(super) fn withdraw(
    conn: &Connection,
    id: &ProposalId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let Some(row) = load(conn, id)? else {
        return Ok(());
    };
    if !matches!(row.what, Kind::Action { .. }) {
        return Ok(());
    }
    let withdrawn = ProposalState::Withdrawn {
        bridge_change: bridge_change(conn, id)?,
        at: Timestamp::from(now),
    };
    match &row.state {
        ProposalState::CountingDown { approval, .. } => {
            countdown::withdraw(conn, id, &approval.idempotency_key, &withdrawn, now, out)?;
        }
        ProposalState::Sending { approval, .. } => {
            let key = &approval.idempotency_key;
            if may_have_gone(conn, key)? {
                return Ok(());
            }
            // Nothing reached the bridge: the action stops, never to be sent or taken up.
            conn.prepare_cached(
                "UPDATE actions SET state = 'not_sent', wake_at = NULL, wake_for = NULL,
                   settled_at = ?2
                 WHERE idempotency_key = ?1",
            )?
            .execute(params![key.as_str(), ns(Timestamp::from(now))?])?;
            set_state(conn, id, &withdrawn, now)?;
            out.withdrawn.push(id.clone());
        }
        ProposalState::Pending
        | ProposalState::Stale { .. }
        | ProposalState::Deferred { .. }
        | ProposalState::Hidden { .. }
        | ProposalState::Failed { .. }
        | ProposalState::NotSent { .. }
        | ProposalState::Expired { .. } => {
            // A deferral's live watch ends with it, in `set_state`.
            set_state(conn, id, &withdrawn, now)?;
            out.withdrawn.push(id.clone());
        }
        ProposalState::Sent { .. }
        | ProposalState::Unknown { .. }
        | ProposalState::Rejected { .. }
        | ProposalState::Dismissed { .. }
        | ProposalState::Accepted { .. }
        | ProposalState::Withdrawn { .. } => return Ok(()),
    }
    if let Some(workstream) = &row.workstream {
        out.touched(workstream);
    }
    Ok(())
}

/// Whether the action `key` may have reached its bridge: a call in flight, the key acknowledged,
/// or a Post answered anything but `not_delivered` (or not yet answered). The schema's own
/// test, `actions_unsent_stays_unsent`'s.
fn may_have_gone(conn: &Connection, key: &IdempotencyKey) -> Result<bool, StoreError> {
    let gone: Option<bool> = conn
        .prepare_cached(
            "SELECT a.calling IS NOT NULL OR a.acked_at IS NOT NULL
                    OR EXISTS (SELECT 1 FROM action_calls c
                               WHERE c.idempotency_key = a.idempotency_key AND c.call = 'post'
                                 AND c.answer IS NOT 'not_delivered')
             FROM actions a WHERE a.idempotency_key = ?1",
        )?
        .query_row([key.as_str()], |row| row.get(0))
        .optional()?;
    // No action yet for a sending proposal can't be: the approval reserves it. Read as gone,
    // which keeps the state.
    Ok(gone.unwrap_or(true))
}
