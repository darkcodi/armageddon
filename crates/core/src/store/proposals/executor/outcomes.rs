//! A bridge's outcome for an action, however it came: pushed, in a Post's or a Get's answer,
//! or as a `422` (SPEC §12.5, §17.1).
//!
//! - **The same outcome again** (its JCS equal to the one recorded) is a duplicate: accepted,
//!   and it changes nothing.
//! - **The first outcome** of an action the executor sent is recorded.
//! - **`unknown` is replaced once**, by `succeeded` or `failed`. The executor's own `unknown` is
//!   no outcome of the bridge's, so the bridge's first outcome of any status replaces it.
//! - **After `expired` or `not_sent`:** for an action that never reached the bridge, any outcome
//!   is `conflict`, with an anomaly: the bridge can't hold its body. For one whose Post may have
//!   reached it (a `404` past the deadline settled it), `succeeded` or `unknown` is recorded,
//!   once, with an anomaly: the bridge now says it happened, or may have. `failed` or `rejected`
//!   agrees with what is recorded: a duplicate, which stops the bridge's retries.
//! - **Anything else** is `conflict`, and changes nothing.

use armageddon_proto::{
    ActionOutcome, ActionStatus, BridgeId, ErrorCode, Precondition, PreconditionName, Timestamp,
    jcs,
};
use rusqlite::{Connection, TransactionBehavior};

use super::check::cut;
use super::{
    Action, ActionState, Finding, UnknownBy, acked, anomaly, finish, load, posts, settle, state_of,
};
use crate::effects::{Executed, Pushed};
use crate::store::{Store, StoreError};

/// Whether `o` is an outcome for `a` that SPEC allows.
pub(super) fn valid(a: &Action, o: &ActionOutcome) -> bool {
    o.idempotency_key == a.key && o.check().is_empty()
}

/// Records `o` for `a` as the rules above say.
pub(super) fn record(
    conn: &Connection,
    a: &mut Action,
    o: ActionOutcome,
    now: Timestamp,
    out: &mut Executed,
) -> Result<Pushed, StoreError> {
    let value = serde_json::to_value(&o).map_err(|e| StoreError::decode("outcome", e))?;
    let text = jcs::to_string(&value).map_err(|e| StoreError::decode("outcome", e))?;
    if a.outcome
        .as_ref()
        .is_some_and(|(stored, _)| *stored == text)
    {
        return Ok(Pushed::Duplicate);
    }
    let status = o.status;
    let takes = match a.state {
        ActionState::Reserved => {
            anomaly(
                a,
                format!("an outcome for {}, which was never sent", a.key),
                out,
            );
            false
        }
        ActionState::Sent | ActionState::Accepted => true,
        ActionState::Unknown => match &a.outcome {
            None => true,
            Some((_, before)) => a.outcomes < 2 && status.may_replace(before.status),
        },
        ActionState::Expired | ActionState::NotSent => {
            if posts(conn, &a.key)?.reached == 0 {
                anomaly(
                    a,
                    format!("an outcome for {}, which never reached the bridge", a.key),
                    out,
                );
                false
            } else {
                match status {
                    ActionStatus::Succeeded | ActionStatus::Unknown => {
                        anomaly(
                            a,
                            format!(
                                "the bridge answered 404 for {} past its deadline, and then that \
                                 it was {}",
                                a.key,
                                status_str(status)
                            ),
                            out,
                        );
                        true
                    }
                    ActionStatus::Failed | ActionStatus::Rejected => {
                        return Ok(Pushed::Duplicate);
                    }
                }
            }
        }
        // The executor's own `rejected`, from a `422`, the bridge never acknowledged: a Post
        // that arrived in time but was slow at the bridge may have been taken after it, and
        // been refused as queued past its deadline. Failed or rejected agrees: nothing happened.
        ActionState::Rejected if super::refused(a) => {
            if matches!(status, ActionStatus::Failed | ActionStatus::Rejected) {
                return Ok(Pushed::Duplicate);
            }
            anomaly(
                a,
                format!(
                    "the bridge refused {}, and then said it was {}",
                    a.key,
                    status_str(status)
                ),
                out,
            );
            false
        }
        ActionState::Succeeded | ActionState::Failed | ActionState::Rejected => false,
    };
    if !takes {
        return Ok(Pushed::Conflict);
    }
    a.heard_at.get_or_insert(now);
    if status == ActionStatus::Rejected
        && o.error.as_ref().map(|e| &e.code) == Some(&ErrorCode::PreconditionFailed)
    {
        a.finding = Some(named(conn, a, &o)?);
    }
    settle(a, state_of(status), now);
    a.unknown_by = (status == ActionStatus::Unknown).then_some(UnknownBy::Bridge);
    a.outcome = Some((text, o));
    a.outcomes += 1;
    Ok(Pushed::Recorded)
}

fn status_str(status: ActionStatus) -> &'static str {
    match status {
        ActionStatus::Succeeded => "succeeded",
        ActionStatus::Failed => "failed",
        ActionStatus::Rejected => "rejected",
        ActionStatus::Unknown => "unknown",
    }
}

/// The precondition a bridge's `precondition_failed` names: its `field`
/// (`preconditions.<name>` or `<name>`) when the revision carries it; else the revision's one
/// precondition other than `exists`; else `exists`. What was found is the error's `found`
/// (SPEC §12.4), never its message, which is words for people: without one, the card says only
/// what changed. For `not_replied_since`, a `found` that is a time is when you replied.
fn named(conn: &Connection, a: &Action, o: &ActionOutcome) -> Result<Finding, StoreError> {
    let carried: Vec<PreconditionName> = super::super::revision(conn, &a.proposal, a.revision)?
        .preconditions
        .names()
        .collect();
    let error = o.error.as_ref();
    let field = error
        .and_then(|e| e.field.as_deref())
        .map(|f| f.strip_prefix("preconditions.").unwrap_or(f));
    let others: Vec<&PreconditionName> = carried
        .iter()
        .filter(|p| p.known() != Some(Precondition::Exists))
        .collect();
    let precondition = match carried.iter().find(|p| Some(p.as_str()) == field) {
        Some(p) => p.clone(),
        None => match others.as_slice() {
            [only] => (*only).clone(),
            _ => Precondition::Exists.into(),
        },
    };
    let found = error
        .and_then(|e| e.found.as_deref())
        .map(cut)
        .filter(|f| !f.is_empty());
    let changed_at = found
        .as_deref()
        .filter(|_| precondition.known() == Some(Precondition::NotRepliedSince))
        .and_then(|f| Timestamp::parse(f).ok());
    Ok(Finding {
        precondition,
        found,
        changed_at,
    })
}

impl Store {
    /// A bridge's pushed outcome for an action (`POST /v1/outcomes`). A different bridge
    /// id gets `NotFound`. Removing the registration stops outbound calls about the key,
    /// but a bridge added back with its outbox intact can still push a queued outcome
    /// bearing that key. It follows the same rules as any other late outcome.
    pub fn outcome_pushed(
        &mut self,
        bridge: &BridgeId,
        outcome: ActionOutcome,
        now: jiff::Timestamp,
    ) -> Result<(Pushed, Executed), StoreError> {
        if let Some(problem) = outcome.check().into_iter().next() {
            return Ok((
                Pushed::Invalid {
                    path: problem.path,
                    message: problem.message,
                },
                Executed::default(),
            ));
        }
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let Some(mut a) = load(&tx, &outcome.idempotency_key)? else {
            return Ok((Pushed::NotFound, out));
        };
        // A local action never reached a bridge: none can answer for it.
        if a.bridge != *bridge || a.local {
            return Ok((Pushed::NotFound, out));
        }
        let pushed = record(&tx, &mut a, outcome, now, &mut out)?;
        if pushed == Pushed::Recorded {
            // The bridge pushes only what it holds. (A `422`'s outcome, made up here, isn't.)
            acked(&mut a, now);
        }
        finish(&tx, &a, now, &mut out)?;
        tx.commit()?;
        Ok((pushed, out))
    }
}
