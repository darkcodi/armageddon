//! The daemon's side of a prompt: its Inbox card and session bar, and the rules it keeps.
//! The daemon implements [`PermissionHost`] later. [`ScriptedHost`] answers from a script,
//! for tests and the probe.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use armageddon_proto::local_api::ids::WorkstreamId;
use serde::{Deserialize, Serialize};

use super::driver::WeakPermissions;
use super::{Choice, PreAllowed, Prompt, PromptId, Rule};
use crate::model::{PermissionAnswer, Role};
use crate::runtime::BoxFuture;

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

/// The daemon's side of permission prompts.
pub trait PermissionHost: Send + Sync {
    /// Shows the prompt: its Inbox card and its session bar. The person's answer comes
    /// back through [`Permissions::decide`](super::Permissions::decide).
    fn show(&self, prompt: &Prompt);
    /// The prompt ended without the person's answer: its card and bar go.
    fn withdraw(&self, id: &PromptId, why: Ended);
    /// A request was answered, by whatever answered it.
    fn record(&self, id: &PromptId, outcome: &Outcome);
    /// The person's rules for this workstream's runs of this role. They last until the
    /// workstream is done or the person removes them: the host deletes them then.
    fn rules(
        &self,
        workstream: &WorkstreamId,
        role: Role,
    ) -> BoxFuture<'_, Result<Vec<Rule>, HostError>>;
    /// Keeps a rule the person made.
    fn save_rule(&self, rule: Rule) -> BoxFuture<'_, Result<(), HostError>>;
    /// The investigator's pre-allowed requests, as the person has set them.
    fn pre_allowed(&self) -> BoxFuture<'_, PreAllowed>;
}

/// What a [`ScriptedHost`] was told, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    Shown(Box<Prompt>),
    Withdrawn(PromptId, Ended),
    Recorded(PromptId, Outcome),
    Saved(Rule),
}

#[derive(Default)]
struct State {
    answers: HashMap<String, Choice>,
    rules: Vec<Rule>,
    pre: PreAllowed,
    fail_saves: bool,
    fail_loads: bool,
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

    /// Saving a rule fails from now on.
    pub fn fail_saves(&self) {
        self.lock().fail_saves = true;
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

    /// The rules saved through this host.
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
    fn show(&self, prompt: &Prompt) {
        let (choice, permissions) = {
            let mut s = self.lock();
            s.log.push(HostEvent::Shown(Box::new(prompt.clone())));
            (
                s.answers.get(&prompt.tool.text).cloned(),
                s.permissions.as_ref().and_then(WeakPermissions::upgrade),
            )
        };
        if let (Some(c), Some(p)) = (choice, permissions) {
            let _ = p.decide(&prompt.id, c);
        }
    }

    fn withdraw(&self, id: &PromptId, why: Ended) {
        self.lock().log.push(HostEvent::Withdrawn(id.clone(), why));
    }

    fn record(&self, id: &PromptId, outcome: &Outcome) {
        self.lock()
            .log
            .push(HostEvent::Recorded(id.clone(), outcome.clone()));
    }

    fn rules(
        &self,
        workstream: &WorkstreamId,
        role: Role,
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

    fn save_rule(&self, rule: Rule) -> BoxFuture<'_, Result<(), HostError>> {
        let mut s = self.lock();
        let r = if s.fail_saves {
            Err(HostError("the store is read-only".into()))
        } else {
            s.log.push(HostEvent::Saved(rule.clone()));
            s.rules.push(rule);
            Ok(())
        };
        Box::pin(async move { r })
    }

    fn pre_allowed(&self) -> BoxFuture<'_, PreAllowed> {
        let pre = self.lock().pre.clone();
        Box::pin(async move { pre })
    }
}
