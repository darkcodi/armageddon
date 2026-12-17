//! The `AgentRuntime` and `Inference` traits, the Claude Code driver, the roles and their
//! prompts (plan §3.5).
//!
//! No tool, permission answer or call here can approve an action (I6): a permission
//! answer allows or refuses one tool call, and nothing more.

pub mod claude;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub(crate) mod fdtree;
pub mod git;
pub mod governor;
pub mod host;
pub mod mcp;
pub mod model;
pub mod permissions;
pub mod playbook;
pub mod probe;
pub mod prompt;
pub mod roles;
pub mod runtime;
pub mod spec;
pub mod triage;

pub use model::{
    AgentEvent, BuiltinTool, McpTool, PermissionAnswer, PermissionRequest, RequestId, Role,
    RunResult, RuntimeCaps, SessionId, Usage,
};
pub use roles::{DirKind, RoleKind, RoleSpec};
pub use runtime::{
    AgentRuntime, Generated, Inference, InferenceError, RuntimeError, SessionHandle, generate,
    schema_for,
};
pub use spec::{
    Budget, HookCommand, InferenceRequest, McpConfigFile, McpServer, SessionSpec, SpecError,
};
