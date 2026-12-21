//! What a run needs besides its permit: the endpoint serving its tools, and the
//! `--mcp-config` file naming it.

use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;

use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::local_api::tools::ToolPolicy;

use super::store::HostSessionId;
use crate::mcp::endpoint::ParentPid;
use crate::mcp::{RunRef, ToolHost};
use crate::model::{AgentKind, SessionId, SubagentCapability};
use crate::runtime::BoxFuture;
use crate::spec::HookCommand;

/// The run a launch is for.
#[derive(Clone)]
pub struct LaunchFor {
    pub session: HostSessionId,
    pub claude: SessionId,
    pub kind: AgentKind,
    pub capability: SubagentCapability,
    pub workstream: Option<WorkstreamId>,
    pub cwd: PathBuf,
    pub write_dirs: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub tool_policy: ToolPolicy,
    pub active_mcps: Vec<String>,
    /// Whether the run resumes Claude Code's session.
    pub resumed: bool,
    /// The run, as its endpoint's server names it.
    pub run: RunRef,
    /// What the endpoint serves: `Server::new(tools, run, bounds)`.
    pub tools: Arc<dyn ToolHost>,
}

impl std::fmt::Debug for LaunchFor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchFor")
            .field("session", &self.session)
            .field("claude", &self.claude)
            .field("kind", &self.kind)
            .field("capability", &self.capability)
            .field("workstream", &self.workstream)
            .field("cwd", &self.cwd)
            .field("resumed", &self.resumed)
            .field("run", &self.run)
            .finish_non_exhaustive()
    }
}

/// A run's launch: kept for as long as its process runs, and dropped once it has exited.
pub struct Launch {
    pub mcp_config: PathBuf,
    pub hook: Option<HookCommand>,
    pub write_dirs: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub tool_policy: ToolPolicy,
    pub active_mcps: Vec<String>,
    pub api_socket: Option<PathBuf>,
    pub parent: Option<ParentPid>,
    pub ended: BoxFuture<'static, crate::mcp::endpoint::End>,
    pub keep: Box<dyn Any + Send>,
}

impl std::fmt::Debug for Launch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launch")
            .field("mcp_config", &self.mcp_config)
            .field("hook", &self.hook)
            .finish_non_exhaustive()
    }
}

pub trait Launcher: Send + Sync {
    fn launch(&self, run: LaunchFor) -> BoxFuture<'_, Result<Launch, String>>;
}
