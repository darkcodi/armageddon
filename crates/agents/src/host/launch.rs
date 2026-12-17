//! What a run needs besides its permit: the endpoint serving its tools, and the
//! `--mcp-config` file naming it. The daemon's [`Launcher`] makes them (M6-host-wire);
//! tests use [`super::memory::FakeLauncher`].

use std::any::Any;
use std::path::PathBuf;

use std::sync::Arc;

use armageddon_proto::local_api::ids::WorkstreamId;

use super::store::HostSessionId;
use crate::mcp::endpoint::ParentPid;
use crate::mcp::{RunRef, ToolHost};
use crate::model::{Role, SessionId};
use crate::runtime::BoxFuture;
use crate::spec::HookCommand;

/// The run a launch is for.
#[derive(Clone)]
pub struct LaunchFor {
    pub session: HostSessionId,
    pub claude: SessionId,
    pub role: Role,
    pub workstream: Option<WorkstreamId>,
    pub cwd: PathBuf,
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
            .field("role", &self.role)
            .field("workstream", &self.workstream)
            .field("cwd", &self.cwd)
            .field("resumed", &self.resumed)
            .field("run", &self.run)
            .finish_non_exhaustive()
    }
}

/// A run's launch: kept for as long as its process runs, and dropped once it has exited.
pub struct Launch {
    /// The `--mcp-config` file: absolute, and the only place the endpoint's secret is
    /// written ([`crate::spec::McpConfigFile`]).
    pub mcp_config: PathBuf,
    pub hook: Option<HookCommand>,
    /// The hook's `--worktree`, canonical, and its `--api-socket`: the driver judges an
    /// allow again with the same before it is sent.
    pub worktree: Option<PathBuf>,
    pub api_socket: Option<PathBuf>,
    /// Told the process's id once it runs: the endpoint accepts only its child.
    pub parent: Option<ParentPid>,
    /// Resolves when the endpoint fails to connect or disconnects.
    pub ended: BoxFuture<'static, crate::mcp::endpoint::End>,
    /// What serves the run's tools; dropping it ends them.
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

/// Makes a run's launch, once the run is admitted (a queued run holds no endpoint, whose
/// deadline would run while it waits).
///
/// The contract, which the daemon's launcher keeps:
/// - the endpoint's secret is never on a command line: the `--mcp-config` file holds it,
///   0600 in a fresh 0700 folder of its own ([`crate::mcp::endpoint::Endpoint::write_config`]);
/// - the file and its folder are deleted once `armctl mcp` connects, or at the endpoint's
///   deadline, and at the latest when [`Launch::keep`] is dropped;
/// - the tools it serves are the run's, from the daemon's record of it.
pub trait Launcher: Send + Sync {
    fn launch(&self, run: LaunchFor) -> BoxFuture<'_, Result<Launch, String>>;
}
