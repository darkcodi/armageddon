//! What a caller says about a session or a call. The daemon fills these in; the runtimes
//! turn them into processes.

use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::model::{Role, SessionId};
use crate::roles::{RoleKind, RoleSpec};
use armageddon_proto::local_api::ids::LiveId;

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
/// endpoint secret in `env` ([`crate::mcp::endpoint`]). It goes to `claude` in an
/// [`McpConfigFile`], never on its command line: any local process can read a command line
/// (`/proc/PID/cmdline`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub command: String,
    pub args: Vec<String>,
    /// The server's own environment, given to it on top of `claude`'s (which has every
    /// `ARMAGEDDON_*` removed).
    pub env: Vec<(String, String)>,
}

/// The `--mcp-config` file: our server alone ([`crate::claude::argv::mcp_config`]), 0600 in a
/// fresh 0700 folder of its own. Dropped, or [`remove`](Self::remove)d, the file and its folder
/// go: the run's endpoint removes it once `armctl mcp` connects, or at its deadline, so the
/// secret lies on disk only while claude starts.
#[derive(Debug)]
pub struct McpConfigFile {
    dir: PathBuf,
    path: PathBuf,
    cleanup: bool,
}

impl McpConfigFile {
    /// Writes `server`'s config in a new folder `<random hex>` in `parent`, which must exist.
    pub fn write(parent: &Path, server: &McpServer) -> io::Result<Self> {
        let json = crate::claude::argv::canonical(&crate::claude::argv::mcp_config(server))
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
        let name: String = b.iter().map(|x| format!("{x:02x}")).collect();
        Self::private(parent.join(name), "mcp.json", &json)
    }

    fn private(dir: PathBuf, filename: &str, json: &str) -> io::Result<Self> {
        // `create`, not `recursive`: a folder that is there already is refused.
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let made = Self {
            path: dir.join(filename),
            dir,
            cleanup: true,
        };
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&made.path)?;
        f.write_all(json.as_bytes())?;
        Ok(made)
    }

    /// A separate file for the driver to keep after the endpoint accepts MCP.
    pub(crate) fn settings(json: &str) -> io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("arm-{}", uuid::Uuid::now_v7()));
        if !dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::private(dir, "settings.json", json)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the file and its folder now.
    pub fn remove(&mut self) {
        if self.cleanup {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_dir(&self.dir);
            self.cleanup = false;
        }
    }
}

/// Claude can reread the hooks after connecting. Put them in a separate
/// private directory so removal of the endpoint's secret cannot remove them.
pub(crate) struct LiveSettings(McpConfigFile);

impl LiveSettings {
    // Both ids are fixed-format and unique to this conversation and
    // handover. Reconstruct the name across a daemon restart without
    // trusting a stored path or needing to start a fresh endpoint.
    fn dir(claude: &SessionId, live: &LiveId) -> PathBuf {
        std::env::temp_dir().join(format!("arm-{claude}-{live}"))
    }

    pub(crate) fn write(claude: &SessionId, live: &LiveId, json: &str) -> io::Result<Self> {
        let dir = Self::dir(claude, live);
        if !dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        McpConfigFile::private(dir, "settings.json", json).map(Self)
    }

    pub(crate) fn path(&self) -> &Path {
        self.0.path()
    }

    /// An accepted offer outlives the daemon. Hand-back now owns cleanup.
    pub(crate) fn accepted(&mut self) {
        self.0.cleanup = false;
    }

    pub(crate) fn finish(claude: &SessionId, live: &LiveId) {
        let dir = Self::dir(claude, live);
        if dir.is_absolute() && dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = fs::remove_file(dir.join("settings.json"));
            let _ = fs::remove_dir(dir);
        }
    }
}

impl Drop for McpConfigFile {
    fn drop(&mut self) {
        self.remove();
    }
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
    /// The `--mcp-config` file ([`McpConfigFile`]): an absolute path.
    pub mcp_config: PathBuf,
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
        // Passed to claude as text: a path that isn't UTF-8 would become another path.
        if !self.mcp_config.is_absolute() || self.mcp_config.to_str().is_none() {
            return Err(SpecError::McpConfig(
                self.mcp_config.to_string_lossy().into_owned(),
            ));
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
    #[error("the MCP config {0:?} isn't an absolute path in UTF-8")]
    McpConfig(String),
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
