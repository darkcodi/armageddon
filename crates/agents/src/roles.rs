//! The three runtime primitives of Armageddon v0.3.0 (`Categorizer`, `Lead`, `Subagent`),
//! parameterized for subagents by [`SubagentCapability`].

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
    McpTool::ProposeAction,
    McpTool::WithdrawProposal,
    McpTool::SpawnSubagent,
    McpTool::ProposeSubagent,
    McpTool::ProposeAddFolder,
    McpTool::ProposePlaybook,
    McpTool::ProposePromise,
    McpTool::ProposeGitPush,
    McpTool::ProposeArchiveWorkstream,
    McpTool::ProposeUnlinkEvents,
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

pub const CATEGORIZER: RoleSpec = RoleSpec {
    agent: AgentKind::Categorizer,
    capability: SubagentCapability::ReadOnly,
    kind: RoleKind::Inference,
    tools: &[],
    mcp_allowed: &[],
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: false,
    default_model: "haiku",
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
    default_model: "opus",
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
    default_model: "opus",
};

impl RoleSpec {
    pub const fn of(agent: AgentKind, capability: SubagentCapability) -> RoleSpec {
        match agent {
            AgentKind::Categorizer => CATEGORIZER,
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

    /// Dynamic bridge tools (`bridge_read__*` and `bridge_propose__*`) are served to Lead and
    /// Subagent sessions, never to Categorizer.
    pub const fn allows_dynamic_tools(&self) -> bool {
        matches!(self.agent, AgentKind::Lead | AgentKind::Subagent)
    }

    /// The rules for `permissions.allow`.
    pub fn allow_rules(&self) -> Vec<String> {
        self.mcp_allowed.iter().map(|t| t.rule()).collect()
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
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposePlaybook));
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposePromise));
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposeGitPush));
        assert!(
            LEAD.mcp_allowed
                .contains(&McpTool::ProposeArchiveWorkstream)
        );
        assert!(LEAD.mcp_allowed.contains(&McpTool::ProposeUnlinkEvents));
        assert!(LEAD.mcp_allowed.contains(&McpTool::WithdrawProposal));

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
                .contains(&McpTool::ProposePlaybook)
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
}
