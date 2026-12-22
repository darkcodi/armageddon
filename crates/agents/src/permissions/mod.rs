//! What happens when an agent asks for a tool it isn't pre-allowed (`can_use_tool`, plan
//! §3.5).
//!
//! A request goes, in order, to:
//! 1. the daemon's own answers ([`builtin`]): a tool outside the role is denied, and the
//!    investigator's pre-allowed searches are allowed;
//! 2. the person's rules ([`Rules`]), made only by "Always allow in this workstream";
//! 3. the person, through the [`PermissionHost`]: an Inbox card and a bar under the session,
//!    answered with a [`Choice`] through [`Permissions::decide`].
//!
//! - A permission allows one tool call. It never approves an action (I1, I6), and no answer
//!   can carry `updatedPermissions`.
//! - The hook's judge runs again on every allow, a rule's and the person's alike, so nothing
//!   here loosens the coder's fence.
//! - A prompt nobody answers waits until the daemon's bound, then is denied with our words.
//!   A prompt Claude Code withdraws, or one whose run ends, loses its card, and a late
//!   answer to it is refused, never sent.

pub mod builtin;
mod driver;
pub mod facts;
pub mod host;
pub mod rule;

use std::fmt;
use std::path::PathBuf;

use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::local_api::tools::ToolPolicy;
use serde::{Deserialize, Serialize};

use crate::model::{AgentKind, SessionId, SubagentCapability};
use crate::roles::EffectiveTools;

pub use builtin::PreAllowed;
pub use driver::WeakPermissions;
pub use driver::{DecideError, NOT_SHOWN, PermissionConfig, Permissions};
pub use facts::{Cut, Facts, Prompt};
pub use host::{By, Ended, Expiry, HostError, HostEvent, Outcome, PermissionHost, ScriptedHost};
pub use rule::{Matcher, NoRule, Prefix, Rule, Rules};

pub use crate::model::RequestId;

/// The most the person may write in "Deny and explain", in characters.
pub const MAX_EXPLANATION: usize = 2_000;
/// What the model is told when the person denies a call.
pub const DENIED: &str = "The person didn't allow this call.";
/// What comes before the person's own words when they deny a call and explain.
pub const DENIED_WROTE: &str = "The person didn't allow this call, and wrote: ";
/// What the model is told when nobody answered in time.
pub const EXPIRED: &str = "No answer came in time.";

/// The person's four choices on a card or a bar (plan §4 M6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "choice", rename_all = "snake_case")]
pub enum Choice {
    AllowOnce,
    /// Allows this call, and makes the prompt's rule: only offered when it has one.
    AlwaysAllow,
    Deny,
    DenyAndExplain {
        words: Explanation,
    },
}

/// The person's words for "Deny and explain": 1 to 2,000 characters, kept exactly as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Explanation(String);

/// Why the words for "Deny and explain" were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExplanationError {
    #[error("write a few words for the agent")]
    Empty,
    #[error("at most {MAX_EXPLANATION} characters; this is {0}")]
    TooLong(usize),
}

impl Explanation {
    pub fn new(words: impl Into<String>) -> Result<Self, ExplanationError> {
        let words = words.into();
        if words.trim().is_empty() {
            return Err(ExplanationError::Empty);
        }
        let n = words.chars().count();
        if n > MAX_EXPLANATION {
            return Err(ExplanationError::TooLong(n));
        }
        Ok(Self(words))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Explanation {
    type Error = ExplanationError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<Explanation> for String {
    fn from(e: Explanation) -> String {
        e.0
    }
}

/// One prompt: Claude Code's request id is unique only within its session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PromptId {
    pub session: SessionId,
    pub request: RequestId,
}

impl fmt::Display for PromptId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.session, self.request)
    }
}

/// What the daemon knows of a run: whose rules apply to it, and its sandbox fence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFacts {
    pub session: SessionId,
    pub kind: AgentKind,
    pub capability: SubagentCapability,
    /// `None`: a loose run, in no workstream. Its prompts offer no "Always allow", since
    /// a rule is a workstream's, and no rule answers it.
    pub workstream: Option<WorkstreamId>,
    /// Granted local write folders for a `WriteFolders` subagent.
    pub write_dirs: Vec<PathBuf>,
    /// Hard credential denylist enforced on every tool class.
    pub deny_read: Vec<PathBuf>,
    /// The daemon's API socket: the hook's `--api-socket`.
    pub api_socket: Option<PathBuf>,
    /// Effective global + workstream tool & MCP policy for this run.
    pub tool_policy: ToolPolicy,
    /// Enabled user-level MCP server names present in `~/.claude.json` for this run.
    pub active_mcps: Vec<String>,
}

impl RunFacts {
    pub fn effective_tools(&self) -> EffectiveTools {
        EffectiveTools::resolve(
            self.kind,
            self.capability,
            &self.tool_policy,
            &self.active_mcps,
        )
    }
}
