//! `proposals.answer_unknown`: your answer to *Did it post?*

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::proposals::AnswerUnknown;
use armageddon_proto::local_api::{ProposalBrief, ProposalState};
use rusqlite::TransactionBehavior;

use super::{finish, load};
use crate::effects::Executed;
use crate::store::proposals::{CallError, answer, conflict, load_or_not_found, suggestion_refused};
use crate::store::{Store, StoreError};

impl Store {
    /// Yes is `sent`, No is `failed`, each `confirmed: you`. Only an `unknown` card takes it: if
    /// the bridge settled it first, it is `conflict` with the state it learned. A suggestion is
    /// `invalid_params` at `id`. The bridge's word, if it comes later, still wins.
    pub fn answer_unknown(
        &mut self,
        params: &AnswerUnknown,
        now: jiff::Timestamp,
    ) -> Result<(ProposalBrief, Executed), CallError> {
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        if row.is_suggestion() {
            return Err(suggestion_refused("id"));
        }
        let ProposalState::Unknown { approval, .. } = &row.state else {
            return Err(conflict(vec![row.conflict()]));
        };
        let mut a = load(&tx, &approval.idempotency_key)?
            .ok_or_else(|| StoreError::decode("proposal", "an unknown card without its action"))?;
        a.answered = Some((params.posted, now));
        let mut out = Executed::default();
        finish(&tx, &a, now, &mut out)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok((brief, out))
    }
}
