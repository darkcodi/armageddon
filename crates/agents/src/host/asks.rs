//! A run's permission prompts, kept in the store by its session's task.
//!
//! Each run has a [`Permissions`] of its own, whose host is a [`RunPermissionHost`]: every
//! call it makes is a [`RunAsk`] to the session's task, the only writer of its record, which
//! answers once the store has. The driver awaits `show` before it passes the next event on,
//! so the task reads these in every state of the run, even while it stops: a driver waiting
//! on a task that no longer reads would never end.
//!
//! The store decides how each prompt ends, and Claude Code is told only what it holds:
//! - an answer is sent only once the store took it (`answer_ask`, then `decide`);
//! - at the bound, the store's expiry decides between an answer it took first and the
//!   expiry, and one it can't record is tried again while the prompt still waits;
//! - a prompt that can't be kept is never shown, and is denied at once.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{
    Answer, AskBrief, AskRow, AskState, PermissionChoice,
};
use armageddon_proto::local_api::ids::{AskId, WorkstreamId};
use tokio::sync::{mpsc, oneshot};

use super::store::{HostStore, SessionRecord, StoreError};
use crate::mcp::catalogue::{AskUser, BridgeRequest};
use crate::mcp::host::ToolResult;
use crate::mcp::{CallKey, Done};
use crate::model::Role;
use crate::permissions::{
    Choice, Ended, Expiry, Explanation, HostError as PermissionError, Outcome, PermissionHost,
    PreAllowed, Prompt, PromptId, RequestId, Rule,
};
use crate::runtime::BoxFuture;

/// How long a store write a run needs waits before it is tried again: `first`, doubling to
/// `most`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    pub first: Duration,
    pub most: Duration,
}

impl Default for Backoff {
    /// 5 s, doubling to 60 s.
    fn default() -> Self {
        Self {
            first: Duration::from_secs(5),
            most: Duration::from_secs(60),
        }
    }
}

impl Backoff {
    /// The wait after `wait`.
    pub fn next(&self, wait: Duration) -> Duration {
        (wait * 2).min(self.most)
    }
}

/// What the run's driver asks of its session's task.
pub(super) enum RunAsk {
    /// Keep the prompt as an ask, the session needing you: answered once it is kept.
    Show(Box<Prompt>, oneshot::Sender<Result<(), String>>),
    /// One of the person's rules allowed the call: kept answered.
    ByRule(Box<Prompt>, oneshot::Sender<()>),
    /// Claude Code withdrew the request, or the run ended.
    Withdraw(PromptId, Ended),
    /// The prompt's bound passed: what the store holds of it.
    Expire(PromptId, oneshot::Sender<Expiry>),
    /// A store call that failed is due again.
    Retry,
    /// The agent's `ask_user`: answered once the store keeps it as the session's question.
    Question(Box<AskUser>, CallKey, oneshot::Sender<ToolResult<Done>>),
    /// The agent's `bridge_request`: its wait kept, then the daemon asked, never waited on
    /// by the task.
    Bridge(
        Box<BridgeRequest>,
        CallKey,
        oneshot::Sender<ToolResult<Done>>,
    ),
    /// What the daemon answered of a `bridge_request` whose wait is `key` (made by this
    /// call, or by the same call before): the agent's answer, sent once a wait this call
    /// made, for a request the daemon couldn't make, is out of the record.
    Sent {
        key: String,
        made: bool,
        sent: ToolResult<Done>,
        reply: oneshot::Sender<ToolResult<Done>>,
    },
}

/// The run's side of [`PermissionHost`]: each call goes to the session's task.
pub(super) struct RunPermissionHost {
    pub tx: mpsc::UnboundedSender<RunAsk>,
    pub store: Arc<dyn HostStore>,
    pub pre_allowed: Arc<dyn Fn() -> PreAllowed + Send + Sync>,
}

impl PermissionHost for RunPermissionHost {
    fn show(&self, prompt: &Prompt) -> BoxFuture<'_, Result<(), PermissionError>> {
        let (tx, rx) = oneshot::channel();
        let sent = self.tx.send(RunAsk::Show(Box::new(prompt.clone()), tx));
        Box::pin(async move {
            sent.map_err(|_| PermissionError("the run has ended".into()))?;
            match rx.await {
                Ok(r) => r.map_err(PermissionError),
                Err(_) => Err(PermissionError("the run has ended".into())),
            }
        })
    }

    fn by_rule(&self, prompt: &Prompt) -> BoxFuture<'_, ()> {
        let (tx, rx) = oneshot::channel();
        let sent = self.tx.send(RunAsk::ByRule(Box::new(prompt.clone()), tx));
        Box::pin(async move {
            if sent.is_ok() {
                let _ = rx.await;
            }
        })
    }

    fn withdraw(&self, id: &PromptId, why: Ended) {
        let _ = self.tx.send(RunAsk::Withdraw(id.clone(), why));
    }

    fn expire(&self, id: &PromptId) -> BoxFuture<'_, Expiry> {
        let (tx, rx) = oneshot::channel();
        let sent = self.tx.send(RunAsk::Expire(id.clone(), tx));
        Box::pin(async move {
            match sent {
                // The run has ended, and its prompts with it.
                Err(_) => Expiry::Gone,
                Ok(()) => rx.await.unwrap_or(Expiry::Gone),
            }
        })
    }

    fn record(&self, id: &PromptId, outcome: &Outcome) {
        tracing::debug!(
            request = %id.request,
            by = ?outcome.by,
            sent = outcome.sent,
            "a permission request was answered"
        );
    }

    fn rules(
        &self,
        workstream: &WorkstreamId,
        role: Role,
    ) -> BoxFuture<'_, Result<Vec<Rule>, PermissionError>> {
        let got = self.store.agent_rules(workstream.clone(), role);
        Box::pin(async move {
            let kept = got.await.map_err(|e| PermissionError(e.to_string()))?;
            // A rule that can't be read answers nothing: the person is asked.
            Ok(kept
                .iter()
                .filter_map(|r| match serde_json::from_str::<Rule>(r) {
                    Ok(rule) => Some(rule),
                    Err(e) => {
                        tracing::warn!(error = %e, "a kept rule can't be read");
                        None
                    }
                })
                .collect())
        })
    }

    fn pre_allowed(&self) -> BoxFuture<'_, PreAllowed> {
        let pre = (self.pre_allowed)();
        Box::pin(async move { pre })
    }
}

/// An ask of the run that waits for the person, as its task holds it.
pub(super) struct Held {
    pub ask: AskId,
    pub prompt: PromptId,
    pub brief: AskBrief,
    /// When it came in the run, among its asks: the oldest is named first.
    pub order: u64,
    /// Claude Code withdrew it at this time, and the store hasn't taken that yet: it is
    /// tried again, and an answer meanwhile is refused as if it had.
    pub withdrawing: Option<armageddon_proto::time::Timestamp>,
}

/// The run's asks: those that wait, oldest first, and those the store answered that Claude
/// Code may no longer wait on.
#[derive(Default)]
pub(super) struct RunAsks {
    pub waiting: VecDeque<Held>,
    /// Answered in the store, with `decide` finding the request gone: the timer had taken
    /// it (its expiry then sends this), or Claude Code had withdrawn it (nothing is sent).
    pub unsent: Vec<(RequestId, AskId, Choice)>,
    /// The run's question, when it asked one: when it came among its asks.
    pub question: Option<u64>,
    next: u64,
}

impl RunAsks {
    /// The next ask's place in the run's order.
    pub fn next_order(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub fn by_prompt(&self, id: &PromptId) -> Option<usize> {
        self.waiting.iter().position(|h| &h.prompt == id)
    }

    pub fn by_ask(&self, id: &AskId) -> Option<usize> {
        self.waiting.iter().position(|h| &h.ask == id)
    }

    /// Those the store has ended, out.
    pub fn forget(&mut self, ended: &[AskRow]) {
        self.waiting
            .retain(|h| !ended.iter().any(|r| r.id == h.ask && !r.state.needs_you()));
    }

    /// The oldest ask that waits and that the person may still answer, but `but`.
    pub fn first_but(&self, but: &AskId) -> Option<&Held> {
        self.waiting
            .iter()
            .find(|h| &h.ask != but && h.withdrawing.is_none())
    }
}

/// The record after `ask` stops waiting: unchanged unless the session names it or holds it
/// as its question. Named, it needs you for the oldest other ask, a permission or the
/// question, or else works on its last open call.
pub(super) fn moved_off(rec: &SessionRecord, asks: &RunAsks, ask: &AskId) -> Option<SessionRecord> {
    let mut next = rec.clone();
    let was_question = next.question.as_ref().is_some_and(|q| &q.id == ask);
    if was_question {
        next.question = None;
    }
    match &rec.state {
        SessionState::NeedsYou { ask: named } if &named.id == ask => {
            // By when each came in the run: one asked before it (a restart's) comes first.
            let permission = asks.first_but(ask).map(|h| (h.order, h.brief.clone()));
            let question = next
                .question
                .as_ref()
                .map(|q| (asks.question.unwrap_or(0), q.brief()));
            let oldest = match (permission, question) {
                (Some(p), Some(q)) => Some(if q.0 < p.0 { q } else { p }),
                (p, q) => p.or(q),
            };
            next.state = match oldest {
                Some((_, brief)) => SessionState::NeedsYou {
                    ask: Box::new(brief),
                },
                None => SessionState::Working {
                    doing: rec.open_tools.last().map(|t| Box::new(t.call.clone())),
                },
            };
            Some(next)
        }
        _ => was_question.then_some(next),
    }
}

/// The person's choice as the driver takes it.
pub(super) fn choice(c: &PermissionChoice) -> Result<Choice, StoreError> {
    Ok(match c {
        PermissionChoice::AllowOnce => Choice::AllowOnce,
        PermissionChoice::AlwaysAllow => Choice::AlwaysAllow,
        PermissionChoice::Deny => Choice::Deny,
        PermissionChoice::DenyAndExplain { words } => Choice::DenyAndExplain {
            words: Explanation::new(words.clone())
                .map_err(|e| StoreError::Invalid(e.to_string()))?,
        },
    })
}

/// What the store's row says of an ask whose bound has passed.
pub(super) fn expiry_of(row: &AskRow) -> Expiry {
    match &row.state {
        AskState::Expired { .. } => Expiry::Expired,
        AskState::Answered {
            answer: Answer::Permission(c),
            ..
        } => choice(c).map_or(Expiry::Gone, Expiry::Answered),
        AskState::Withdrawn { .. } | AskState::Answered { .. } => Expiry::Gone,
        AskState::Waiting => Expiry::Failed,
    }
}

/// A store write that fails for a while: said once at error when it starts failing, and
/// once when it lands again.
pub(super) struct Episode {
    what: &'static str,
    failing: bool,
}

impl Episode {
    pub const fn new(what: &'static str) -> Self {
        Self {
            what,
            failing: false,
        }
    }

    pub fn failed(&mut self, e: &StoreError) {
        if !self.failing {
            self.failing = true;
            tracing::error!(error = %e, "{} failed, and is tried again", self.what);
        }
    }

    pub fn landed(&mut self) {
        if std::mem::take(&mut self.failing) {
            tracing::info!("{} landed again", self.what);
        }
    }
}

/// [`Episode`] for a write every run shares: a prompt kept so it can be shown.
pub(super) struct SharedEpisode {
    failing: AtomicBool,
}

impl SharedEpisode {
    pub const fn new() -> Self {
        Self {
            failing: AtomicBool::new(false),
        }
    }

    pub fn failed(&self, e: &StoreError) {
        if !self.failing.swap(true, Ordering::SeqCst) {
            tracing::error!(error = %e, "a permission request couldn't be kept, so it was denied");
        }
    }

    pub fn landed(&self) {
        if self.failing.swap(false, Ordering::SeqCst) {
            tracing::info!("permission requests are kept again");
        }
    }
}
