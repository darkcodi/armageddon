//! Settings → Rules and memory's writes. Each is one store job through
//! [`refusable`](Executor::refusable), so what it changes is carried and the cards are read
//! again in that job: the seam for a rule's change to hide or bring back cards, which core's
//! M9 items give an [`Executed`] to. Until then each carries an empty one.

use armageddon_core::effects::Executed;
use armageddon_proto::local_api::rules::{
    AddMemory, AddRule, EditMemory, EditRule, Memory, RemoveMemory, RemoveRule, Rule,
    SetRuleEnabled, UndoMemory, UndoRule,
};

use super::{Executor, ExecutorError};

/// Core's answer, with nothing yet to carry.
fn alone<T>(answer: T) -> (T, Executed) {
    (answer, Executed::default())
}

impl Executor {
    /// `rules.add`.
    pub async fn add_rule(&self, p: AddRule) -> Result<Rule, ExecutorError> {
        self.refusable(move |s, now| s.add_rule(&p, now).map(alone))
            .await
    }

    /// `rules.edit`.
    pub async fn edit_rule(&self, p: EditRule) -> Result<Rule, ExecutorError> {
        self.refusable(move |s, now| s.edit_rule(&p, now).map(alone))
            .await
    }

    /// `rules.set_enabled`.
    pub async fn set_rule_enabled(&self, p: SetRuleEnabled) -> Result<Rule, ExecutorError> {
        self.refusable(move |s, now| s.set_rule_enabled(&p, now).map(alone))
            .await
    }

    /// `rules.remove`.
    pub async fn remove_rule(&self, p: RemoveRule) -> Result<Rule, ExecutorError> {
        self.refusable(move |s, now| s.remove_rule(&p, now).map(alone))
            .await
    }

    /// `rules.undo`.
    pub async fn undo_rule(&self, p: UndoRule) -> Result<Rule, ExecutorError> {
        self.refusable(move |s, now| s.undo_rule(&p, now).map(alone))
            .await
    }

    /// `memories.add`.
    pub async fn add_memory(&self, p: AddMemory) -> Result<Memory, ExecutorError> {
        self.refusable(move |s, now| s.add_memory(&p, now).map(alone))
            .await
    }

    /// `memories.edit`.
    pub async fn edit_memory(&self, p: EditMemory) -> Result<Memory, ExecutorError> {
        self.refusable(move |s, now| s.edit_memory(&p, now).map(alone))
            .await
    }

    /// `memories.remove`.
    pub async fn remove_memory(&self, p: RemoveMemory) -> Result<Memory, ExecutorError> {
        self.refusable(move |s, now| s.remove_memory(&p, now).map(alone))
            .await
    }

    /// `memories.undo`.
    pub async fn undo_memory(&self, p: UndoMemory) -> Result<Memory, ExecutorError> {
        self.refusable(move |s, now| s.undo_memory(&p, now).map(alone))
            .await
    }
}
