//! The roles of plan §3.5, as data: what each one runs as, its tools, which of our MCP
//! tools it may call without asking, and where it runs.

use crate::model::{BuiltinTool, McpTool, Role};

/// How a role runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleKind {
    /// A Claude Code session over stream-json.
    Session,
    /// One structured call per burst, no session.
    Inference,
}

/// The folder a role runs in. The daemon makes it; it always lives under the daemon's own
/// data folder, never in a checkout of the person's (plan §3.5, "Your session picker").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirKind {
    /// An empty folder of the daemon's.
    Empty,
    /// A git worktree: the MR's head for the reviewer, a branch for the coder.
    Worktree,
}

/// One role's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleSpec {
    pub role: Role,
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
    /// The `armctl hook` PreToolUse fence must be set.
    pub needs_hook: bool,
    /// The model unless the person's settings say otherwise.
    pub default_model: &'static str,
}

/// "read" in plan §3.5.
const READ: [McpTool; 3] = [
    McpTool::EventsSearch,
    McpTool::EventsGet,
    McpTool::WorkstreamGet,
];

const READ_PROPOSE: &[McpTool] = &[READ[0], READ[1], READ[2], McpTool::ProposeAction];

const FILE_TOOLS: &[BuiltinTool] = &[BuiltinTool::Read, BuiltinTool::Grep, BuiltinTool::Glob];

const CODER_TOOLS: &[BuiltinTool] = &[
    BuiltinTool::Read,
    BuiltinTool::Grep,
    BuiltinTool::Glob,
    BuiltinTool::Edit,
    BuiltinTool::Write,
    BuiltinTool::Bash,
];

const fn inference(role: Role) -> RoleSpec {
    RoleSpec {
        role,
        kind: RoleKind::Inference,
        tools: &[],
        mcp_allowed: &[],
        mcp_asks: &[],
        dir: DirKind::Empty,
        sandbox: false,
        needs_hook: false,
        default_model: "haiku",
    }
}

pub const TRIAGE: RoleSpec = inference(Role::Triage);
pub const SUMMARIZE: RoleSpec = inference(Role::Summarize);

pub const DRAFTER: RoleSpec = RoleSpec {
    role: Role::Drafter,
    kind: RoleKind::Session,
    tools: &[],
    mcp_allowed: READ_PROPOSE,
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: false,
    needs_hook: false,
    default_model: "opus",
};

pub const ASSISTANT: RoleSpec = RoleSpec {
    role: Role::Assistant,
    kind: RoleKind::Session,
    tools: &[],
    mcp_allowed: &[
        READ[0],
        READ[1],
        READ[2],
        McpTool::WorkstreamNote,
        McpTool::PinSet,
        McpTool::ProposeAction,
        McpTool::AskUser,
    ],
    mcp_asks: &[],
    dir: DirKind::Empty,
    sandbox: false,
    needs_hook: false,
    default_model: "opus",
};

pub const INVESTIGATOR: RoleSpec = RoleSpec {
    role: Role::Investigator,
    kind: RoleKind::Session,
    tools: &[],
    mcp_allowed: READ_PROPOSE,
    // The daemon answers it itself for pre-allowed searches, and asks the person otherwise.
    mcp_asks: &[McpTool::BridgeRequest],
    dir: DirKind::Empty,
    sandbox: false,
    needs_hook: false,
    default_model: "opus",
};

pub const REVIEWER: RoleSpec = RoleSpec {
    role: Role::Reviewer,
    kind: RoleKind::Session,
    // `--restricted` keeps these inside the worktree, symlinks followed (S3's `confine`).
    tools: FILE_TOOLS,
    mcp_allowed: READ_PROPOSE,
    mcp_asks: &[],
    dir: DirKind::Worktree,
    sandbox: false,
    needs_hook: false,
    default_model: "opus",
};

pub const CODER: RoleSpec = RoleSpec {
    role: Role::Coder,
    kind: RoleKind::Session,
    tools: CODER_TOOLS,
    mcp_allowed: READ_PROPOSE,
    mcp_asks: &[],
    dir: DirKind::Worktree,
    sandbox: true,
    needs_hook: true,
    default_model: "opus",
};

impl RoleSpec {
    pub const fn of(role: Role) -> RoleSpec {
        match role {
            Role::Triage => TRIAGE,
            Role::Summarize => SUMMARIZE,
            Role::Drafter => DRAFTER,
            Role::Assistant => ASSISTANT,
            Role::Investigator => INVESTIGATOR,
            Role::Reviewer => REVIEWER,
            Role::Coder => CODER,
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

    /// Every MCP tool `armctl mcp` serves this role: the allowed ones, then those that ask.
    pub fn mcp_tools(&self) -> impl Iterator<Item = McpTool> + '_ {
        self.mcp_allowed.iter().chain(self.mcp_asks).copied()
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
    fn of_matches_each_role() {
        for role in Role::ALL {
            assert_eq!(RoleSpec::of(role).role, role);
        }
    }

    #[test]
    fn only_the_coder_writes_or_runs_commands() {
        for role in Role::ALL {
            let spec = RoleSpec::of(role);
            let writes = spec.tools.iter().any(|t| {
                matches!(
                    t,
                    BuiltinTool::Edit | BuiltinTool::Write | BuiltinTool::Bash
                )
            });
            assert_eq!(writes, role == Role::Coder, "{role:?}");
            assert_eq!(spec.sandbox, role == Role::Coder, "{role:?}");
        }
    }

    #[test]
    fn no_tool_is_both_allowed_and_asked() {
        for role in Role::ALL {
            let spec = RoleSpec::of(role);
            for t in spec.mcp_asks {
                assert!(!spec.mcp_allowed.contains(t), "{role:?} {t:?}");
            }
        }
    }

    #[test]
    fn worktrees_only_for_reviewer_and_coder() {
        for role in Role::ALL {
            let wt = RoleSpec::of(role).dir == DirKind::Worktree;
            assert_eq!(wt, matches!(role, Role::Reviewer | Role::Coder), "{role:?}");
        }
    }
}
