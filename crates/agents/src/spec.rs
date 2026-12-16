//! What a caller says about a session or a call. The daemon fills these in; the runtimes
//! turn them into processes.

use std::path::PathBuf;
use std::time::Duration;

use crate::model::{Role, SessionId};
use crate::roles::{RoleKind, RoleSpec};

/// A run's budget in US dollars: positive and finite (`--max-budget-usd`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Budget(f64);

impl Budget {
    pub fn usd(usd: f64) -> Result<Self, SpecError> {
        if usd.is_finite() && usd > 0.0 {
            Ok(Self(usd))
        } else {
            Err(SpecError::Budget(usd))
        }
    }

    /// A budget written in the code. Used in a `const`, it is checked when compiled.
    pub const fn fixed(usd: f64) -> Self {
        assert!(
            usd.is_finite() && usd > 0.0,
            "a budget is dollars, more than 0"
        );
        Self(usd)
    }

    pub fn as_usd(self) -> f64 {
        self.0
    }

    /// The flag's value, in the shortest form that reads back as the same number.
    pub fn arg(self) -> String {
        format!("{}", self.0)
    }
}

/// How Claude Code starts `armctl mcp` (stdio): `armctl mcp --socket PATH`, with the run's
/// endpoint secret in `env` ([`crate::mcp::endpoint`]). The secret is kept in memory and
/// never written to a file. Every part of this ends up on `claude`'s command line, which
/// a local process can read outside a pid namespace, so the secret is the endpoint's
/// weakest fence and never its only one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub command: String,
    pub args: Vec<String>,
    /// The server's own environment, given to it on top of `claude`'s (which has every
    /// `ARMAGEDDON_*` removed).
    pub env: Vec<(String, String)>,
}

/// The `armctl hook` PreToolUse fence: a program and its arguments, quoted for the shell
/// Claude Code runs it with. Nothing secret goes in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookCommand {
    pub argv: Vec<String>,
}

/// A session to start or resume.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSpec {
    pub role: Role,
    pub id: SessionId,
    /// The folder it runs in, which the daemon has made (an empty folder or a worktree).
    pub cwd: PathBuf,
    /// The model, when the person's settings name one; the role's default otherwise.
    pub model: Option<String>,
    /// The role's prompt, appended to Claude Code's own (`--append-system-prompt`).
    pub prompt: Option<String>,
    /// The most it may spend (`--max-budget-usd`), when one is set. None by default: no
    /// budget stops a run (the person's choice, 16 Dec).
    pub budget: Option<Budget>,
    pub mcp: McpServer,
    pub hook: Option<HookCommand>,
}

impl SessionSpec {
    pub fn role_spec(&self) -> RoleSpec {
        RoleSpec::of(self.role)
    }

    pub fn model(&self) -> &str {
        self.model
            .as_deref()
            .unwrap_or(self.role_spec().default_model)
    }

    /// Whether the spec is one a session can run from.
    pub fn check(&self) -> Result<(), SpecError> {
        let role = self.role_spec();
        if role.kind != RoleKind::Session {
            return Err(SpecError::NotASession(self.role));
        }
        // Every session role has the hook: it refuses a tool the role lacks, and fences the
        // coder to its worktree.
        if self.hook.as_ref().is_none_or(|h| h.argv.is_empty()) {
            return Err(SpecError::HookRequired(self.role));
        }
        if self.mcp.command.is_empty() {
            return Err(SpecError::NoMcpServer);
        }
        Ok(())
    }
}

/// One structured call (triage or summarize).
#[derive(Debug, Clone, PartialEq)]
pub struct InferenceRequest {
    pub role: Role,
    /// An empty folder of the daemon's.
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// The role's prompt, in place of Claude Code's own (`--system-prompt`).
    pub system_prompt: String,
    /// What to work on; it goes on stdin.
    pub prompt: String,
    /// The most it may spend, when one is set (as [`SessionSpec::budget`]).
    pub budget: Option<Budget>,
    /// How long the call may take before it is ended.
    pub timeout: Duration,
}

impl InferenceRequest {
    pub fn model(&self) -> &str {
        self.model
            .as_deref()
            .unwrap_or(RoleSpec::of(self.role).default_model)
    }

    pub fn check(&self) -> Result<(), SpecError> {
        if RoleSpec::of(self.role).kind != RoleKind::Inference {
            return Err(SpecError::NotInference(self.role));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SpecError {
    #[error("a budget must be a positive number of dollars, not {0}")]
    Budget(f64),
    #[error("{0:?} doesn't run as a session")]
    NotASession(Role),
    #[error("{0:?} doesn't run as a single call")]
    NotInference(Role),
    #[error("{0:?} must run with the armctl hook")]
    HookRequired(Role),
    #[error("no MCP server command")]
    NoMcpServer,
    /// A JSON argument with no canonical form: an integer outside ±2⁵³ in a schema.
    #[error("a JSON argument to claude has no canonical form: {0}")]
    NotCanonical(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_must_be_positive_and_finite() {
        assert_eq!(Budget::usd(0.5).unwrap().arg(), "0.5");
        assert_eq!(Budget::usd(2.0).unwrap().arg(), "2");
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(Budget::usd(bad).is_err(), "{bad}");
        }
    }
}
