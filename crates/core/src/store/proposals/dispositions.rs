//! What you do with a proposal other than approving it: drafts, deferring, rejecting,
//! dismissing, restoring, and feedback.

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::proposals::{
    Defer, DeferProposal, DismissProposal, RejectProposal, RestoreProposal, SaveDraft, SendFeedback,
};
use armageddon_proto::local_api::wire::BridgeChange;
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, ProposalBrief, ProposalId, ProposalState, StateName,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::{
    APPROVABLE, CallError, Happened, Kind, Row, add_activity, answer, conflict, countdown, invalid,
    invalid_all, load_or_not_found, ns, set_state, suggestion_refused, workstreams,
};
use crate::effects::{Effect, Executed};
use crate::store::Store;

/// The states you can defer from: those waiting on you that nothing is in flight for, and a
/// deferral, to change its time. An `unknown` waits for your answer first.
const DEFERRABLE: [StateName; 6] = [
    StateName::Pending,
    StateName::Stale,
    StateName::Failed,
    StateName::NotSent,
    StateName::Expired,
    StateName::Deferred,
];

/// The states you can reject or dismiss from: those you can defer from, and one hidden by a rule.
const DECLINABLE: [StateName; 7] = [
    StateName::Pending,
    StateName::Stale,
    StateName::Failed,
    StateName::NotSent,
    StateName::Expired,
    StateName::Deferred,
    StateName::Hidden,
];

/// The states `restore` brings back (*Restore*, *Show anyway*).
const RESTORABLE: [StateName; 4] = [
    StateName::Deferred,
    StateName::Hidden,
    StateName::Rejected,
    StateName::Dismissed,
];

fn bridge_conflict(row: &Row, why: BridgeChange) -> CallError {
    let message = match why {
        BridgeChange::Removing => {
            "This proposal can’t be restored while its bridge is being removed."
        }
        BridgeChange::Removed => {
            "This proposal belonged to a removed bridge and can’t be restored."
        }
        BridgeChange::SenderChanged => {
            "This bridge changed senders. This proposal can’t be restored."
        }
        BridgeChange::UpgradeReview => "This proposal needs review after an upgrade.",
        BridgeChange::Other(_) => "This proposal can’t be restored.",
    };
    let mut error = ApiError::new(ApiErrorCode::Conflict, message);
    error.details.bridge_change = Some(why);
    error.details.conflicts.push(row.conflict());
    CallError::Refused(error)
}

/// How a disposition treats a suggestion.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForSuggestion {
    Allowed,
    /// `invalid_params` at `id`.
    Refused,
}

impl Store {
    /// `proposals.save_draft`: keeps an edit of the current revision without approving it, or
    /// with no payload discards it. A draft never sends and never changes the revision or its
    /// hash. It is size-checked only: a draft may be half typed, and approving it goes through
    /// `edit_and_approve`, which checks it. An edit of a proposal counting down withdraws the
    /// countdown first: it is pending again.
    pub fn save_draft(
        &mut self,
        params: &SaveDraft,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        if super::approve::local(&row) {
            return Err(invalid_all(vec![super::approve::alone("id")]));
        }
        let Kind::Action { revision: n, .. } = &row.what else {
            return Err(suggestion_refused("id"));
        };
        match &params.payload {
            None => {
                tx.prepare_cached("DELETE FROM drafts WHERE proposal_id = ?1")?
                    .execute([row.id.as_str()])?;
            }
            Some(payload) => {
                if !APPROVABLE.contains(&row.state.name()) || params.base_revision != *n {
                    return Err(conflict(vec![row.conflict()]));
                }
                let payload = serde_json::to_string(payload)
                    .map_err(|e| invalid("payload", e.to_string()))?;
                if let ProposalState::CountingDown { approval, .. } = &row.state {
                    // An edit is a revision to come: the countdown covered this one only.
                    countdown::withdraw(
                        &tx,
                        &row.id,
                        &approval.idempotency_key,
                        &ProposalState::Pending,
                        now,
                        &mut Executed::default(),
                    )?;
                }
                tx.prepare_cached(
                    "INSERT INTO drafts (proposal_id, base_revision, payload, saved_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (proposal_id) DO UPDATE SET base_revision = excluded.base_revision,
                       payload = excluded.payload, saved_at = excluded.saved_at",
                )?
                .execute(params![
                    row.id.as_str(),
                    n,
                    payload,
                    ns(Timestamp::from(now))?
                ])?;
            }
        }
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(brief)
    }

    /// `proposals.defer`: until a time, or until the next event a watch matches, of the
    /// proposal's workstream if it has one. It comes back at that time, when the watch
    /// fires, or [`WATCH_LIFE`](crate::store::WATCH_LIFE) after: the `WakeAt` of either comes
    /// with it. Deferring again replaces the deferral, and its watch.
    pub fn defer(
        &mut self,
        params: &DeferProposal,
        now: jiff::Timestamp,
    ) -> Result<(ProposalBrief, Executed), CallError> {
        params.check().map_err(invalid_all)?;
        let to = ProposalState::Deferred {
            until: params.until.clone(),
        };
        let mut out = Executed::default();
        let brief = self.dispose_with(
            &params.id,
            &DEFERRABLE,
            ForSuggestion::Allowed,
            to,
            now,
            |tx, row| {
                match &params.until {
                    Defer::Time { at } => out.effects.push(Effect::WakeAt { at: *at }),
                    Defer::Event(watch) => workstreams::defer_watch(
                        tx,
                        &row.id,
                        row.workstream.as_ref(),
                        watch,
                        now,
                        &mut out,
                    )?,
                }
                Ok(())
            },
        )?;
        Ok((brief, out))
    }

    /// `proposals.reject`: you said no, with your reason if any. A suggestion is dismissed
    /// instead: `invalid_params` at `id`.
    pub fn reject(
        &mut self,
        params: &RejectProposal,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        params.check().map_err(invalid_all)?;
        let to = ProposalState::Rejected {
            at: Timestamp::from(now),
            reason: params.reason.clone(),
        };
        self.dispose(&params.id, &DECLINABLE, ForSuggestion::Refused, to, now)
    }

    /// `proposals.dismiss`: an action you won't act on, or a suggestion's *Not now*.
    pub fn dismiss(
        &mut self,
        params: &DismissProposal,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        let to = ProposalState::Dismissed {
            at: Timestamp::from(now),
        };
        self.dispose_with(
            &params.id,
            &DECLINABLE,
            ForSuggestion::Allowed,
            to,
            now,
            |tx, row| {
                super::suggest::on_dismiss(tx, row, now, &mut Executed::default())?;
                Ok(())
            },
        )
    }

    /// Restore the current revision with its latest outcome, or check its target if
    /// unattempted. The disposition's Activity item follows the card. No new item.
    pub fn restore(
        &mut self,
        params: &RestoreProposal,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        if !row.orphaned && !RESTORABLE.contains(&row.state.name()) {
            return Err(conflict(vec![row.conflict()]));
        }
        let state = restore_target(&tx, &row, now)?.map_err(|why| bridge_conflict(&row, why))?;
        set_state(&tx, &row.id, &state, now)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(brief)
    }

    /// `proposals.feedback`: records feedback; `not_like_this` counts toward a suggested
    /// `rule.add` card (rule 4).
    pub fn feedback(
        &mut self,
        params: &SendFeedback,
        now: jiff::Timestamp,
    ) -> Result<(), CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        tx.prepare_cached(
            "INSERT INTO feedback (proposal_id, at, not_like_this, text) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![
            row.id.as_str(),
            ns(Timestamp::from(now))?,
            params.not_like_this,
            params.text
        ])?;
        if params.not_like_this {
            super::suggest::record_finding_dismissal(&tx, &row, now, &mut Executed::default())?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Moves `id` from one of `from` to `to`, with a disposition's Activity row.
    /// A draft stays: restoring brings the card back with it.
    fn dispose(
        &mut self,
        id: &ProposalId,
        from: &[StateName],
        suggestion: ForSuggestion,
        to: ProposalState,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        self.dispose_with(id, from, suggestion, to, now, |_, _| Ok(()))
    }

    /// [`Self::dispose`], then `then` in the same transaction, before the answer.
    fn dispose_with(
        &mut self,
        id: &ProposalId,
        from: &[StateName],
        suggestion: ForSuggestion,
        to: ProposalState,
        now: jiff::Timestamp,
        then: impl FnOnce(&rusqlite::Transaction<'_>, &Row) -> Result<(), CallError>,
    ) -> Result<ProposalBrief, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, id)?;
        if row.is_suggestion() && suggestion == ForSuggestion::Refused {
            return Err(suggestion_refused("id"));
        }
        if !from.contains(&row.state.name()) {
            return Err(conflict(vec![row.conflict()]));
        }
        set_state(&tx, &row.id, &to, now)?;
        add_activity(&tx, &row, Happened::Disposition, now)?;
        then(&tx, &row)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(brief)
    }
}

/// What state a restorable card comes back to, shared by `proposals.restore` and rule
/// re-evaluation when a rule turns off: checks that the card isn't orphaned, its bridge is still
/// registered and not being removed, and reads `stale::back`.
pub(super) fn restore_target(
    conn: &rusqlite::Connection,
    row: &Row,
    now: jiff::Timestamp,
) -> Result<Result<ProposalState, BridgeChange>, super::StoreError> {
    // A card can already have left the Inbox. Read its own reason even
    // if the current account or registration now looks identical.
    if row.orphaned {
        let why = super::removed::bridge_change(conn, &row.id)?.unwrap_or(BridgeChange::Removed);
        return Ok(Err(why));
    }
    if let Kind::Action { bridge, .. } = &row.what {
        match conn
            .prepare_cached("SELECT removing FROM bridges WHERE bridge_id = ?1")?
            .query_row([bridge.as_str()], |r| r.get(0))
            .optional()?
        {
            None => return Ok(Err(BridgeChange::Removed)),
            Some(true) => return Ok(Err(BridgeChange::Removing)),
            Some(false) => {}
        }
    }
    let (state, orphaned) = super::stale::back(conn, row, now)?;
    if orphaned {
        return Ok(Err(BridgeChange::Removed));
    }
    Ok(Ok(state))
}
