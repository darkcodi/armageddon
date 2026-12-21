//! Settings → Tools and per-workstream tool/MCP overrides: 3-state (`off` / `ask` / `allow`)
//! policies for optional built-in Claude Code tools and user-level Claude Code MCP servers.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::serde_util::is_default;

use super::ids::WorkstreamId;
use super::proposals::{done, too_many};

/// Maximum external MCP servers stored in a policy or returned from discovery.
pub const MAX_MCP_SERVERS: usize = 100;
/// Maximum characters in an MCP server name.
pub const MAX_MCP_NAME_CHARS: usize = 128;
/// Maximum characters in a secret-free MCP server summary shown in the UI.
pub const MAX_MCP_SUMMARY_CHARS: usize = 200;

/// 3-state access mode for an optional built-in tool or external Claude Code MCP server.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ToolMode {
    /// Not provided to Claude Code (`--tools` / `--mcp-config`) and denied by `armctl hook`.
    #[default]
    Off,
    /// Provided to Claude Code; calls route through Armageddon's permission prompt flow.
    Ask,
    /// Provided to Claude Code and auto-allowed without prompting (still fenced by hook/sandbox).
    Allow,
}

impl ToolMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::Ask, Self::Allow];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::Allow => "allow",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Ask => "Ask",
            Self::Allow => "Allow",
        }
    }

    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Optional Claude Code built-in tools configurable globally and per workstream.
/// `Read`, `Grep`, and `Glob` remain the always-on baseline for Leads and subagents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigurableTool {
    Bash,
    Edit,
    Write,
    WebSearch,
    WebFetch,
}

impl ConfigurableTool {
    pub const ALL: [Self; 5] = [
        Self::Bash,
        Self::Edit,
        Self::Write,
        Self::WebSearch,
        Self::WebFetch,
    ];

    /// Snake-case wire identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::WebSearch => "web_search",
            Self::WebFetch => "web_fetch",
        }
    }

    /// Exact tool name passed to Claude Code's `--tools` and `permissions.allow`.
    pub const fn claude_name(self) -> &'static str {
        match self {
            Self::Bash => "Bash",
            Self::Edit => "Edit",
            Self::Write => "Write",
            Self::WebSearch => "WebSearch",
            Self::WebFetch => "WebFetch",
        }
    }

    /// Human-readable title for Settings and workstream popovers.
    pub const fn label(self) -> &'static str {
        self.claude_name()
    }

    /// Concise description for Settings → Tools.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Bash => "Sandboxed shell commands; writes stay inside granted folders.",
            Self::Edit => "Edit files inside a workstream’s granted write folders.",
            Self::Write => "Create or overwrite files inside granted write folders.",
            Self::WebSearch => "Search public web pages.",
            Self::WebFetch => "Fetch content from public web URLs.",
        }
    }
}

/// One built-in tool's configured mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinToolSetting {
    pub tool: ConfigurableTool,
    pub mode: ToolMode,
}

/// One user-level Claude Code MCP server's configured mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSetting {
    pub server: String,
    pub mode: ToolMode,
}

/// Transport kind of a user-level MCP server discovered from `~/.claude.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Stdio,
    Http,
    Sse,
    #[default]
    Other,
}

impl McpTransport {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
            Self::Other => "mcp",
        }
    }
}

/// Safe, secret-free metadata about one user-level MCP server discovered from `~/.claude.json`.
/// Never contains `env`, `headers`, `args`, URL userinfo, paths, or query tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredMcpServer {
    pub name: String,
    pub transport: McpTransport,
    /// Short safe descriptor (e.g. command basename or `https://host`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

/// Validates a user-level MCP server name for policy storage and hook matching.
pub fn validate_mcp_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name.trim() != name {
        return Err("server name must be non-empty without leading or trailing whitespace");
    }
    if name.chars().nth(MAX_MCP_NAME_CHARS).is_some() {
        return Err("server name is too long");
    }
    if name.eq_ignore_ascii_case("armageddon") {
        return Err("`armageddon` is reserved for the built-in MCP server");
    }
    if name.contains("__") {
        return Err("server name may not contain `__`");
    }
    if name.chars().any(crate::text::is_escaped) {
        return Err("server name may not contain control characters");
    }
    Ok(())
}

fn check_entries(
    problems: &mut Vec<Problem>,
    path: &str,
    builtins: &[BuiltinToolSetting],
    mcps: &[McpServerSetting],
) {
    let mut seen_builtins = BTreeSet::new();
    for (i, entry) in builtins.iter().enumerate() {
        if !seen_builtins.insert(entry.tool) {
            problems.push(Problem::new(
                format!("{path}.builtins[{i}].tool"),
                "duplicate built-in tool",
            ));
        }
    }
    too_many(
        problems,
        &format!("{path}.mcps"),
        mcps.len(),
        MAX_MCP_SERVERS,
    );
    let mut seen_mcps = BTreeSet::new();
    for (i, entry) in mcps.iter().enumerate() {
        if let Err(why) = validate_mcp_name(&entry.server) {
            problems.push(Problem::new(format!("{path}.mcps[{i}].server"), why));
        } else if !seen_mcps.insert(entry.server.as_str()) {
            problems.push(Problem::new(
                format!("{path}.mcps[{i}].server"),
                "duplicate MCP server",
            ));
        }
    }
}

/// Effective or global default tool & MCP policy.
/// Missing entries default to [`ToolMode::Off`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builtins: Vec<BuiltinToolSetting>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcps: Vec<McpServerSetting>,
}

impl ToolPolicy {
    /// Returns a canonical copy with entries sorted, deduplicated, and [`ToolMode::Off`] omitted.
    pub fn normalized(&self) -> Self {
        let mut builtins: BTreeMap<ConfigurableTool, ToolMode> = BTreeMap::new();
        for entry in &self.builtins {
            if entry.mode.is_enabled() {
                builtins.insert(entry.tool, entry.mode);
            } else {
                builtins.remove(&entry.tool);
            }
        }
        let mut mcps: BTreeMap<String, ToolMode> = BTreeMap::new();
        for entry in &self.mcps {
            if entry.mode.is_enabled() {
                mcps.insert(entry.server.clone(), entry.mode);
            } else {
                mcps.remove(&entry.server);
            }
        }
        Self {
            builtins: builtins
                .into_iter()
                .map(|(tool, mode)| BuiltinToolSetting { tool, mode })
                .collect(),
            mcps: mcps
                .into_iter()
                .map(|(server, mode)| McpServerSetting { server, mode })
                .collect(),
        }
    }

    pub fn builtin_mode(&self, tool: ConfigurableTool) -> ToolMode {
        self.builtins
            .iter()
            .rev()
            .find(|e| e.tool == tool)
            .map_or(ToolMode::Off, |e| e.mode)
    }

    pub fn mcp_mode(&self, name: &str) -> ToolMode {
        self.mcps
            .iter()
            .rev()
            .find(|e| e.server == name)
            .map_or(ToolMode::Off, |e| e.mode)
    }

    pub fn set_builtin(&mut self, tool: ConfigurableTool, mode: ToolMode) {
        self.builtins.retain(|e| e.tool != tool);
        if mode.is_enabled() {
            self.builtins.push(BuiltinToolSetting { tool, mode });
            self.builtins.sort_by_key(|e| e.tool);
        }
    }

    pub fn set_mcp(&mut self, name: impl Into<String>, mode: ToolMode) {
        let server = name.into();
        self.mcps.retain(|e| e.server != server);
        if mode.is_enabled() {
            self.mcps.push(McpServerSetting { server, mode });
            self.mcps.sort_by(|a, b| a.server.cmp(&b.server));
        }
    }

    /// Names of all MCP servers enabled (`Ask` or `Allow`), in sorted order.
    pub fn enabled_mcps(&self) -> Vec<String> {
        self.normalized()
            .mcps
            .into_iter()
            .map(|e| e.server)
            .collect()
    }

    /// Merges `overrides` on top of `self`. Explicit `Off` entries in `overrides` turn off a
    /// globally enabled tool or MCP; omitted entries inherit `self`.
    pub fn resolve(&self, overrides: &ToolPolicyOverride) -> Self {
        let mut out = self.normalized();
        for entry in &overrides.builtins {
            out.set_builtin(entry.tool, entry.mode);
        }
        for entry in &overrides.mcps {
            out.set_mcp(entry.server.clone(), entry.mode);
        }
        out.normalized()
    }

    pub fn is_empty(&self) -> bool {
        self.builtins.iter().all(|e| !e.mode.is_enabled())
            && self.mcps.iter().all(|e| !e.mode.is_enabled())
    }

    pub fn check_at(&self, problems: &mut Vec<Problem>, path: &str) {
        check_entries(problems, path, &self.builtins, &self.mcps);
    }
}

/// Per-workstream overrides over the global [`ToolPolicy`].
/// Only present keys override the global default; omitted keys inherit the global setting.
/// Explicit [`ToolMode::Off`] entries are preserved so a workstream can disable a global tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPolicyOverride {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builtins: Vec<BuiltinToolSetting>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcps: Vec<McpServerSetting>,
}

impl ToolPolicyOverride {
    /// Returns a canonical copy with entries sorted and deduplicated (preserving explicit `Off`).
    pub fn normalized(&self) -> Self {
        let mut builtins: BTreeMap<ConfigurableTool, ToolMode> = BTreeMap::new();
        for entry in &self.builtins {
            builtins.insert(entry.tool, entry.mode);
        }
        let mut mcps: BTreeMap<String, ToolMode> = BTreeMap::new();
        for entry in &self.mcps {
            mcps.insert(entry.server.clone(), entry.mode);
        }
        Self {
            builtins: builtins
                .into_iter()
                .map(|(tool, mode)| BuiltinToolSetting { tool, mode })
                .collect(),
            mcps: mcps
                .into_iter()
                .map(|(server, mode)| McpServerSetting { server, mode })
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.builtins.is_empty() && self.mcps.is_empty()
    }

    pub fn override_count(&self) -> usize {
        self.builtins.len().saturating_add(self.mcps.len())
    }

    pub fn builtin_override(&self, tool: ConfigurableTool) -> Option<ToolMode> {
        self.builtins
            .iter()
            .rev()
            .find(|e| e.tool == tool)
            .map(|e| e.mode)
    }

    pub fn mcp_override(&self, name: &str) -> Option<ToolMode> {
        self.mcps
            .iter()
            .rev()
            .find(|e| e.server == name)
            .map(|e| e.mode)
    }

    pub fn set_builtin(&mut self, tool: ConfigurableTool, mode: Option<ToolMode>) {
        self.builtins.retain(|e| e.tool != tool);
        if let Some(mode) = mode {
            self.builtins.push(BuiltinToolSetting { tool, mode });
            self.builtins.sort_by_key(|e| e.tool);
        }
    }

    pub fn set_mcp(&mut self, name: impl Into<String>, mode: Option<ToolMode>) {
        let server = name.into();
        self.mcps.retain(|e| e.server != server);
        if let Some(mode) = mode {
            self.mcps.push(McpServerSetting { server, mode });
            self.mcps.sort_by(|a, b| a.server.cmp(&b.server));
        }
    }

    pub fn check_at(&self, problems: &mut Vec<Problem>, path: &str) {
        check_entries(problems, path, &self.builtins, &self.mcps);
    }
}

/// `tools.settings_get`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetToolSettings {}

/// `tools.settings_get` and `tools.settings_put`'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSettings {
    /// Incremented on each save.
    pub revision: u64,
    #[serde(default)]
    pub policy: ToolPolicy,
    /// User-level MCP servers discovered from `~/.claude.json` (secret-free metadata).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_mcps: Vec<DiscoveredMcpServer>,
    /// Whether the user's Claude Code config file (`~/.claude.json`) was found and readable.
    #[serde(default, skip_serializing_if = "is_default")]
    pub claude_config_found: bool,
}

/// `tools.settings_put`: replaces global tool & MCP defaults at the expected revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutToolSettings {
    pub revision: u64,
    pub policy: ToolPolicy,
}

impl PutToolSettings {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        self.policy.check_at(&mut problems, "policy");
        done(problems)
    }
}

/// `workstreams.tools_get`: reads one workstream's overrides alongside the global defaults and
/// discovered user MCPs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetWorkstreamTools {
    pub id: WorkstreamId,
}

/// `workstreams.tools_get` and `workstreams.tools_set`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamTools {
    pub id: WorkstreamId,
    #[serde(default)]
    pub overrides: ToolPolicyOverride,
    #[serde(default)]
    pub effective: ToolPolicy,
    #[serde(default)]
    pub global: ToolPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_mcps: Vec<DiscoveredMcpServer>,
}

/// `workstreams.tools_set`: replaces one workstream's tool & MCP overrides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetWorkstreamTools {
    pub id: WorkstreamId,
    pub overrides: ToolPolicyOverride,
}

impl SetWorkstreamTools {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        self.overrides.check_at(&mut problems, "overrides");
        done(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_merges_global_and_workstream_overrides_including_explicit_off() {
        let mut global = ToolPolicy::default();
        global.set_builtin(ConfigurableTool::Bash, ToolMode::Ask);
        global.set_builtin(ConfigurableTool::WebSearch, ToolMode::Allow);
        global.set_mcp("linear", ToolMode::Ask);
        global.set_mcp("docs", ToolMode::Allow);

        let mut ov = ToolPolicyOverride::default();
        ov.set_builtin(ConfigurableTool::Bash, Some(ToolMode::Off));
        ov.set_builtin(ConfigurableTool::Edit, Some(ToolMode::Ask));
        ov.set_mcp("linear", Some(ToolMode::Allow));
        ov.set_mcp("docs", Some(ToolMode::Off));
        ov.set_mcp("github", Some(ToolMode::Ask));

        let eff = global.resolve(&ov);
        assert_eq!(eff.builtin_mode(ConfigurableTool::Bash), ToolMode::Off);
        assert_eq!(eff.builtin_mode(ConfigurableTool::Edit), ToolMode::Ask);
        assert_eq!(
            eff.builtin_mode(ConfigurableTool::WebSearch),
            ToolMode::Allow
        );
        assert_eq!(eff.mcp_mode("linear"), ToolMode::Allow);
        assert_eq!(eff.mcp_mode("docs"), ToolMode::Off);
        assert_eq!(eff.mcp_mode("github"), ToolMode::Ask);
        assert!(
            !eff.builtins
                .iter()
                .any(|e| e.tool == ConfigurableTool::Bash)
        );
        assert!(!eff.mcps.iter().any(|e| e.server == "docs"));
        assert_eq!(ov.override_count(), 5);
    }

    #[test]
    fn mcp_name_validation_blocks_reserved_and_ambiguous_names() {
        assert!(validate_mcp_name("linear").is_ok());
        assert!(validate_mcp_name("my-server_1.prod").is_ok());
        assert!(validate_mcp_name("").is_err());
        assert!(validate_mcp_name(" spaced").is_err());
        assert!(validate_mcp_name("armageddon").is_err());
        assert!(validate_mcp_name("ARMAGEDDON").is_err());
        assert!(validate_mcp_name("foo__bar").is_err());
        assert!(validate_mcp_name("bad\nname").is_err());
        assert!(validate_mcp_name(&"a".repeat(MAX_MCP_NAME_CHARS + 1)).is_err());
    }

    #[test]
    fn duplicate_entries_fail_validation() {
        let dup = PutToolSettings {
            revision: 0,
            policy: ToolPolicy {
                builtins: vec![
                    BuiltinToolSetting {
                        tool: ConfigurableTool::Bash,
                        mode: ToolMode::Ask,
                    },
                    BuiltinToolSetting {
                        tool: ConfigurableTool::Bash,
                        mode: ToolMode::Allow,
                    },
                ],
                mcps: vec![
                    McpServerSetting {
                        server: "linear".into(),
                        mode: ToolMode::Ask,
                    },
                    McpServerSetting {
                        server: "linear".into(),
                        mode: ToolMode::Allow,
                    },
                ],
            },
        };
        let problems = dup.check().unwrap_err();
        assert_eq!(problems.len(), 2);
    }
}
