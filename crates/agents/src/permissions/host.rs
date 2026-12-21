//! The daemon's side of a prompt: its Inbox card and session bar, and the rules it keeps.
//! The daemon implements [`PermissionHost`] later. [`ScriptedHost`] answers from a script,
//! for tests and the probe.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use armageddon_proto::local_api::ids::WorkstreamId;
use serde::{Deserialize, Serialize};

use super::driver::WeakPermissions;
use super::{Choice, PreAllowed, Prompt, PromptId, Rule};
use crate::model::{AgentKind, PermissionAnswer};
use crate::runtime::BoxFuture;

/// What the store holds of a prompt whose bound has passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expiry {
    /// It expired: denied with our words.
    Expired,
    /// The person's answer was taken first: it is sent.
    Answered(Choice),
    /// It was withdrawn: nothing is sent.
    Gone,
    /// The store couldn't say: nothing is decided, and the expiry is tried again.
    Failed,
}

/// Why a prompt's card goes without the person's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// Claude Code withdrew it: the turn ended, or was interrupted.
    Cancelled,
    /// Nobody answered within the daemon's bound: it was denied with our words.
    Expired,
    /// The run ended while it waited: nothing was sent.
    RunEnded,
}

/// What answered a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// The daemon itself: a tool outside the role, or a pre-allowed search.
    Builtin,
    /// The hook's judge refused what was about to be allowed.
    Fence,
    /// One of the person's rules.
    Rule,
    /// The person.
    Person,
    /// Nobody, in time.
    Expiry,
}

/// How a request was answered, for the session's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub by: By,
    pub answer: PermissionAnswer,
    /// "Always allow": whether the rule was saved, or why not. The call is allowed either way.
    pub rule: Option<Result<(), String>>,
    /// Whether the session took the answer (it may have ended meanwhile).
    pub sent: bool,
}

/// The host couldn't load or save.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HostError(pub String);

/// The daemon's side of permission prompts. Its store decides how each prompt ends: the
/// driver sends Claude Code only what the store holds.
pub trait PermissionHost: Send + Sync {
    /// Shows the prompt: its Inbox card and its session bar, kept before this answers. The
    /// person's answer comes back through [`Permissions::decide`](super::Permissions::decide),
    /// once the store has taken it. A prompt that can't be shown is denied at once.
    fn show(&self, prompt: &Prompt) -> BoxFuture<'_, Result<(), HostError>>;
    /// One of the person's rules allowed the request: kept as answered by it, never shown.
    fn by_rule(&self, prompt: &Prompt) -> BoxFuture<'_, ()>;
    /// The prompt ended without the person's answer (Claude Code withdrew it, or its run
    /// ended): its card and bar go. Never for an expiry: [`expire`](Self::expire) is.
    fn withdraw(&self, id: &PromptId, why: Ended);
    /// The prompt's bound passed: the store decides between the person's answer, if it took
    /// one first, and an expiry.
    fn expire(&self, id: &PromptId) -> BoxFuture<'_, Expiry>;
    /// A request was answered, by whatever answered it.
    fn record(&self, id: &PromptId, outcome: &Outcome);
    /// The person's rules for this workstream's runs of this role. They last until the
    /// workstream is done or the person removes them: the host deletes them then.
    fn rules(
        &self,
        workstream: &WorkstreamId,
        role: AgentKind,
    ) -> BoxFuture<'_, Result<Vec<Rule>, HostError>>;
    /// The investigator's pre-allowed requests, as the person has set them.
    fn pre_allowed(&self) -> BoxFuture<'_, PreAllowed>;
}

/// What a [`ScriptedHost`] was told, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    Shown(Box<Prompt>),
    ByRule(PromptId),
    Withdrawn(PromptId, Ended),
    Recorded(PromptId, Outcome),
    Saved(Rule),
}

#[derive(Default)]
struct State {
    answers: HashMap<String, Choice>,
    rules: Vec<Rule>,
    pre: PreAllowed,
    fail_shows: bool,
    fail_loads: bool,
    /// What the next expiries find, in order; then each expires.
    expiries: std::collections::VecDeque<Expiry>,
    /// The prompts shown, for an "Always allow" to make its rule.
    prompts: HashMap<PromptId, Prompt>,
    permissions: Option<WeakPermissions>,
    log: Vec<HostEvent>,
}

/// A host that answers each prompt for a tool from its script, at once, and records what it
/// is told. A tool with no answer waits until the test decides, or the prompt ends.
#[derive(Clone, Default)]
pub struct ScriptedHost(Arc<Mutex<State>>);

impl std::fmt::Debug for ScriptedHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedHost").finish_non_exhaustive()
    }
}

impl ScriptedHost {
    pub fn new(pre: PreAllowed) -> Self {
        let h = Self::default();
        h.lock().pre = pre;
        h
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers every prompt for `tool` with `choice`.
    pub fn answer(&self, tool: impl Into<String>, choice: Choice) {
        self.lock().answers.insert(tool.into(), choice);
    }

    /// A rule the person made earlier.
    pub fn add_rule(&self, rule: Rule) {
        self.lock().rules.push(rule);
    }

    /// Showing a prompt fails from now on.
    pub fn fail_shows(&self) {
        self.lock().fail_shows = true;
    }

    /// The next expiries find these, in order, before each finds the prompt expired.
    pub fn expiries(&self, e: impl IntoIterator<Item = Expiry>) {
        self.lock().expiries.extend(e);
    }

    /// The person's answer, as the daemon gives it: "Always allow" makes the prompt's rule
    /// first, as the store does with the answer, then the driver sends it.
    pub fn decide(&self, id: &PromptId, choice: Choice) -> Result<(), super::DecideError> {
        let permissions = {
            let mut s = self.lock();
            if choice == Choice::AlwaysAllow
                && let Some(rule) = s.prompts.get(id).and_then(|p| p.rule.clone())
            {
                s.log.push(HostEvent::Saved(rule.clone()));
                s.rules.push(rule);
            }
            s.permissions.as_ref().and_then(WeakPermissions::upgrade)
        };
        match permissions {
            Some(p) => p.decide(id, choice),
            None => Err(super::DecideError::NotWaiting(id.clone())),
        }
    }

    /// Whether reading the rules fails, from now on.
    pub fn fail_loads(&self, fail: bool) {
        self.lock().fail_loads = fail;
    }

    /// The person removes every rule.
    pub fn remove_rules(&self) {
        self.lock().rules.clear();
    }

    /// The permissions whose prompts this host answers.
    pub fn attach(&self, p: &super::Permissions) {
        self.lock().permissions = Some(p.downgrade());
    }

    pub fn events(&self) -> Vec<HostEvent> {
        self.lock().log.clone()
    }

    pub fn shown(&self) -> Vec<Prompt> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                HostEvent::Shown(p) => Some(*p),
                _ => None,
            })
            .collect()
    }

    pub fn withdrawn(&self) -> Vec<(PromptId, Ended)> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                HostEvent::Withdrawn(id, why) => Some((id, why)),
                _ => None,
            })
            .collect()
    }

    pub fn recorded(&self) -> Vec<(PromptId, Outcome)> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                HostEvent::Recorded(id, o) => Some((id, o)),
                _ => None,
            })
            .collect()
    }

    /// The rules "Always allow" made through this host.
    pub fn saved(&self) -> Vec<Rule> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                HostEvent::Saved(r) => Some(r),
                _ => None,
            })
            .collect()
    }
}

impl PermissionHost for ScriptedHost {
    fn show(&self, prompt: &Prompt) -> BoxFuture<'_, Result<(), HostError>> {
        let shown = {
            let mut s = self.lock();
            if s.fail_shows {
                Err(HostError("the store can't keep it".into()))
            } else {
                s.log.push(HostEvent::Shown(Box::new(prompt.clone())));
                s.prompts.insert(prompt.id.clone(), prompt.clone());
                Ok(s.answers.get(&prompt.tool.text).cloned())
            }
        };
        let id = prompt.id.clone();
        Box::pin(async move {
            // Decided once shown, as a person who answers at once.
            if let Some(c) = shown? {
                let _ = self.decide(&id, c);
            }
            Ok(())
        })
    }

    fn by_rule(&self, prompt: &Prompt) -> BoxFuture<'_, ()> {
        self.lock().log.push(HostEvent::ByRule(prompt.id.clone()));
        Box::pin(async {})
    }

    fn withdraw(&self, id: &PromptId, why: Ended) {
        self.lock().log.push(HostEvent::Withdrawn(id.clone(), why));
    }

    fn expire(&self, id: &PromptId) -> BoxFuture<'_, Expiry> {
        let e = {
            let mut s = self.lock();
            let e = s.expiries.pop_front().unwrap_or(Expiry::Expired);
            if e == Expiry::Expired {
                s.log.push(HostEvent::Withdrawn(id.clone(), Ended::Expired));
            }
            e
        };
        Box::pin(async move { e })
    }

    fn record(&self, id: &PromptId, outcome: &Outcome) {
        self.lock()
            .log
            .push(HostEvent::Recorded(id.clone(), outcome.clone()));
    }

    fn rules(
        &self,
        workstream: &WorkstreamId,
        role: AgentKind,
    ) -> BoxFuture<'_, Result<Vec<Rule>, HostError>> {
        let s = self.lock();
        let rules = if s.fail_loads {
            Err(HostError("the store can't be read".into()))
        } else {
            Ok(s.rules
                .iter()
                .filter(|r| r.workstream() == workstream && r.role() == role)
                .cloned()
                .collect())
        };
        Box::pin(async move { rules })
    }

    fn pre_allowed(&self) -> BoxFuture<'_, PreAllowed> {
        let pre = self.lock().pre.clone();
        Box::pin(async move { pre })
    }
}
