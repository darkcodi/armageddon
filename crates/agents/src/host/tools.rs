//! A run's tools: the [`ToolHost`] the launcher serves for each run (`Server::new`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{mpsc, oneshot};

use super::asks::RunAsk;
use super::store::HostSessionId;
use crate::mcp::catalogue::{
    AskUser, BridgeRequest, EventsGet, EventsSearch, FindRelated, FindRelatedEvents,
    MergeWorkstreamProposals, PinSet, ProposeAction, ProposeAddFolder, ProposeArchiveWorkstream,
    ProposeGitPush, ProposeGuideline, ProposePromise, ProposeRenameWorkstream, ProposeRouting,
    ProposeSubagent, ProposeUnlinkEvents, ProposeWorkstreamGroup, ReviewEdit, ReviewGet,
    SpawnSubagent, UpdateWorkstreamProposal, WithdrawProposal, WithdrawWorkstreamProposal,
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

/// Maximum successful write calls remembered by a single run.
pub const MAX_EFFECTS: usize = 256;

impl HostRun {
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

/// What the daemon does for a run's tools.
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
    fn bridge_request(
        &self,
        run: &HostRun,
        key: CallKey,
        request: armageddon_proto::RequestId,
        a: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>>;
    fn pin_set(&self, run: &HostRun, key: CallKey, a: PinSet) -> BoxFuture<'_, ToolResult<Done>>;
    fn propose_action(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>>;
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
    fn spawn_subagent(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: SpawnSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "spawn_subagent is not supported by this host."
            ))))
        })
    }
    fn propose_subagent(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_subagent is not supported by this host."
            ))))
        })
    }
    fn propose_add_folder(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeAddFolder,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_add_folder is not supported by this host."
            ))))
        })
    }
    fn propose_guideline(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeGuideline,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_guideline is not supported by this host."
            ))))
        })
    }
    fn propose_promise(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposePromise,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_promise is not supported by this host."
            ))))
        })
    }
    fn propose_git_push(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeGitPush,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_git_push is not supported by this host."
            ))))
        })
    }
    fn propose_archive_workstream(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeArchiveWorkstream,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_archive_workstream is not supported by this host."
            ))))
        })
    }
    fn propose_rename_workstream(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeRenameWorkstream,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_rename_workstream is not supported by this host."
            ))))
        })
    }
    fn propose_workstream_group(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeWorkstreamGroup,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_workstream_group is not supported by this host."
            ))))
        })
    }
    fn propose_unlink_events(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeUnlinkEvents,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_unlink_events is not supported by this host."
            ))))
        })
    }
    fn propose_routing(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ProposeRouting,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_routing is not supported by this host."
            ))))
        })
    }
    fn update_workstream_proposal(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: UpdateWorkstreamProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "update_workstream_proposal is not supported by this host."
            ))))
        })
    }
    fn withdraw_workstream_proposal(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: WithdrawWorkstreamProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "withdraw_workstream_proposal is not supported by this host."
            ))))
        })
    }
    fn merge_workstream_proposals(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: MergeWorkstreamProposals,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "merge_workstream_proposals is not supported by this host."
            ))))
        })
    }
    fn find_related_events(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: FindRelatedEvents,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "find_related_events is not supported by this host."
            ))))
        })
    }
    fn find_related(&self, _run: &HostRun, _a: FindRelated) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "find_related is not supported by this host."
            ))))
        })
    }
    fn review_get(&self, _run: &HostRun, _a: ReviewGet) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "review_get is not supported by this host."
            ))))
        })
    }
    fn review_edit(
        &self,
        _run: &HostRun,
        _key: CallKey,
        _a: ReviewEdit,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "review_edit is not supported by this host."
            ))))
        })
    }
    fn dropped(&self, run: &HostRun, tool: McpTool, key: Option<CallKey>);

    fn dynamic_tools(&self) -> Vec<crate::mcp::DynamicToolSpec> {
        Vec::new()
    }
}

/// The host's [`ToolHost`]: one for every run, each known by its [`RunRef`] while it runs.
pub struct HostTools {
    runs: Mutex<HashMap<RunRef, (HostRun, mpsc::UnboundedSender<RunAsk>)>>,
    daemon: Arc<dyn DaemonTools>,
}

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

    /// Updates the active turn source for a running session (e.g. when a user message or
    /// event-driven wake arrives mid-run).
    pub fn set_turn_source(&self, run: &RunRef, source: crate::mcp::TurnSource) {
        if let Some((hr, _)) = self.lock().get_mut(run) {
            hr.record.turn_source = source;
        }
    }

    fn get(&self, run: &RunRef) -> Result<HostRun, ToolError> {
        self.lock()
            .get(run)
            .map(|r| r.0.clone())
            .ok_or(ToolError::Unavailable)
    }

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
        self.to_task(run, |reply| RunAsk::Bridge(Box::new(a), key, reply))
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
        self.to_task(run, |reply| RunAsk::Question(Box::new(a), key, reply))
    }

    fn spawn_subagent(
        &self,
        run: &RunRef,
        key: CallKey,
        a: SpawnSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.spawn_subagent(&run?, key, a).await })
    }

    fn propose_subagent(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_subagent(&run?, key, a).await })
    }

    fn propose_add_folder(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeAddFolder,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_add_folder(&run?, key, a).await })
    }

    fn propose_guideline(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeGuideline,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_guideline(&run?, key, a).await })
    }

    fn propose_promise(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposePromise,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_promise(&run?, key, a).await })
    }

    fn propose_git_push(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeGitPush,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_git_push(&run?, key, a).await })
    }

    fn propose_archive_workstream(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeArchiveWorkstream,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_archive_workstream(&run?, key, a).await })
    }

    fn propose_rename_workstream(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeRenameWorkstream,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_rename_workstream(&run?, key, a).await })
    }

    fn propose_workstream_group(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeWorkstreamGroup,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_workstream_group(&run?, key, a).await })
    }

    fn propose_unlink_events(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeUnlinkEvents,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_unlink_events(&run?, key, a).await })
    }

    fn propose_routing(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeRouting,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.propose_routing(&run?, key, a).await })
    }

    fn update_workstream_proposal(
        &self,
        run: &RunRef,
        key: CallKey,
        a: UpdateWorkstreamProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.update_workstream_proposal(&run?, key, a).await })
    }

    fn withdraw_workstream_proposal(
        &self,
        run: &RunRef,
        key: CallKey,
        a: WithdrawWorkstreamProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move {
            self.daemon
                .withdraw_workstream_proposal(&run?, key, a)
                .await
        })
    }

    fn merge_workstream_proposals(
        &self,
        run: &RunRef,
        key: CallKey,
        a: MergeWorkstreamProposals,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.merge_workstream_proposals(&run?, key, a).await })
    }

    fn find_related_events(
        &self,
        run: &RunRef,
        key: CallKey,
        a: FindRelatedEvents,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.find_related_events(&run?, key, a).await })
    }

    fn find_related(&self, run: &RunRef, a: FindRelated) -> BoxFuture<'_, ToolResult<Data>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.find_related(&run?, a).await })
    }

    fn review_get(&self, run: &RunRef, a: ReviewGet) -> BoxFuture<'_, ToolResult<Data>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.review_get(&run?, a).await })
    }

    fn review_edit(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ReviewEdit,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let run = self.get(run);
        Box::pin(async move { self.daemon.review_edit(&run?, key, a).await })
    }

    fn dropped(&self, run: &RunRef, tool: McpTool, key: Option<CallKey>) {
        if let Ok(run) = self.get(run) {
            self.daemon.dropped(&run, tool, key);
        }
    }

    fn dynamic_tools(&self) -> Vec<crate::mcp::DynamicToolSpec> {
        self.daemon.dynamic_tools()
    }
}
