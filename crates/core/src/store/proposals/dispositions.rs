//! What you do with a proposal other than approving it: drafts, deferring, rejecting,
//! dismissing, restoring, and feedback.

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::proposals::{
    Defer, DeferProposal, DismissProposal, RejectProposal, RestoreProposal, SaveDraft, SendFeedback,
};
use armageddon_proto::local_api::{ProposalBrief, ProposalId, ProposalState, StateName};
use rusqlite::{TransactionBehavior, params};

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

/// The states `restore` brings back to pending (*Restore*, *Show anyway*).
const RESTORABLE: [StateName; 4] = [
    StateName::Deferred,
    StateName::Hidden,
    StateName::Rejected,
    StateName::Dismissed,
];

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
    /// proposal's workstream if it has one. It comes back pending at that time, when the watch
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
            true,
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
        self.dispose(
            &params.id,
            &DECLINABLE,
            ForSuggestion::Refused,
            to,
            true,
            now,
        )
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
        self.dispose(
            &params.id,
            &DECLINABLE,
            ForSuggestion::Allowed,
            to,
            true,
            now,
        )
    }

    /// `proposals.restore`: deferred, hidden, rejected or dismissed back to pending. It adds no
    /// Activity row: the disposition's item shows the state as it now is.
    pub fn restore(
        &mut self,
        params: &RestoreProposal,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        // One whose target changed while it was away comes back stale (`stale`).
        self.dispose_with(
            &params.id,
            &RESTORABLE,
            ForSuggestion::Allowed,
            ProposalState::Pending,
            false,
            now,
            |tx, row| {
                if let Some(stale) = super::stale::changed(tx, row)? {
                    set_state(tx, &row.id, &stale, now)?;
                }
                Ok(())
            },
        )
    }

    /// `proposals.feedback`: kept for M9, which turns it into rules.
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
        tx.commit()?;
        Ok(())
    }

    /// Moves `id` from one of `from` to `to`, with a disposition's Activity row if `activity`.
    /// A draft stays: restoring brings the card back with it.
    fn dispose(
        &mut self,
        id: &ProposalId,
        from: &[StateName],
        suggestion: ForSuggestion,
        to: ProposalState,
        activity: bool,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        self.dispose_with(id, from, suggestion, to, activity, now, |_, _| Ok(()))
    }

    /// [`Self::dispose`], then `then` in the same transaction, before the answer.
    #[allow(clippy::too_many_arguments)]
    fn dispose_with(
        &mut self,
        id: &ProposalId,
        from: &[StateName],
        suggestion: ForSuggestion,
        to: ProposalState,
        activity: bool,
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
        if activity {
            add_activity(&tx, &row, Happened::Disposition, now)?;
        }
        then(&tx, &row)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(brief)
    }
}
