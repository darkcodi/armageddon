//! Countdowns (plan §4 M4): an approval that sends at `sends_at` unless it is cancelled or
//! withdrawn first.
//!
//! - **Started** by a kind at *Countdown* in its scope: at propose, `by: countdown`; when you
//!   approve, `by: you`. The approval is made at once, with its key, `sends_at` and a deadline
//!   15 minutes after it; nothing is reserved until it ends.
//! - **Ended** by [`Store::wake`] once `sends_at` has passed ([`due`]): the action is reserved
//!   for that same approval and the executor begins it. One that ended while the daemon was
//!   down goes at once, and its deadline decides: past it, the executor makes it `expired`.
//! - **Withdrawn** back to `pending`, with no Activity item, by a cancel, a new revision (a
//!   draft, an edit), or a level that no longer allows it (only those `by: countdown`); to
//!   `stale`, by a change to its target; or to `withdrawn`, by its bridge's removal
//!   ([`withdraw`]).
//! - An approval covers its revision only: a live countdown's approval is always the
//!   proposal's current revision's.

use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{CancelCountdown, check_preview_fields};
use armageddon_proto::local_api::{
    Approval, Approver, ProposalBrief, ProposalId, ProposalState, StateName,
};
use armageddon_proto::{BridgeId, IdempotencyKey, Timestamp};
use jiff::SignedDuration;
use rusqlite::{Connection, TransactionBehavior, params};

use super::approve::{DEADLINE, send_approved};
use super::incident::guard;
use super::{
    CallError, Kind, Row, answer, approver_str, checked, conflict, load, load_or_not_found, ns,
    revision, set_state,
};
use crate::effects::{Changed, Effect, Executed};
use crate::store::{Store, StoreError};

/// Starts a countdown of `row`'s current revision, `by`, that sends `seconds` from `now`: its
/// approval, its live row, the state `counting_down`, and the wake at `sends_at`. The draft is
/// gone, as when an approval sends.
pub(super) fn start(
    conn: &Connection,
    row: &Row,
    by: Approver,
    seconds: u32,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    let Kind::Action { revision: n, .. } = &row.what else {
        return Err(StoreError::decode("proposal", "a suggestion counting down").into());
    };
    let key = crate::ids::idempotency_key(now)?;
    let at = Timestamp::from(now);
    let later = |from: jiff::Timestamp, by: SignedDuration| {
        from.checked_add(by)
            .map(Timestamp::from)
            .map_err(|_| StoreError::Clock(at))
    };
    let sends_at = later(now, SignedDuration::from_secs(i64::from(seconds)))?;
    let deadline = later(sends_at.as_jiff(), DEADLINE)?;
    conn.prepare_cached(
        "INSERT INTO approvals
           (idempotency_key, proposal_id, revision, by, at, deadline, sends_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        key.as_str(),
        row.id.as_str(),
        n,
        approver_str(by),
        ns(at)?,
        ns(deadline)?,
        ns(sends_at)?
    ])?;
    conn.prepare_cached(
        "INSERT INTO countdowns (idempotency_key, proposal_id, sends_at) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![key.as_str(), row.id.as_str(), ns(sends_at)?])?;
    let state = ProposalState::CountingDown {
        approval: Approval {
            by,
            at,
            revision: *n,
            idempotency_key: key.clone(),
            deadline,
        },
        sends_at,
    };
    set_state(conn, &row.id, &state, now)?;
    conn.prepare_cached("DELETE FROM drafts WHERE proposal_id = ?1")?
        .execute([row.id.as_str()])?;
    out.effects.push(Effect::WakeAt { at: sends_at });
    Ok(())
}

/// Withdraws the countdown `key` of `proposal`: its approval is withdrawn, its row gone, and
/// the proposal `to`, pending again or stale, with no Activity item. `changed` says so.
pub(super) fn withdraw(
    conn: &Connection,
    proposal: &ProposalId,
    key: &IdempotencyKey,
    to: &ProposalState,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    conn.prepare_cached("UPDATE approvals SET withdrawn_at = ?2 WHERE idempotency_key = ?1")?
        .execute(params![key.as_str(), ns(now.into())?])?;
    conn.prepare_cached("DELETE FROM countdowns WHERE idempotency_key = ?1")?
        .execute([key.as_str()])?;
    set_state(conn, proposal, to, now)?;
    out.changed.push(Changed {
        proposal: proposal.clone(),
        key: key.clone(),
        from: StateName::CountingDown,
        to: to.name(),
    });
    Ok(())
}

/// The live countdowns a query over `countdowns c JOIN approvals a JOIN proposals p` finds:
/// each key with its proposal.
fn live<P: rusqlite::Params>(
    conn: &Connection,
    filter: &str,
    params: P,
) -> Result<Vec<(IdempotencyKey, ProposalId)>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT c.idempotency_key, c.proposal_id FROM countdowns c
           JOIN approvals a USING (idempotency_key)
           JOIN proposals p ON p.id = c.proposal_id
         WHERE {filter} ORDER BY c.sends_at, c.idempotency_key"
    ))?;
    let rows = stmt
        .query_map(params, |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(key, id)| {
            Ok((
                checked("idempotency key", key)?,
                checked("proposal id", id)?,
            ))
        })
        .collect()
}

/// After `kind` of `bridge` changed level: each countdown its level started (`by: countdown`)
/// whose proposal's kind and scope are no longer at *Countdown* is withdrawn. One still at
/// *Countdown*, at other seconds too, keeps its `sends_at`; those you started stay.
pub(super) fn recheck(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &armageddon_proto::ActionKind,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let started = live(
        conn,
        "a.by = 'countdown' AND p.bridge_id = ?1 AND p.kind = ?2",
        params![bridge.as_str(), kind.as_str()],
    )?;
    recheck_policy(conn, started, Some(now), out)
}

/// V21 rechecks every approval made by policy before the first wake.
/// Where authority is missing, treat the approval as withdrawn from its
/// start. There is no supplied daemon clock during migration.
pub(in crate::store) fn upgrade_countdowns(conn: &Connection) -> Result<(), StoreError> {
    let started = live(conn, "a.by = 'countdown'", [])?;
    recheck_policy(conn, started, None, &mut Executed::default())
}

fn recheck_policy(
    conn: &Connection,
    started: Vec<(IdempotencyKey, ProposalId)>,
    now: Option<jiff::Timestamp>,
    out: &mut Executed,
) -> Result<(), StoreError> {
    for (key, id) in started {
        let row = load(conn, &id)?.ok_or_else(|| StoreError::decode("countdown", "no proposal"))?;
        let (Kind::Action { bridge, kind, .. }, ProposalState::CountingDown { approval, .. }) =
            (&row.what, &row.state)
        else {
            return Err(StoreError::decode("countdown", "missing action approval"));
        };
        let payload = revision(conn, &id, approval.revision)?.payload;
        let level = if now.is_none() {
            // V20 repairs historical policy approvals before incidents and rules exist.
            super::autonomy::policy_level(conn, bridge, kind, &payload)?.level
        } else {
            guard::level(conn, &id, bridge, kind, &payload)?
        };
        if !matches!(level, Level::Countdown { .. }) {
            withdraw(
                conn,
                &id,
                &key,
                &ProposalState::Pending,
                now.unwrap_or_else(|| approval.at.into()),
                out,
            )?;
        }
    }
    Ok(())
}

/// End each due countdown, earliest first. Check the registration, preview
/// and any policy approval again before reserving the action.
pub(super) fn due(
    conn: &Connection,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    for (key, id) in live(conn, "c.sends_at <= ?1", [ns(now.into())?])? {
        let row = load(conn, &id)?.ok_or_else(|| StoreError::decode("countdown", "no proposal"))?;
        let ProposalState::CountingDown { approval, .. } = &row.state else {
            return Err(StoreError::decode("countdown", "its proposal isn't counting down").into());
        };
        if approval.idempotency_key != key {
            return Err(StoreError::decode("countdown", "another approval's").into());
        }
        let Kind::Action { bridge, kind, .. } = &row.what else {
            return Err(StoreError::decode("countdown", "a suggestion").into());
        };
        if row.orphaned
            || !conn
                .prepare_cached("SELECT 1 FROM bridges WHERE bridge_id = ?1 AND removing = 0")?
                .exists([bridge.as_str()])?
        {
            let gone = ProposalState::Withdrawn {
                bridge_change: super::removed::bridge_change(conn, &id)?,
                at: now.into(),
            };
            withdraw(conn, &id, &key, &gone, now, out)?;
            continue;
        }
        if super::stale::mark_playbook(conn, &row, now, out)? {
            continue;
        }
        let approved = revision(conn, &id, approval.revision)?;
        // A later report can reveal an additional restrictive scope
        // without changing the target revision or the rules themselves.
        if !conn
            .prepare_cached("SELECT 1 FROM hellos WHERE bridge_id = ?1")?
            .exists([bridge.as_str()])?
            || check_preview_fields(kind, &approved.payload).is_err()
        {
            withdraw(conn, &id, &key, &ProposalState::Pending, now, out)?;
            continue;
        }
        if let Some(target) = crate::basis::target(kind, &approved.payload)
            && let Some(rule) = crate::store::rules::never_to(conn, bridge, target.as_str())?
        {
            crate::store::rules::applied(conn, &rule)?;
            let hidden = ProposalState::Hidden { rule: rule.title };
            withdraw(conn, &id, &key, &hidden, now, out)?;
            continue;
        }
        if approval.by == Approver::Countdown {
            // Your `ask` rule holds it for you: it counts as applied.
            let decided = guard::decided(conn, &id, bridge, kind, &approved.payload)?;
            if !matches!(decided.level, Level::Countdown { .. }) {
                if let Some(rule) = &decided.held {
                    crate::store::rules::applied(conn, rule)?;
                }
                withdraw(conn, &id, &key, &ProposalState::Pending, now, out)?;
                continue;
            }
        }
        let approval = approval.clone();
        conn.prepare_cached("DELETE FROM countdowns WHERE idempotency_key = ?1")?
            .execute([key.as_str()])?;
        out.changed.push(Changed {
            proposal: id.clone(),
            key: key.clone(),
            from: StateName::CountingDown,
            to: StateName::Sending,
        });
        send_approved(conn, &row, &approval, now, out)?;
    }
    Ok(())
}

/// The earliest `sends_at` of a live countdown.
pub(super) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT min(sends_at) FROM countdowns")?
        .query_row([], |row| row.get(0))?)
}

impl Store {
    /// `proposals.cancel_countdown`: back to pending, the approval withdrawn, nothing reserved
    /// or sent, no Activity item. Any state but `counting_down` is `conflict` naming it: a
    /// countdown that already ended is `sending`. A cancel after `sends_at` but before
    /// [`Store::wake`] ended it wins: nothing was reserved.
    pub fn cancel_countdown(
        &mut self,
        params: &CancelCountdown,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        let ProposalState::CountingDown { approval, .. } = &row.state else {
            return Err(conflict(vec![row.conflict()]));
        };
        withdraw(
            &tx,
            &row.id,
            &approval.idempotency_key,
            &ProposalState::Pending,
            now,
            &mut Executed::default(),
        )?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(brief)
    }
}
