//! A run's tools: the [`ToolHost`] the launcher serves for each run (`Server::new`).
//!
//! The host answers what its own record settles:
//! - [`ToolHost::run`]: the record of a run under way, from the session's; a run that has
//!   ended serves nothing;
//! - `propose_action`'s workstream: the run's, whatever the model wrote. A loose run's
//!   proposal is filed loose.
//!
//! - `ask_user` and `bridge_request`: the session's task, the only writer of its record,
//!   which keeps the question or the wait before the agent hears of it.
//!
//! Every other tool goes to the daemon's [`DaemonTools`] unchanged, with the run as the
//! host knows it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{mpsc, oneshot};

use super::asks::RunAsk;
use super::store::HostSessionId;
use crate::mcp::catalogue::{
    AskUser, BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, WithdrawProposal,
    WorkstreamGet, WorkstreamNote,
};
use crate::mcp::host::ToolResult;
use crate::mcp::{CallKey, Data, Done, RunRecord, RunRef, ToolError, ToolHost};
use crate::model::McpTool;
use crate::runtime::BoxFuture;

/// A run under way: its session, its id, and the daemon's record of it.
#[derive(Debug, Clone)]
pub struct HostRun {
    pub(super) effects: Arc<Mutex<HashMap<CallKey, Done>>>,
    pub session: HostSessionId,
    pub run: RunRef,
    pub record: RunRecord,
}

/// Maximum successful note and proposal calls remembered by a single run.
pub const MAX_EFFECTS: usize = 256;

impl HostRun {
    /// Called inside the daemon's serial writer job. The small replies (ids and
    /// revisions) live with this run. Never evict while a repeat is possible.
    pub fn once(&self, key: CallKey, write: impl FnOnce() -> ToolResult<Done>) -> ToolResult<Done> {
        let mut effects = self.effects.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(done) = effects.get(&key) {
            return Ok(done.clone());
        }
        if effects.len() >= MAX_EFFECTS {
            return Err(ToolError::Refused(Data::from(serde_json::json!(
                "Too many writes in one run."
            ))));
        }
        let done = write()?;
        effects.insert(key, done.clone());
        Ok(done)
    }
}

/// What the daemon does for a run's tools (M6-host-wire): [`ToolHost`]'s methods, each
/// given the run as the host knows it. Its contract is [`ToolHost`]'s. `ask_user` is the
/// host's own.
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
    fn new_request(&self) -> ToolResult<armageddon_proto::RequestId>;
    /// Sends the request and answers once it is kept, never after the bridge answers: the
    /// answer comes later, through [`super::Host::bridge_answered`] with the call's key.
    fn bridge_request(
        &self,
        run: &HostRun,
        key: CallKey,
        request: armageddon_proto::RequestId,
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
    /// Withdraws a pending or stale proposal that is no longer appropriate.
    fn withdraw_proposal(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: WithdrawProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "withdraw_proposal is not supported by this host."
            ))))
        })
    }
    fn dropped(&self, run: &HostRun, tool: McpTool, key: Option<CallKey>);

    /// Dynamic bridge tools synthesized from connected bridges' `Hello` declarations.
    fn dynamic_tools(&self) -> Vec<crate::mcp::DynamicToolSpec> {
        Vec::new()
    }
}

/// The host's [`ToolHost`]: one for every run, each known by its [`RunRef`] while it runs.
pub struct HostTools {
    runs: Mutex<HashMap<RunRef, (HostRun, mpsc::UnboundedSender<RunAsk>)>>,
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

    fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<RunRef, (HostRun, mpsc::UnboundedSender<RunAsk>)>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serves `run` until the answer is dropped; its session's task reads `task`.
    pub(super) fn serve(
        self: &Arc<Self>,
        run: HostRun,
        task: mpsc::UnboundedSender<RunAsk>,
    ) -> Serving {
        let r = run.run.clone();
        self.lock().insert(r.clone(), (run, task));
        Serving {
            tools: Arc::clone(self),
            run: r,
        }
    }

    fn get(&self, run: &RunRef) -> Result<HostRun, ToolError> {
        // The server reads `run` first, so this misses only a run that ended meanwhile.
        self.lock()
            .get(run)
            .map(|r| r.0.clone())
            .ok_or(ToolError::Unavailable)
    }

    /// Hands the call to the run's task, and answers what it answers. A run that ended
    /// meanwhile answers `Unavailable`.
    fn to_task(
        &self,
        run: &RunRef,
        make: impl FnOnce(oneshot::Sender<ToolResult<Done>>) -> RunAsk,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let task = self.lock().get(run).map(|r| r.1.clone());
        let (tx, rx) = oneshot::channel();
        let sent = task.is_some_and(|t| t.send(make(tx)).is_ok());
        Box::pin(async move {
            if !sent {
                return Err(ToolError::Unavailable);
            }
            rx.await.unwrap_or(Err(ToolError::Unavailable))
        })
    }
    /// The daemon, for a `bridge_request` the task has kept the wait of.
    pub(super) fn daemon(&self) -> Arc<dyn DaemonTools> {
        Arc::clone(&self.daemon)
    }
}

impl ToolHost for HostTools {
    fn run(&self, run: &RunRef) -> BoxFuture<'_, Option<RunRecord>> {
        let r = self.lock().get(run).map(|r| r.0.record.clone());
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
        self.to_task(run, |tx| RunAsk::Bridge(Box::new(a), key, tx))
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

    fn withdraw_proposal(
        &self,
        run: &RunRef,
        key: CallKey,
        a: WithdrawProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.withdraw_proposal(&run?, key, a).await })
    }

    fn ask_user(&self, run: &RunRef, key: CallKey, a: AskUser) -> BoxFuture<'_, ToolResult<Done>> {
        self.to_task(run, |tx| RunAsk::Question(Box::new(a), key, tx))
    }

    fn dynamic_tools(&self) -> Vec<crate::mcp::DynamicToolSpec> {
        self.daemon.dynamic_tools()
    }

    fn dropped(&self, run: &RunRef, tool: McpTool, key: Option<CallKey>) {
        if let Ok(run) = self.get(run) {
            self.daemon.dropped(&run, tool, key);
        }
    }
}
