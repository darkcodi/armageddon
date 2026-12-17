//! MCP authority is checked again against the session on disk, in the
//! same store job as the effect. Only the executor carries a proposal.

use std::sync::Arc;

use armageddon_agents::McpTool;
use armageddon_agents::host::{BridgeWait, DaemonTools, HostRun, Reasked, Requests, SessionRecord};
use armageddon_agents::mcp::catalogue::{
    BridgeRequest, Check, EventsGet, EventsSearch, PinSet, ProposeAction, WorkstreamGet,
    WorkstreamNote, tools_for,
};
use armageddon_agents::mcp::host::ToolResult;
use armageddon_agents::mcp::{CallKey, Data, Done, DoneWords, Proposes, ToolError};
use armageddon_agents::playbook::reply::REPLY_KINDS;
use armageddon_agents::runtime::BoxFuture;
use armageddon_core::clock::Clock;
use armageddon_core::store::{CallError, Store};
use armageddon_proto::ids::OpaqueId;
use armageddon_proto::local_api::dev::{DevContext, DevPropose, Target};
use armageddon_proto::local_api::proposals::{GetProposal, Provenance, Source};
use armageddon_proto::local_api::{NoticeKind, StateName};
use serde_json::{Value, json};

use crate::changes::Queued;
use crate::executor::Executor;
use crate::links::Links;
use crate::payload::Payloads;
use crate::store::StoreHandle;

#[derive(Clone)]
pub(super) struct Tools {
    pub store: StoreHandle,
    pub links: Arc<Links>,
    pub executor: Arc<Executor>,
    pub clock: Arc<dyn Clock>,
}

fn unavailable<T>(_: T) -> ToolError {
    ToolError::Unavailable
}
fn data<T: serde::Serialize + ?Sized>(value: &T) -> ToolResult<Data> {
    Data::new(value).map_err(unavailable)
}
fn invalid(reason: impl AsRef<str>) -> ToolError {
    data(reason.as_ref()).map_or(ToolError::Unavailable, ToolError::Invalid)
}
fn refused(reason: &str) -> ToolError {
    data(reason).map_or(ToolError::Unavailable, ToolError::Refused)
}
fn call_error(e: CallError) -> ToolError {
    match e {
        CallError::Refused(e) => data(&e).map_or(ToolError::Unavailable, ToolError::Invalid),
        _ => ToolError::Unavailable,
    }
}

fn live(s: &Store, run: &HostRun, tool: McpTool) -> ToolResult<SessionRecord> {
    if !s
        .run_of(&run.run.0)
        .map_err(unavailable)?
        .is_some_and(|r| r.open && r.session == run.session)
    {
        return Err(ToolError::Unavailable);
    }
    let stored = s
        .agent_session_record(&run.session)
        .map_err(unavailable)?
        .ok_or(ToolError::Unavailable)?;
    let rec = super::from_core(stored).map_err(unavailable)?;
    if rec.ended_at.is_some()
        || !run.record.live
        || rec.setup.role != run.record.role
        || rec.setup.proposes != run.record.proposes
        || rec.setup.workstream != run.record.workstream
        || !tools_for(rec.setup.role).contains(&tool)
    {
        return Err(refused("This run may not use this tool."));
    }
    Ok(rec)
}

impl Tools {
    fn job<T, F>(&self, run: &HostRun, tool: McpTool, f: F) -> BoxFuture<'_, ToolResult<T>>
    where
        T: Send + 'static,
        F: FnOnce(&Tools, &mut Store, SessionRecord) -> ToolResult<T> + Send + 'static,
    {
        let this = self.clone();
        let run = run.clone();
        Box::pin(async move {
            self.store
                .call(move |s| Ok(live(s, &run, tool).and_then(|rec| f(&this, s, rec))))
                .await
                .map_err(unavailable)?
        })
    }

    fn propose(
        &self,
        s: &mut Store,
        rec: SessionRecord,
        key: CallKey,
        a: ProposeAction,
    ) -> ToolResult<Done> {
        a.check().map_err(invalid)?;
        rec.setup
            .proposes
            .allows(rec.setup.role, &a)
            .map_err(refused)?;
        let now = self.clock.now();
        let mut packet = a.packet(Provenance::Dev, now.into());
        let mut context = DevContext::default();
        let target = match &rec.setup.proposes {
            Proposes::Any => None,
            Proposes::Reply { r#in, .. } => Some(r#in),
        };
        for source in &a.sources {
            if source.bridge != a.bridge {
                return Err(invalid("The source must name an event on this bridge."));
            }
            let e = s
                .event(&source.bridge, &source.id)
                .map_err(unavailable)?
                .filter(|row| !row.event.deleted)
                .ok_or_else(|| invalid("No such live source event."))?
                .event;
            if target.is_some()
                && rec
                    .setup
                    .thread
                    .as_ref()
                    .is_none_or(|t| t.bridge != source.bridge || t.subject != e.subject)
            {
                return Err(refused("The source belongs to another thread."));
            }
            if target == Some(&e.id)
                && (!REPLY_KINDS.contains(&e.kind.as_str())
                    || e.actor.as_ref().is_some_and(|a| a.is_me))
            {
                return Err(refused("This message cannot be answered."));
            }
            packet.sources.push(Source {
                r#ref: Some(e.subject),
                bridge: Some(source.bridge.clone()),
                label: e.kind.to_string(),
                note: None,
                at: Some(e.occurred_at),
                url: e.url,
            });
            context.events.push(e.id);
        }
        if target.is_some_and(|id| !context.events.contains(id)) {
            return Err(invalid("Include the message being answered in sources."));
        }
        let params = DevPropose {
            key: OpaqueId::try_from(key.as_str()).map_err(unavailable)?,
            workstream: Target::None,
            bridge: a.bridge,
            kind: a.kind,
            payload: Value::Object(a.payload),
            packet: Box::new(packet),
            context,
            cause: None,
        };
        let check = Payloads::new(self.links.clone());
        let (made, executed) = s
            .propose_as_agent(&rec.id, &params, check.as_ref(), now)
            .map_err(call_error)?;
        self.executor.carry(executed);
        let changes = self.links.changes();
        if made.created || made.revised {
            changes.proposals();
        }
        if made.created
            && s.proposal(&GetProposal {
                id: made.proposal.clone(),
            })
            .is_ok_and(|p| p.brief.state.name() == StateName::CountingDown)
        {
            changes.notice(Queued {
                at: now.into(),
                what: NoticeKind::CountdownStarted,
                proposal: made.proposal.clone(),
            });
        }
        Ok(Done {
            words: if made.revised {
                DoneWords::ProposalRevised
            } else {
                DoneWords::ProposalSaved
            },
            data: data(&json!({"proposal":made.proposal,"revision":made.revision}))?,
        })
    }
}

impl DaemonTools for Tools {
    fn propose_action(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.job(run, McpTool::ProposeAction, move |this, s, rec| {
            this.propose(s, rec, key, a)
        })
    }
    fn events_search(&self, _: &HostRun, _: EventsSearch) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async { Err(ToolError::Unavailable) })
    }
    fn events_get(&self, _: &HostRun, _: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async { Err(ToolError::Unavailable) })
    }
    fn workstream_get(&self, _: &HostRun, _: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async { Err(ToolError::Unavailable) })
    }
    fn workstream_note(
        &self,
        _: &HostRun,
        _: CallKey,
        _: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async { Err(ToolError::Unavailable) })
    }
    fn bridge_request(
        &self,
        _: &HostRun,
        _: CallKey,
        _: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async { Err(ToolError::Unavailable) })
    }
    fn pin_set(&self, _: &HostRun, _: CallKey, _: PinSet) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async { Err(ToolError::Unavailable) })
    }
    fn dropped(&self, _: &HostRun, tool: McpTool, _: Option<CallKey>) {
        tracing::debug!(?tool, "agent tool call interrupted");
    }
}

impl Requests for Tools {
    fn reask(&self, _: SessionRecord, _: BridgeWait) -> BoxFuture<'_, Reasked> {
        Box::pin(async { Reasked::Lost })
    }
}
