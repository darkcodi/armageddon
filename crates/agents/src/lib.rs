//! The `AgentRuntime` and `Inference` traits, the Claude Code driver, the agent primitives
//! (`Categorizer`, `Discovery`, `Lead`, `Subagent`), sandbox denylists, and prompts.
//!
//! No tool, permission answer or call here can approve an action (I6): a permission
//! answer allows or refuses one tool call, and nothing more.

pub mod categorizer;
pub mod claude;
pub mod discovery;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub(crate) mod fdtree;
pub mod git;
pub mod governor;
pub mod host;
pub mod lead;
pub mod mcp;
pub mod model;
pub mod permissions;
pub mod probe;
pub mod prompt;
pub mod roles;
pub mod runtime;
pub mod sandbox;
pub mod spec;
pub mod subagent;

pub use model::{
    AgentEvent, AgentKind, BuiltinTool, McpTool, PermissionAnswer, PermissionRequest, RequestId,
    RunResult, RuntimeCaps, SessionId, SubagentCapability, Usage,
};
pub use roles::{DirKind, EffectiveTools, RoleKind, RoleSpec};
pub use runtime::{
    AgentRuntime, Generated, Inference, InferenceError, RuntimeError, SessionHandle, generate,
    schema_for,
};
pub use sandbox::{CREDENTIAL_DIRS, canonical_existing, default_deny_read};
pub use spec::{HookCommand, InferenceRequest, McpConfigFile, McpServer, SessionSpec, SpecError};
