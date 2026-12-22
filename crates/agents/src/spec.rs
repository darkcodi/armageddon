//! What a caller says about a session or a call. The daemon fills these in; the runtimes
//! turn them into processes.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

use armageddon_proto::local_api::ids::LiveId;
use armageddon_proto::local_api::tools::ToolPolicy;
use serde_json::Value;

use crate::model::{AgentKind, SessionId, SubagentCapability};
use crate::roles::{EffectiveTools, RoleKind, RoleSpec};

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
/// [`McpConfigFile`], never on its command line.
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
/// go.
#[derive(Debug)]
pub struct McpConfigFile {
    dir: PathBuf,
    path: PathBuf,
    cleanup: bool,
}

impl McpConfigFile {
    /// Writes `server`'s config in a new folder `<random hex>` in `parent`, which must exist.
    pub fn write(parent: &Path, server: &McpServer) -> io::Result<Self> {
        Self::write_with_extra(parent, server, &BTreeMap::new())
    }

    /// Writes `server`'s config together with any enabled user-level MCP servers in `extra`.
    pub fn write_with_extra(
        parent: &Path,
        server: &McpServer,
        extra: &BTreeMap<String, Value>,
    ) -> io::Result<Self> {
        let json = crate::claude::argv::canonical(&crate::claude::argv::mcp_config_with_extra(
            server, extra,
        ))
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

    fn private_readonly(dir: PathBuf, filename: &str, json: &str) -> io::Result<Self> {
        let made = Self::private(dir, filename, json)?;
        fs::set_permissions(&made.path, fs::Permissions::from_mode(0o400))?;
        fs::set_permissions(&made.dir, fs::Permissions::from_mode(0o500))?;
        Ok(made)
    }

    fn checked_base(parent: Option<&Path>) -> io::Result<PathBuf> {
        match parent {
            Some(base) => {
                if !base.is_absolute() {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                match fs::DirBuilder::new().mode(0o700).create(base) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                let m = fs::symlink_metadata(base)?;
                if !m.is_dir() || m.uid() != euid() || m.mode() & 0o077 != 0 {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                Ok(base.to_path_buf())
            }
            None => Ok(std::env::temp_dir()),
        }
    }

    /// A separate read-only settings file (`0400` in a `0500` folder) for the driver to keep
    /// after the endpoint accepts MCP. When `parent` is `Some`, it is created under that private
    /// directory (owned by us, `0700`); otherwise under `std::env::temp_dir()`.
    pub(crate) fn settings_in(parent: Option<&Path>, json: &str) -> io::Result<Self> {
        let base = Self::checked_base(parent)?;
        let dir = base.join(format!("arm-{}", uuid::Uuid::now_v7()));
        if !dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::private_readonly(dir, "settings.json", json)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the file and its folder now.
    pub fn remove(&mut self) {
        if self.cleanup {
            let _ = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_dir(&self.dir);
            self.cleanup = false;
        }
    }
}

#[allow(unsafe_code)]
fn euid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}

/// Claude can reread the hooks after connecting. Put them in a separate
/// private directory so removal of the endpoint's secret cannot remove them.
pub(crate) struct LiveSettings {
    file: McpConfigFile,
}

impl LiveSettings {
    // Both ids are fixed-format and unique to this conversation and
    // handover. Reconstruct the name across a daemon restart without
    // trusting a stored path or needing to start a fresh endpoint.
    fn dir(parent: Option<&Path>, claude: &SessionId, live: &LiveId) -> io::Result<PathBuf> {
        let base = McpConfigFile::checked_base(parent)?;
        Ok(base.join(format!("arm-{claude}-{live}")))
    }

    pub(crate) fn write_in(
        parent: Option<&Path>,
        claude: &SessionId,
        live: &LiveId,
        json: &str,
    ) -> io::Result<Self> {
        let dir = Self::dir(parent, claude, live)?;
        if !dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        McpConfigFile::private_readonly(dir, "settings.json", json).map(|file| Self { file })
    }

    pub(crate) fn path(&self) -> &Path {
        self.file.path()
    }

    /// An accepted offer outlives the daemon. Hand-back now owns cleanup.
    pub(crate) fn accepted(&mut self) {
        self.file.cleanup = false;
    }

    pub(crate) fn finish_in(parent: Option<&Path>, claude: &SessionId, live: &LiveId) {
        let Ok(dir) = Self::dir(parent, claude, live) else {
            return;
        };
        if dir.is_absolute() && dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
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
    /// Explicit desktop denials also apply to the role baseline.
    pub disabled: Vec<crate::BuiltinTool>,
    pub ask_reads: bool,
    pub kind: AgentKind,
    pub capability: SubagentCapability,
    pub id: SessionId,
    /// Constant daemon-owned empty folder this session runs in (never a user write folder).
    pub cwd: PathBuf,
    /// The model, when the person's settings name one; the primitive's default otherwise.
    pub model: Option<String>,
    /// Static constitution appended to Claude Code's own (`--append-system-prompt`).
    pub prompt: Option<String>,
    /// The most it may spend (`--max-budget-usd`), when one is set.
    pub budget: Option<Budget>,
    /// The `--mcp-config` file ([`McpConfigFile`]): an absolute path.
    pub mcp_config: PathBuf,
    pub hook: Option<HookCommand>,
    /// Local folders granted for writes to a `WriteFolders` subagent.
    pub write_dirs: Vec<PathBuf>,
    /// Hard credential denylist enforced by both OS sandbox and `armctl hook`.
    pub deny_read: Vec<PathBuf>,
    /// Optional private `0700` directory (e.g. `<data_dir>/run/`) for per-run `--settings`
    /// and live settings files instead of global `/tmp`.
    pub sandbox_dir: Option<PathBuf>,
    /// Effective tool & MCP policy (global defaults merged with workstream overrides).
    pub tool_policy: ToolPolicy,
    /// Enabled user-level MCP server names actually present in `~/.claude.json` for this run.
    pub active_mcps: Vec<String>,
}

impl SessionSpec {
    pub fn role_spec(&self) -> RoleSpec {
        RoleSpec::of(self.kind, self.capability)
    }

    pub fn effective_tools(&self) -> EffectiveTools {
        let mut tools = EffectiveTools::resolve(
            self.kind,
            self.capability,
            &self.tool_policy,
            &self.active_mcps,
        );
        tools.builtins.retain(|tool| !self.disabled.contains(tool));
        tools
    }

    pub fn model(&self) -> &str {
        self.model
            .as_deref()
            .unwrap_or(self.role_spec().default_model)
    }

    /// Whether the spec is one a session can run from.
    pub fn check(&self) -> Result<(), SpecError> {
        let spec = self.role_spec();
        if spec.kind != RoleKind::Session {
            return Err(SpecError::NotASession(self.kind));
        }
        // Every session has the hook: it enforces deny_read, write_dirs, and allowed tools.
        if self.hook.as_ref().is_none_or(|h| h.argv.is_empty()) {
            return Err(SpecError::HookRequired(self.kind));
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

/// One structured call (Categorizer).
#[derive(Debug, Clone, PartialEq)]
pub struct InferenceRequest {
    pub kind: AgentKind,
    /// An empty folder of the daemon's.
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// The static system prompt, in place of Claude Code's own (`--system-prompt`).
    pub system_prompt: String,
    /// What to work on; it goes on stdin.
    pub prompt: String,
    /// The most it may spend, when one is set.
    pub budget: Option<Budget>,
    /// How long the call may take before it is ended.
    pub timeout: Duration,
}

impl InferenceRequest {
    pub fn model(&self) -> &str {
        self.model
            .as_deref()
            .unwrap_or(RoleSpec::of(self.kind, SubagentCapability::ReadOnly).default_model)
    }

    pub fn check(&self) -> Result<(), SpecError> {
        if RoleSpec::of(self.kind, SubagentCapability::ReadOnly).kind != RoleKind::Inference {
            return Err(SpecError::NotInference(self.kind));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SpecError {
    #[error("a budget must be a positive number of dollars, not {0}")]
    Budget(f64),
    #[error("{0:?} doesn't run as a session")]
    NotASession(AgentKind),
    #[error("{0:?} doesn't run as a single call")]
    NotInference(AgentKind),
    #[error("{0:?} must run with the armctl hook")]
    HookRequired(AgentKind),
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

    #[test]
    fn settings_in_and_live_settings_write_0400_in_0500_and_clean_up() {
        use std::os::unix::fs::MetadataExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("claude-settings");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();

        let f = McpConfigFile::settings_in(Some(&parent), r#"{"ok":true}"#).unwrap();
        let p = f.path().to_path_buf();
        let dir = p.parent().unwrap().to_path_buf();
        assert_eq!(dir.parent().unwrap(), parent.as_path());
        assert_eq!(fs::symlink_metadata(&p).unwrap().mode() & 0o777, 0o400);
        assert_eq!(fs::symlink_metadata(&dir).unwrap().mode() & 0o777, 0o500);
        drop(f);
        assert!(!p.exists());
        assert!(!dir.exists());

        // A parent writable/readable by group/other is refused.
        let open = tmp.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(McpConfigFile::settings_in(Some(&open), "{}").is_err());

        // LiveSettings also writes 0400 in 0500 inside private dir and finish_in() removes it.
        let claude = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let live = LiveId::try_from("live_01JFQ0000000000000000LIVE1").unwrap();
        let mut ls =
            LiveSettings::write_in(Some(&parent), &claude, &live, r#"{"live":true}"#).unwrap();
        let lp = ls.path().to_path_buf();
        let ldir = lp.parent().unwrap().to_path_buf();
        assert_eq!(ldir.parent().unwrap(), parent.as_path());
        assert_eq!(fs::symlink_metadata(&lp).unwrap().mode() & 0o777, 0o400);
        assert_eq!(fs::symlink_metadata(&ldir).unwrap().mode() & 0o777, 0o500);
        ls.accepted();
        drop(ls);
        assert!(lp.exists(), "accepted settings outlive drop");
        LiveSettings::finish_in(Some(&parent), &claude, &live);
        assert!(!lp.exists());
        assert!(!ldir.exists());
    }
}
