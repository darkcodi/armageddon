//! A run's tools: the [`ToolHost`] the launcher serves for each run (`Server::new`).
//!
//! The host answers what its own record settles:
//! - [`ToolHost::run`]: the record of a run under way, from the session's; a run that has
//!   ended serves nothing;
//! - `propose_action`'s workstream: the run's, whatever the model wrote. A loose run's
//!   proposal is filed loose.
//!
//! Every other tool goes to the daemon's [`DaemonTools`] unchanged, with the run as the
//! host knows it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::store::HostSessionId;
use crate::mcp::catalogue::{
    AskUser, BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, WorkstreamGet,
    WorkstreamNote,
};
use crate::mcp::host::ToolResult;
use crate::mcp::{CallKey, Data, Done, RunRecord, RunRef, ToolError, ToolHost};
use crate::model::McpTool;
use crate::runtime::BoxFuture;

/// A run under way: its session, its id, and the daemon's record of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRun {
    pub session: HostSessionId,
    pub run: RunRef,
    pub record: RunRecord,
}

/// What the daemon does for a run's tools (M6-host-wire): [`ToolHost`]'s methods, each
/// given the run as the host knows it. Its contract is [`ToolHost`]'s.
pub trait DaemonTools: Send + Sync {
    fn events_search(&self, run: &HostRun, a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>>;
    fn events_get(&self, run: &HostRun, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>>;
    fn workstream_get(&self, run: &HostRun, a: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>>;
    fn workstream_note(
        &self,
        run: &HostRun,
        key: CallKey,
        a: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>>;
    fn bridge_request(
        &self,
        run: &HostRun,
        key: CallKey,
        a: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>>;
    fn pin_set(&self, run: &HostRun, key: CallKey, a: PinSet) -> BoxFuture<'_, ToolResult<Done>>;
    /// The proposal, its workstream already the run's. A second from the same session, of
    /// the same kind and target, while the first is pending, revises it: one card.
    fn propose_action(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>>;
    fn ask_user(&self, run: &HostRun, key: CallKey, a: AskUser) -> BoxFuture<'_, ToolResult<Done>>;
    fn dropped(&self, run: &HostRun, tool: McpTool, key: Option<CallKey>);
}

/// The host's [`ToolHost`]: one for every run, each known by its [`RunRef`] while it runs.
pub struct HostTools {
    runs: Mutex<HashMap<RunRef, HostRun>>,
    daemon: Arc<dyn DaemonTools>,
}

/// A run's place in [`HostTools`]: dropped as the run ends, so it serves nothing more.
pub(super) struct Serving {
    tools: Arc<HostTools>,
    run: RunRef,
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.tools.lock().remove(&self.run);
    }
}

impl HostTools {
    pub fn new(daemon: Arc<dyn DaemonTools>) -> Self {
        Self {
            runs: Mutex::default(),
            daemon,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<RunRef, HostRun>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serves `run` until the answer is dropped.
    pub(super) fn serve(self: &Arc<Self>, run: HostRun) -> Serving {
        let r = run.run.clone();
        self.lock().insert(r.clone(), run);
        Serving {
            tools: Arc::clone(self),
            run: r,
        }
    }

    fn get(&self, run: &RunRef) -> Result<HostRun, ToolError> {
        // The server reads `run` first, so this misses only a run that ended meanwhile.
        self.lock().get(run).cloned().ok_or(ToolError::Unavailable)
    }
}

impl ToolHost for HostTools {
    fn run(&self, run: &RunRef) -> BoxFuture<'_, Option<RunRecord>> {
        let r = self.lock().get(run).map(|r| r.record.clone());
        Box::pin(async move { r })
    }

    fn events_search(&self, run: &RunRef, a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.events_search(&run?, a).await })
    }

    fn events_get(&self, run: &RunRef, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.events_get(&run?, a).await })
    }

    fn workstream_get(&self, run: &RunRef, a: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.workstream_get(&run?, a).await })
    }

    fn workstream_note(
        &self,
        run: &RunRef,
        key: CallKey,
        a: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.workstream_note(&run?, key, a).await })
    }

    fn bridge_request(
        &self,
        run: &RunRef,
        key: CallKey,
        a: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.bridge_request(&run?, key, a).await })
    }

    fn pin_set(&self, run: &RunRef, key: CallKey, a: PinSet) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.pin_set(&run?, key, a).await })
    }

    fn propose_action(
        &self,
        run: &RunRef,
        key: CallKey,
        mut a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move {
            let run = run?;
            // Filed where the run's record says, never where the model said.
            a.workstream = run
                .record
                .workstream
                .as_ref()
                .map(|w| w.as_str().to_owned());
            self.daemon.propose_action(&run, key, a).await
        })
    }

    fn ask_user(&self, run: &RunRef, key: CallKey, a: AskUser) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.ask_user(&run?, key, a).await })
    }

    fn dropped(&self, run: &RunRef, tool: McpTool, key: Option<CallKey>) {
        if let Ok(run) = self.get(run) {
            self.daemon.dropped(&run, tool, key);
        }
    }
}
