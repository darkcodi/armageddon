//! The three runtime primitives of Armageddon v0.3.0 (`Categorizer`, `Lead`, `Subagent`),
//! parameterized for subagents by [`SubagentCapability`].

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::local_api::tools::{
    ConfigurableTool, ToolMode, ToolPolicy, validate_mcp_name,
};

use crate::claude::user_mcp::{mcp_server_matches, mcp_wire_prefix};
use crate::mcp::dynamic::DynamicToolKind;
use crate::model::{AgentKind, BuiltinTool, McpTool, SubagentCapability};

/// How an agent runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleKind {
    /// A persistent or spawned Claude Code session over stream-json.
    Session,
    /// One structured call per burst, no session.
    Inference,
}

/// The folder a session runs in (`cwd`). Every session runs in a constant daemon-owned
/// empty folder, never a user write folder (GOTCHA 1: `bwrap` mounts `cwd` writable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirKind {
    /// An empty folder owned by the daemon.
    Empty,
}

/// One agent primitive's specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleSpec {
    pub agent: AgentKind,
    pub capability: SubagentCapability,
    pub kind: RoleKind,
    /// Claude Code's built-in tools (`--tools`).
    pub tools: &'static [BuiltinTool],
    /// Our MCP tools it calls without asking (`permissions.allow`).
    pub mcp_allowed: &'static [McpTool],
    /// Our MCP tools it is served but must ask for (`can_use_tool`, answered by the daemon).
    pub mcp_asks: &'static [McpTool],
    pub dir: DirKind,
    /// Claude Code's Bash sandbox, required: the session refuses to start without it.
    pub sandbox: bool,
    /// The model unless the person's settings say otherwise.
    pub default_model: &'static str,
}

const READ_BUILTIN_TOOLS: &[BuiltinTool] =
    &[BuiltinTool::Read, BuiltinTool::Grep, BuiltinTool::Glob];

const WRITE_BUILTIN_TOOLS: &[BuiltinTool] = &[
    BuiltinTool::Read,
    BuiltinTool::Grep,
    BuiltinTool::Glob,
    BuiltinTool::Edit,
    BuiltinTool::Write,
    BuiltinTool::Bash,
];

const LEAD_MCP_TOOLS: &[McpTool] = &[
    McpTool::EventsSearch,
    McpTool::EventsGet,
    McpTool::WorkstreamGet,
    McpTool::WorkstreamNote,
    McpTool::PinSet,
    McpTool::AskUser,
    McpTool::WithdrawQuestion,
    McpTool::ProposeAction,
    McpTool::WithdrawProposal,
    McpTool::SpawnSubagent,
    McpTool::ProposeSubagent,
    McpTool::ProposeAddFolder,
    McpTool::ProposeGuideline,
    McpTool::ProposePromise,
    McpTool::ProposeGitPush,
    McpTool::ProposeArchiveWorkstream,
    McpTool::ProposeRenameWorkstream,
    McpTool::ProposeWorkstreamGroup,
    McpTool::ProposeUnlinkEvents,
    McpTool::FindRelatedEvents,
];

const SUBAGENT_MCP_TOOLS: &[McpTool] = &[
    McpTool::EventsSearch,
    McpTool::EventsGet,
    McpTool::WorkstreamGet,
    McpTool::WorkstreamNote,
    McpTool::PinSet,
    McpTool::AskUser,
    McpTool::ProposeAction,
    McpTool::ProposeGitPush,
];

const HAT_MCP_TOOLS: &[McpTool] = &[
    McpTool::EventsSearch,
    McpTool::EventsGet,
    McpTool::ProposeRouting,
    McpTool::ProposeRenameWorkstream,
    McpTool::ProposeWorkstreamGroup,
    McpTool::ProposeUnlinkEvents,
    McpTool::UpdateWorkstreamProposal,
    McpTool::WithdrawWorkstreamProposal,
    McpTool::MergeWorkstreamProposals,
    McpTool::ProposeGuideline,
    McpTool::FindRelatedEvents,
];

/// It works on the drafts of its review and on nothing else.
const DISCOVERY_MCP_TOOLS: &[McpTool] = &[
    McpTool::EventsSearch,
    McpTool::EventsGet,
    McpTool::FindRelated,
    McpTool::ReviewGet,
    McpTool::ReviewEdit,
];

pub const CATEGORIZER: RoleSpec = RoleSpec {
    agent: AgentKind::Categorizer,
    capability: SubagentCapability::ReadOnly,
    kind: RoleKind::Inference,
    tools: &[],
    mcp_allowed: &[],
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: false,
    default_model: HAT.default_model,
};

pub const HAT: RoleSpec = RoleSpec {
    agent: AgentKind::Hat,
    capability: SubagentCapability::ReadOnly,
    kind: RoleKind::Session,
    tools: &[],
    mcp_allowed: HAT_MCP_TOOLS,
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: false,
    default_model: "sonnet",
};

pub const DISCOVERY: RoleSpec = RoleSpec {
    agent: AgentKind::Discovery,
    mcp_allowed: DISCOVERY_MCP_TOOLS,
    ..HAT
};

pub const LEAD: RoleSpec = RoleSpec {
    agent: AgentKind::Lead,
    capability: SubagentCapability::ReadOnly,
    kind: RoleKind::Session,
    tools: READ_BUILTIN_TOOLS,
    mcp_allowed: LEAD_MCP_TOOLS,
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: false,
    default_model: "opus",
};

pub const SUBAGENT_READ_ONLY: RoleSpec = RoleSpec {
    agent: AgentKind::Subagent,
    capability: SubagentCapability::ReadOnly,
    kind: RoleKind::Session,
    tools: READ_BUILTIN_TOOLS,
    mcp_allowed: SUBAGENT_MCP_TOOLS,
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: false,
    default_model: LEAD.default_model,
};

pub const SUBAGENT_WRITE_FOLDERS: RoleSpec = RoleSpec {
    agent: AgentKind::Subagent,
    capability: SubagentCapability::WriteFolders,
    kind: RoleKind::Session,
    tools: WRITE_BUILTIN_TOOLS,
    mcp_allowed: SUBAGENT_MCP_TOOLS,
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: true,
    default_model: LEAD.default_model,
};

impl RoleSpec {
    pub const fn of(agent: AgentKind, capability: SubagentCapability) -> RoleSpec {
        match agent {
            AgentKind::Categorizer => CATEGORIZER,
            AgentKind::Hat => HAT,
            AgentKind::Discovery => DISCOVERY,
            AgentKind::Lead => LEAD,
            AgentKind::Subagent => match capability {
                SubagentCapability::ReadOnly => SUBAGENT_READ_ONLY,
                SubagentCapability::WriteFolders => SUBAGENT_WRITE_FOLDERS,
            },
        }
    }

    /// The value of `--tools`: names joined by commas, empty for none.
    pub fn tools_arg(&self) -> String {
        self.tools
            .iter()
            .map(|t| t.name())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Every static MCP tool `armctl mcp` serves this agent.
    pub fn mcp_tools(&self) -> impl Iterator<Item = McpTool> + '_ {
        self.mcp_allowed.iter().chain(self.mcp_asks).copied()
    }

    /// Whether it is served the bridges' lookups (`bridge_read__*`). Every session is.
    pub const fn reads_bridges(&self) -> bool {
        matches!(self.kind, RoleKind::Session)
    }

    /// Whether it is served the bridges' actions (`bridge_propose__*`). The Sorting Hat never is,
    /// in its chat or in a review: it only finds out where things belong.
    pub const fn proposes_actions(&self) -> bool {
        matches!(self.agent, AgentKind::Lead | AgentKind::Subagent)
    }

    /// Whether it is served this tool of a bridge.
    pub const fn serves(&self, kind: &DynamicToolKind) -> bool {
        match kind {
            DynamicToolKind::Read(_) => self.reads_bridges(),
            DynamicToolKind::Write(_) => self.proposes_actions(),
        }
    }

    /// The rules for `permissions.allow`.
    pub fn allow_rules(&self) -> Vec<String> {
        self.mcp_allowed.iter().map(|t| t.rule()).collect()
    }
}

/// Effective tools, auto-allow rules, and sandbox requirements for one session run after
/// applying global + per-workstream [`ToolPolicy`] on top of its base [`RoleSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveTools {
    pub kind: AgentKind,
    pub capability: SubagentCapability,
    pub builtins: Vec<BuiltinTool>,
    pub allowed_builtins: BTreeSet<BuiltinTool>,
    pub external_mcps: BTreeMap<String, ToolMode>,
}

impl EffectiveTools {
    /// Resolves effective tools for `(kind, capability)` under `policy` and the daemon-verified
    /// list of `active_mcps` present in `~/.claude.json`.
    pub fn resolve(
        kind: AgentKind,
        capability: SubagentCapability,
        policy: &ToolPolicy,
        active_mcps: &[String],
    ) -> Self {
        let base = RoleSpec::of(kind, capability);
        if base.kind == RoleKind::Inference || matches!(kind, AgentKind::Hat | AgentKind::Discovery)
        {
            return Self {
                kind,
                capability,
                builtins: Vec::new(),
                allowed_builtins: BTreeSet::new(),
                external_mcps: BTreeMap::new(),
            };
        }

        let mut builtins: Vec<BuiltinTool> = base.tools.to_vec();
        let mut allowed_builtins: BTreeSet<BuiltinTool> = BTreeSet::new();

        // Canonical order matches RoleSpec (`Edit`, `Write`, `Bash`) followed by web tools.
        let ordered = [
            ConfigurableTool::Edit,
            ConfigurableTool::Write,
            ConfigurableTool::Bash,
            ConfigurableTool::WebSearch,
            ConfigurableTool::WebFetch,
        ];
        for cfg in ordered {
            let mode = policy.builtin_mode(cfg);
            let tool = BuiltinTool::from_configurable(cfg);
            let in_base = builtins.contains(&tool);
            let allowed_for_kind = match cfg {
                // Read-only subagents stay read-only even if Edit/Write are enabled globally.
                ConfigurableTool::Edit | ConfigurableTool::Write => {
                    !(kind == AgentKind::Subagent && capability == SubagentCapability::ReadOnly)
                }
                ConfigurableTool::Bash
                | ConfigurableTool::WebSearch
                | ConfigurableTool::WebFetch => true,
            };
            if !allowed_for_kind {
                continue;
            }
            if mode.is_enabled() && !in_base {
                builtins.push(tool);
            }
            if mode == ToolMode::Allow && (in_base || mode.is_enabled()) {
                allowed_builtins.insert(tool);
            }
        }

        let mut external_mcps = BTreeMap::new();
        for name in active_mcps {
            if validate_mcp_name(name).is_err() {
                continue;
            }
            let mode = policy.mcp_mode(name);
            if mode.is_enabled() {
                external_mcps.insert(name.clone(), mode);
            }
        }

        Self {
            kind,
            capability,
            builtins,
            allowed_builtins,
            external_mcps,
        }
    }

    /// The `--tools` argument: comma-joined built-in tool names.
    pub fn tools_arg(&self) -> String {
        self.builtins
            .iter()
            .map(|t| t.name())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Built-in tools added beyond the static [`RoleSpec`] baseline (passed to `armctl hook`).
    pub fn extra_builtins(&self) -> Vec<BuiltinTool> {
        let base = RoleSpec::of(self.kind, self.capability);
        self.builtins
            .iter()
            .copied()
            .filter(|t| !base.tools.contains(t))
            .collect()
    }

    /// Enabled external MCP server names, sorted.
    pub fn extra_mcp_names(&self) -> Vec<String> {
        self.external_mcps.keys().cloned().collect()
    }

    /// OS sandbox is required whenever `Bash` is available to the session.
    pub fn needs_sandbox(&self) -> bool {
        self.builtins.contains(&BuiltinTool::Bash)
    }

    /// Whether the session should receive the workstream's granted `write_folders`.
    /// Read-only subagents never receive write folders even when read-only `Bash` is enabled.
    pub fn needs_write_dirs(&self) -> bool {
        if self.kind == AgentKind::Subagent && self.capability == SubagentCapability::ReadOnly {
            return false;
        }
        self.builtins.iter().any(|t| {
            matches!(
                t,
                BuiltinTool::Edit | BuiltinTool::Write | BuiltinTool::Bash
            )
        })
    }

    /// Rules for Claude Code's `permissions.allow`: Armageddon's baseline MCP rules plus any
    /// configured built-in tools or external MCP servers set to [`ToolMode::Allow`].
    pub fn allow_rules(&self) -> Vec<String> {
        let mut rules = RoleSpec::of(self.kind, self.capability).allow_rules();
        for tool in &self.builtins {
            if self.allowed_builtins.contains(tool) {
                rules.push(tool.name().to_owned());
            }
        }
        for (name, &mode) in &self.external_mcps {
            if mode == ToolMode::Allow {
                rules.push(format!("mcp__{}", mcp_wire_prefix(name)));
            }
        }
        rules
    }

    /// Whether `tool_name` is auto-allowed by the configured [`ToolMode::Allow`] policy.
    pub fn allows_tool(&self, tool_name: &str) -> bool {
        if let Some(b) = BuiltinTool::parse(tool_name) {
            return self.allowed_builtins.contains(&b);
        }
        if let Some(server) = crate::mcp::hook::external_mcp_server(tool_name) {
            return self
                .external_mcps
                .iter()
                .any(|(name, &mode)| mode == ToolMode::Allow && mcp_server_matches(name, server));
        }
        false
    }

    /// Whether `tool_name` is enabled (`Ask` or `Allow` or baseline) for this run.
    pub fn has_tool(&self, tool_name: &str) -> bool {
        if let Some(b) = BuiltinTool::parse(tool_name) {
            return self.builtins.contains(&b);
        }
        if let Some(server) = crate::mcp::hook::external_mcp_server(tool_name) {
            return self
                .external_mcps
                .keys()
                .any(|name| mcp_server_matches(name, server));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_write_folders_subagent_writes_or_runs_bash() {
        for (agent, cap) in [
            (AgentKind::Categorizer, SubagentCapability::ReadOnly),
            (AgentKind::Lead, SubagentCapability::ReadOnly),
            (AgentKind::Subagent, SubagentCapability::ReadOnly),
            (AgentKind::Subagent, SubagentCapability::WriteFolders),
        ] {
            let spec = RoleSpec::of(agent, cap);
            let writes = spec.tools.iter().any(|t| {
                matches!(
                    t,
                    BuiltinTool::Edit | BuiltinTool::Write | BuiltinTool::Bash
                )
            });
            let expected = agent == AgentKind::Subagent && cap == SubagentCapability::WriteFolders;
            assert_eq!(writes, expected, "{agent:?} {cap:?}");
            assert_eq!(spec.sandbox, expected, "{agent:?} {cap:?}");
        }
    }

    #[test]
    fn lead_cannot_write_or_run_bash_even_if_capability_passed() {
        let spec = RoleSpec::of(AgentKind::Lead, SubagentCapability::WriteFolders);
        assert_eq!(spec, LEAD);
        assert!(!spec.sandbox);
        assert!(spec.tools.contains(&BuiltinTool::Read));
        assert!(!spec.tools.contains(&BuiltinTool::Bash));
        assert!(!spec.tools.contains(&BuiltinTool::Edit));
        assert!(!spec.tools.contains(&BuiltinTool::Write));
    }

    #[test]
    fn no_tool_is_both_allowed_and_asked() {
        for spec in [
            CATEGORIZER,
            HAT,
            DISCOVERY,
            LEAD,
            SUBAGENT_READ_ONLY,
            SUBAGENT_WRITE_FOLDERS,
        ] {
            for t in spec.mcp_asks {
                assert!(!spec.mcp_allowed.contains(t), "{spec:?} {t:?}");
            }
        }
    }

    #[test]
    fn mcp_tool_sets_match_spec() {
        assert!(LEAD.mcp_allowed.contains(&McpTool::SpawnSubagent));
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposeSubagent));
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposeAddFolder));
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposeGuideline));
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposePromise));
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposeGitPush));
        assert!(
            LEAD.mcp_allowed
                .contains(&McpTool::ProposeArchiveWorkstream)
        );
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposeUnlinkEvents));
        for spec in [LEAD, HAT] {
            assert!(spec.mcp_allowed.contains(&McpTool::ProposeRenameWorkstream));
            assert!(spec.mcp_allowed.contains(&McpTool::ProposeWorkstreamGroup));
        }
        for spec in [SUBAGENT_READ_ONLY, SUBAGENT_WRITE_FOLDERS, DISCOVERY] {
            assert!(!spec.mcp_allowed.contains(&McpTool::ProposeRenameWorkstream));
            assert!(!spec.mcp_allowed.contains(&McpTool::ProposeWorkstreamGroup));
        }
        assert!(LEAD.mcp_allowed.contains(&McpTool::WithdrawProposal));
        assert!(LEAD.mcp_allowed.contains(&McpTool::WithdrawQuestion));
        for spec in [SUBAGENT_READ_ONLY, SUBAGENT_WRITE_FOLDERS, HAT, DISCOVERY] {
            assert!(!spec.mcp_allowed.contains(&McpTool::WithdrawQuestion));
        }

        assert!(
            !SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::SpawnSubagent)
        );
        assert!(
            !SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::ProposeSubagent)
        );
        assert!(
            !SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::ProposeAddFolder)
        );
        assert!(
            !SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::ProposeGuideline)
        );
        assert!(
            !SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::ProposePromise)
        );
        assert!(
            !SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::ProposeArchiveWorkstream)
        );
        assert!(
            !SUBAGENT_WRITE_FOLDERS
                .mcp_allowed
                .contains(&McpTool::ProposeArchiveWorkstream)
        );
        assert!(
            !SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::ProposeUnlinkEvents)
        );
        assert!(
            !SUBAGENT_WRITE_FOLDERS
                .mcp_allowed
                .contains(&McpTool::ProposeUnlinkEvents)
        );
        assert!(
            SUBAGENT_READ_ONLY
                .mcp_allowed
                .contains(&McpTool::ProposeGitPush)
        );
        assert!(
            SUBAGENT_WRITE_FOLDERS
                .mcp_allowed
                .contains(&McpTool::ProposeGitPush)
        );
    }

    #[test]
    fn effective_tools_resolve_across_roles_and_policies() {
        use armageddon_proto::local_api::tools::{BuiltinToolSetting, McpServerSetting};

        let policy = ToolPolicy {
            builtins: vec![
                BuiltinToolSetting {
                    tool: ConfigurableTool::Bash,
                    mode: ToolMode::Ask,
                },
                BuiltinToolSetting {
                    tool: ConfigurableTool::Edit,
                    mode: ToolMode::Allow,
                },
                BuiltinToolSetting {
                    tool: ConfigurableTool::WebSearch,
                    mode: ToolMode::Allow,
                },
            ],
            mcps: vec![
                McpServerSetting {
                    server: "linear".into(),
                    mode: ToolMode::Allow,
                },
                McpServerSetting {
                    server: "github".into(),
                    mode: ToolMode::Ask,
                },
                McpServerSetting {
                    server: "stale".into(),
                    mode: ToolMode::Allow,
                },
            ],
        };
        let active = vec!["linear".into(), "github".into()];

        // Categorizer always stays zero-tool.
        let cat = EffectiveTools::resolve(
            AgentKind::Categorizer,
            SubagentCapability::ReadOnly,
            &policy,
            &active,
        );
        assert!(cat.builtins.is_empty());
        assert!(cat.external_mcps.is_empty());
        assert!(!cat.needs_sandbox());
        assert!(!cat.needs_write_dirs());

        // The Hat's chat and its reviews run as persistent sessions with Armageddon MCP tools only
        // (no builtins or external MCPs), and with the bridges' lookups, never their actions.
        for spec in [HAT, DISCOVERY] {
            let hat =
                EffectiveTools::resolve(spec.agent, SubagentCapability::ReadOnly, &policy, &active);
            assert!(hat.builtins.is_empty());
            assert!(hat.external_mcps.is_empty());
            assert!(!hat.needs_sandbox());
            assert!(!hat.needs_write_dirs());
            assert!(spec.reads_bridges() && !spec.proposes_actions());
        }
        assert!(!CATEGORIZER.reads_bridges() && !CATEGORIZER.proposes_actions());
        assert!(LEAD.reads_bridges() && LEAD.proposes_actions());

        // Lead gets enabled builtins + verified active MCPs + sandbox + write_dirs.
        let lead = EffectiveTools::resolve(
            AgentKind::Lead,
            SubagentCapability::ReadOnly,
            &policy,
            &active,
        );
        assert!(lead.builtins.contains(&BuiltinTool::Bash));
        assert!(lead.builtins.contains(&BuiltinTool::Edit));
        assert!(lead.builtins.contains(&BuiltinTool::WebSearch));
        assert!(!lead.builtins.contains(&BuiltinTool::Write));
        assert!(lead.needs_sandbox());
        assert!(lead.needs_write_dirs());
        assert!(lead.allows_tool("Edit"));
        assert!(lead.allows_tool("WebSearch"));
        assert!(!lead.allows_tool("Bash"));
        assert!(lead.allows_tool("mcp__linear__list_issues"));
        assert!(!lead.allows_tool("mcp__github__get_pr"));
        assert!(!lead.has_tool("mcp__stale__anything"));
        let rules = lead.allow_rules();
        assert!(rules.contains(&"Edit".to_owned()));
        assert!(rules.contains(&"WebSearch".to_owned()));
        assert!(rules.contains(&"mcp__linear".to_owned()));
        assert!(!rules.contains(&"Bash".to_owned()));
        assert!(!rules.contains(&"mcp__github".to_owned()));

        // ReadOnly subagent ignores Edit/Write and never needs write_dirs, but gets read-only Bash + WebSearch + MCPs.
        let ro = EffectiveTools::resolve(
            AgentKind::Subagent,
            SubagentCapability::ReadOnly,
            &policy,
            &active,
        );
        assert!(ro.builtins.contains(&BuiltinTool::Bash));
        assert!(ro.builtins.contains(&BuiltinTool::WebSearch));
        assert!(!ro.builtins.contains(&BuiltinTool::Edit));
        assert!(!ro.builtins.contains(&BuiltinTool::Write));
        assert!(ro.needs_sandbox());
        assert!(!ro.needs_write_dirs());
        assert!(ro.allows_tool("mcp__linear__list_issues"));

        // WriteFolders subagent keeps baseline Edit/Write/Bash even when policy is empty, and promotes Allow.
        let wf_default = EffectiveTools::resolve(
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            &ToolPolicy::default(),
            &[],
        );
        assert!(wf_default.builtins.contains(&BuiltinTool::Edit));
        assert!(wf_default.builtins.contains(&BuiltinTool::Write));
        assert!(wf_default.builtins.contains(&BuiltinTool::Bash));
        assert!(!wf_default.allows_tool("Edit"));
        assert!(wf_default.needs_sandbox());
        assert!(wf_default.needs_write_dirs());

        let wf = EffectiveTools::resolve(
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            &policy,
            &active,
        );
        assert!(wf.allows_tool("Edit"));
        assert!(!wf.allows_tool("Bash"));
        assert!(wf.builtins.contains(&BuiltinTool::WebSearch));
        assert!(wf.extra_builtins().contains(&BuiltinTool::WebSearch));
        assert!(!wf.extra_builtins().contains(&BuiltinTool::Edit));
    }
}
