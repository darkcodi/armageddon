//! The agents' road to the daemon (plan §3.5): an MCP server that serves each role exactly
//! its tools, the per-run endpoint `armctl mcp` relays to, and the `PreToolUse` hook's
//! judge.
//!
//! ```text
//! claude ──stdio (MCP)──▶ armctl mcp ──per-run socket──▶ daemon: Server<impl ToolHost>
//! ```
//!
//! `armctl mcp` decides nothing: it relays. The server runs in the daemon, over the daemon's
//! own record of the run ([`host`]).

pub mod catalogue;
pub mod dynamic;
pub mod endpoint;
pub mod hook;
pub mod host;
pub mod provenance;
pub mod relay;
pub mod result;
pub mod rpc;
pub mod server;

pub use catalogue::{AgentPrecondition, WithdrawProposal};
pub use dynamic::{DynamicToolKind, DynamicToolSpec, tools_from_hellos};
pub use host::{
    CallKey, Data, Done, DoneWords, PlaybookPermission, Proposes, RunRecord, RunRef,
    SPAWN_PLAYBOOK_NOT_PERMITTED, SPAWN_PLAYBOOK_REQUIRED, ToolError, ToolHost, TurnSource,
};
pub use provenance::{ProvenanceCheck, RunDataProvenance};
pub use server::{Bounds, Server};
