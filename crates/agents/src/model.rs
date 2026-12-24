//! The types every runtime shares: ids, agent kinds, tools, events, answers and results.

use std::fmt;

pub use armageddon_proto::local_api::proposals::{AgentKind, SubagentCapability};
use armageddon_proto::local_api::tools::ConfigurableTool;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A session's id. Claude Code takes a UUID for `--session-id`; it is kept in its
/// canonical form (lower-case, hyphenated).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl SessionId {
    /// A new random (v4) id.
    pub fn random() -> Self {
        Self(uuid::Uuid::new_v4().hyphenated().to_string())
    }

    /// Parses any form of UUID that `uuid` accepts, and keeps the canonical one.
    pub fn parse(s: &str) -> Result<Self, InvalidSessionId> {
        uuid::Uuid::parse_str(s)
            .map(|u| Self(u.hyphenated().to_string()))
            .map_err(|_| InvalidSessionId(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for SessionId {
    type Error = InvalidSessionId;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::parse(&s)
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> Self {
        id.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a UUID: {0:?}")]
pub struct InvalidSessionId(pub String);

/// The id Claude Code gave a `can_use_tool` request; the answer must carry it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(pub String);

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Claude Code's built-in tools that an agent may be given (`--tools`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum BuiltinTool {
    Read,
    Grep,
    Glob,
    Edit,
    Write,
    Bash,
    WebSearch,
    WebFetch,
}

impl BuiltinTool {
    /// Every one. The hook's judge matches them exhaustively, so a new one can't go unjudged.
    pub const ALL: [BuiltinTool; 8] = [
        BuiltinTool::Read,
        BuiltinTool::Grep,
        BuiltinTool::Glob,
        BuiltinTool::Edit,
        BuiltinTool::Write,
        BuiltinTool::Bash,
        BuiltinTool::WebSearch,
        BuiltinTool::WebFetch,
    ];

    pub const fn from_configurable(tool: ConfigurableTool) -> Self {
        match tool {
            ConfigurableTool::Bash => Self::Bash,
            ConfigurableTool::Edit => Self::Edit,
            ConfigurableTool::Write => Self::Write,
            ConfigurableTool::WebSearch => Self::WebSearch,
            ConfigurableTool::WebFetch => Self::WebFetch,
        }
    }

    pub const fn as_configurable(self) -> Option<ConfigurableTool> {
        match self {
            Self::Bash => Some(ConfigurableTool::Bash),
            Self::Edit => Some(ConfigurableTool::Edit),
            Self::Write => Some(ConfigurableTool::Write),
            Self::WebSearch => Some(ConfigurableTool::WebSearch),
            Self::WebFetch => Some(ConfigurableTool::WebFetch),
            Self::Read | Self::Grep | Self::Glob => None,
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            BuiltinTool::Read => "Read",
            BuiltinTool::Grep => "Grep",
            BuiltinTool::Glob => "Glob",
            BuiltinTool::Edit => "Edit",
            BuiltinTool::Write => "Write",
            BuiltinTool::Bash => "Bash",
            BuiltinTool::WebSearch => "WebSearch",
            BuiltinTool::WebFetch => "WebFetch",
        }
    }
}

/// The name our MCP server has in `--mcp-config`, and so in every tool's rule.
pub const MCP_SERVER: &str = "armageddon";

/// The tools `armctl mcp` serves. Their names use underscores: Claude Code turns a dot into `_`,
/// and permission rules match the turned name. None of them approves anything (I1, I6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTool {
    EventsSearch,
    EventsGet,
    WorkstreamGet,
    WorkstreamNote,
    BridgeRequest,
    PinSet,
    ProposeAction,
    WithdrawProposal,
    AskUser,
    WithdrawQuestion,
    SpawnSubagent,
    ProposeSubagent,
    ProposeAddFolder,
    ProposeGuideline,
    ProposePromise,
    ProposeGitPush,
    ProposeArchiveWorkstream,
    ProposeRenameWorkstream,
    ProposeWorkstreamGroup,
    ProposeUnlinkEvents,
    ProposeRouting,
    UpdateWorkstreamProposal,
    WithdrawWorkstreamProposal,
    MergeWorkstreamProposals,
    FindRelatedEvents,
    FindRelated,
    ReviewGet,
    ReviewEdit,
}

impl McpTool {
    pub const ALL: [McpTool; 28] = [
        McpTool::EventsSearch,
        McpTool::EventsGet,
        McpTool::WorkstreamGet,
        McpTool::WorkstreamNote,
        McpTool::BridgeRequest,
        McpTool::PinSet,
        McpTool::ProposeAction,
        McpTool::WithdrawProposal,
        McpTool::AskUser,
        McpTool::WithdrawQuestion,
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
        McpTool::ProposeRouting,
        McpTool::UpdateWorkstreamProposal,
        McpTool::WithdrawWorkstreamProposal,
        McpTool::MergeWorkstreamProposals,
        McpTool::FindRelatedEvents,
        McpTool::FindRelated,
        McpTool::ReviewGet,
        McpTool::ReviewEdit,
    ];

    /// The name `armctl mcp` gives the tool.
    pub fn name(self) -> &'static str {
        match self {
            McpTool::EventsSearch => "events_search",
            McpTool::EventsGet => "events_get",
            McpTool::WorkstreamGet => "workstream_get",
            McpTool::WorkstreamNote => "workstream_note",
            McpTool::BridgeRequest => "bridge_request",
            McpTool::PinSet => "pin_set",
            McpTool::ProposeAction => "propose_action",
            McpTool::WithdrawProposal => "withdraw_proposal",
            McpTool::AskUser => "ask_user",
            McpTool::WithdrawQuestion => "withdraw_question",
            McpTool::SpawnSubagent => "spawn_subagent",
            McpTool::ProposeSubagent => "propose_subagent",
            McpTool::ProposeAddFolder => "propose_add_folder",
            McpTool::ProposeGuideline => "propose_guideline",
            McpTool::ProposePromise => "propose_promise",
            McpTool::ProposeGitPush => "propose_git_push",
            McpTool::ProposeArchiveWorkstream => "propose_archive_workstream",
            McpTool::ProposeRenameWorkstream => "propose_rename_workstream",
            McpTool::ProposeWorkstreamGroup => "propose_workstream_group",
            McpTool::ProposeUnlinkEvents => "propose_unlink_events",
            McpTool::ProposeRouting => "propose_routing",
            McpTool::UpdateWorkstreamProposal => "update_workstream_proposal",
            McpTool::WithdrawWorkstreamProposal => "withdraw_workstream_proposal",
            McpTool::MergeWorkstreamProposals => "merge_workstream_proposals",
            McpTool::FindRelatedEvents => "find_related_events",
            McpTool::FindRelated => "find_related",
            McpTool::ReviewGet => "review_get",
            McpTool::ReviewEdit => "review_edit",
        }
    }

    /// The tool as Claude Code names it in rules and on the wire.
    pub fn rule(self) -> String {
        format!("mcp__{MCP_SERVER}__{}", self.name())
    }
}

/// Token counts, from a message's or a run's `usage`. Missing counts are zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
}

/// The end of a turn: Claude Code's `result` message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunResult {
    /// `success`, `error_during_execution`, and others Claude Code may add.
    pub subtype: String,
    pub is_error: bool,
    pub errors: Vec<String>,
    pub cost_usd: Option<f64>,
    pub usage: Usage,
    pub num_turns: Option<u64>,
    pub session_id: Option<String>,
    pub structured_output: Option<Value>,
    /// The final text, when there is one.
    pub result: Option<String>,
    pub permission_denials: Vec<Value>,
    /// Why the session couldn't start (`sandbox_required_unavailable` on a host without the
    /// sandbox).
    pub startup_failure_reason: Option<String>,
    /// The models it used, as `modelUsage` names them (`claude-haiku-5-5`).
    #[serde(default)]
    pub models: Vec<String>,
    /// The HTTP status of the API request that failed the turn.
    #[serde(default)]
    pub api_error_status: Option<u64>,
}

impl RunResult {
    /// Claude Code says `success` for an API error too, with `is_error`.
    pub fn failed(&self) -> bool {
        self.is_error || self.subtype != "success"
    }

    /// What a failed turn says about itself, word for word, the most telling first. A usage
    /// limit, a rejected key and an overload are told in `result`, the rest in `errors`.
    pub fn reasons(&self) -> Vec<String> {
        let mut said: Vec<_> = self.result.iter().chain(&self.errors).cloned().collect();
        said.retain(|s| !s.trim().is_empty());
        if let Some(status) = self.api_error_status
            && said.is_empty()
        {
            said.push(format!("API Error: {status}"));
        }
        said
    }
}

/// A tool call waiting for the host's answer (`can_use_tool`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub request_id: RequestId,
    pub tool_use_id: Option<String>,
    pub tool_name: String,
    pub display_name: Option<String>,
    pub input: Value,
    /// The path Claude Code asks about, if any.
    pub blocked_path: Option<String>,
    pub reason: Option<String>,
    /// What kind of reason Claude Code gives (`decision_reason_type`).
    #[serde(default)]
    pub reason_type: Option<String>,
}

/// The host's answer to a [`PermissionRequest`]. It allows or refuses one tool call; it
/// can't approve an action (I6), and it can't change Claude Code's permission rules:
/// there is no way to send `updatedPermissions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum PermissionAnswer {
    /// Run this call once, with the input it asked for.
    AllowOnce,
    /// Refuse it. The model is given `message` word for word.
    Deny { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub status: String,
}

/// What a session reports, in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgentEvent {
    Init {
        session_id: String,
        model: String,
        tools: Vec<String>,
        mcp_servers: Vec<McpServerStatus>,
        version: String,
    },
    /// A piece of text as it streams.
    TextDelta {
        text: String,
    },
    /// A whole text block of the assistant's.
    Text {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Value,
        is_error: bool,
    },
    PermissionRequest(PermissionRequest),
    /// Claude Code withdrew a request (the turn was interrupted, or ended); it can no
    /// longer be answered.
    PermissionCancelled {
        request_id: RequestId,
    },
    /// Claude Code compacted the session context (`/compact` or auto-compact).
    Compacted {
        trigger: String,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
        duration_ms: Option<u64>,
    },
    /// One assistant message's usage, for live cost.
    Usage(Usage),
    Result(RunResult),
    /// A line of stderr, or a stdout line that isn't JSON.
    Diagnostic {
        line: String,
    },
    /// The process has ended. Always the last event.
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
}

/// What a runtime can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeCaps {
    pub resume: bool,
    pub permission_host: bool,
    pub structured_output: bool,
    pub hooks: bool,
    pub mcp: bool,
    pub partial_text: bool,
    pub open_live: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_canonical_uuids() {
        let id = SessionId::parse("6B7B1D2E-3C4D-4E5F-8A9B-0C1D2E3F4A5B").unwrap();
        assert_eq!(id.as_str(), "6b7b1d2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b");
        assert!(SessionId::parse("not-a-uuid").is_err());
        let r = SessionId::random();
        assert_eq!(SessionId::parse(r.as_str()).unwrap(), r);
    }

    #[test]
    fn mcp_rules_use_underscores() {
        assert_eq!(
            McpTool::EventsSearch.rule(),
            "mcp__armageddon__events_search"
        );
        for t in McpTool::ALL {
            assert!(!t.name().contains('.'), "{t:?}");
            assert!(t.rule().starts_with("mcp__armageddon__"));
        }
    }
}
