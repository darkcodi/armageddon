//! MCP authority is checked again against the session on disk, in the
//! same store job as the effect. Only the executor carries a proposal.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use armageddon_agents::McpTool;
use armageddon_agents::host::{DaemonTools, Host, HostRun, SessionRecord};
use armageddon_agents::mcp::catalogue::{
    BridgeRequest, Check, EventsGet, EventsSearch, PinSet, ProposeAction, ProposeAddFolder,
    ProposeArchiveWorkstream, ProposeGitPush, ProposePlaybook, ProposePromise, ProposeSubagent,
    ProposeUnlinkEvents, SpawnSubagent, WithdrawProposal, WorkstreamGet, WorkstreamNote, tools_for,
};
use armageddon_agents::mcp::host::{
    PlaybookPermission, SPAWN_PLAYBOOK_NOT_PERMITTED, SPAWN_PLAYBOOK_REQUIRED, ToolResult,
    TurnSource,
};
use armageddon_agents::mcp::{
    CallKey, Data, Done, DoneWords, ProvenanceCheck, RunDataProvenance, ToolError,
};
use armageddon_agents::model::AgentKind;
use armageddon_agents::runtime::BoxFuture;
use armageddon_core::clock::Clock;
use armageddon_core::store::{
    AgentsError, CallError, FETCH_AGAIN, Fetched, Missing, NewProposalPrecondition, ProposalExtras,
    PushDraft, SearchQuery, Store, StoredEvent,
};
use armageddon_core::token::mask_all;
use armageddon_proto::ids::{BranchName, CommitSha, OpaqueId};
use armageddon_proto::local_action::{GitPush, RemoteUrl, Signature};
use armageddon_proto::local_api::dev::{DevContext, DevPropose, Target};
use armageddon_proto::local_api::ids::{PlaybookId, SessionId, WorkstreamId};
use armageddon_proto::local_api::proposals::{
    Author, GetProposal, ProposalOrigin, Provenance, Source, Suggestion, UnlinkEvent,
};
use armageddon_proto::local_api::workstreams::{AddNote, GetWorkstream};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, NoticeKind, StateName};
use armageddon_proto::{
    BridgeId, CheckRequest, CheckResponse, Event, Preconditions, Ref, Timestamp,
};
use serde_json::{Map, Value, json};

use super::lead_ops::{SpawnSubagentParams, spawn_subagent_session};
use super::store::SandboxPaths;
use crate::changes::Queued;
use crate::executor::{Executor, compute_push_diff};
use crate::links::Links;
use crate::payload::Payloads;
use crate::store::StoreHandle;

const MAX_PROVENANCE_SESSIONS: usize = 256;

#[derive(Default)]
struct ProvenanceMap {
    tick: u64,
    sessions: HashMap<SessionId, (u64, RunDataProvenance)>,
}

/// Bounded per-session provenance tracker for MCP tool results and bridge answers.
#[derive(Clone, Default)]
pub(super) struct ProvenanceStore {
    inner: Arc<Mutex<ProvenanceMap>>,
}

impl ProvenanceStore {
    pub(super) fn record_value(&self, session: &SessionId, value: &Value) {
        let mut map = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        map.tick = map.tick.wrapping_add(1);
        let tick = map.tick;
        if let Some((last_used, prov)) = map.sessions.get_mut(session) {
            *last_used = tick;
            prov.record_tool_result(value);
            return;
        }
        if map.sessions.len() >= MAX_PROVENANCE_SESSIONS
            && let Some(oldest) = map
                .sessions
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone())
        {
            map.sessions.remove(&oldest);
        }
        let mut prov = RunDataProvenance::new();
        prov.record_tool_result(value);
        map.sessions.insert(session.clone(), (tick, prov));
    }

    fn snapshot_for(
        &self,
        session: &SessionId,
        source_events: &[Event],
        fetched_objects: &[Value],
    ) -> RunDataProvenance {
        let mut prov = {
            let mut map = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            map.tick = map.tick.wrapping_add(1);
            let tick = map.tick;
            if let Some((last_used, existing)) = map.sessions.get_mut(session) {
                *last_used = tick;
                existing.clone()
            } else {
                RunDataProvenance::new()
            }
        };
        for event in source_events {
            seed_event_provenance(&mut prov, event);
        }
        for obj in fetched_objects {
            prov.record_tool_result(obj);
        }
        prov
    }
}

fn seed_event_provenance(prov: &mut RunDataProvenance, e: &Event) {
    prov.record_text(e.id.as_str());
    prov.record_text(e.subject.as_str());
    for r in e.refs.iter() {
        prov.record_text(r.as_str());
    }
    prov.record_text(&e.occurred_at.to_string());
    if let Some(title) = &e.title {
        prov.record_text(title);
    }
    if let Some(text) = &e.text {
        prov.record_text(text.as_str());
    }
    if !e.fields.is_empty()
        && let Ok(fields) = serde_json::to_value(&e.fields)
    {
        prov.record_tool_result(&fields);
    }
}

#[derive(Clone)]
pub(super) struct Tools {
    pub store: StoreHandle,
    pub links: Arc<Links>,
    pub executor: Arc<Executor>,
    pub clock: Arc<dyn Clock>,
    pub provenance: ProvenanceStore,
    pub data_dir: PathBuf,
    pub sandbox: SandboxPaths,
    pub host: Arc<Mutex<Option<Host>>>,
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

fn pin_refused(e: CallError) -> ToolError {
    let CallError::Refused(e) = e else {
        return ToolError::Unavailable;
    };
    match e.code {
        ApiErrorCode::InvalidParams => data(&e).map_or(ToolError::Unavailable, ToolError::Invalid),
        ApiErrorCode::NotFound => {
            let at = ApiError::invalid_params(Some("workstream".into()), e.message);
            data(&at).map_or(ToolError::Unavailable, ToolError::Invalid)
        }
        ApiErrorCode::Unavailable => refused(&e.message),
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
    let allowed = match tool {
        McpTool::BridgeRequest => {
            armageddon_agents::RoleSpec::of(rec.setup.kind, rec.setup.capability)
                .allows_dynamic_tools()
        }
        _ => tools_for(rec.setup.kind, rec.setup.capability).contains(&tool),
    };
    if rec.ended_at.is_some()
        || !run.record.live
        || rec.setup.kind != run.record.kind
        || rec.setup.capability != run.record.capability
        || rec.setup.workstream != run.record.workstream
        || !allowed
    {
        return Err(refused("This run may not use this tool."));
    }
    Ok(rec)
}

fn author_of(rec: &SessionRecord) -> Author {
    match rec.setup.kind {
        AgentKind::Lead => Author::Lead {
            session: rec.id.clone(),
        },
        AgentKind::Subagent => Author::Subagent {
            session: rec.id.clone(),
            label: rec
                .setup
                .label
                .clone()
                .unwrap_or_else(|| "Subagent".to_owned()),
        },
        AgentKind::Categorizer => Author::Categorizer,
    }
}

fn origin_of(run: &HostRun, playbook_id: Option<&PlaybookId>) -> ProposalOrigin {
    if playbook_id.is_some() {
        ProposalOrigin::Playbook
    } else if run.record.turn_source == TurnSource::UserDriven {
        ProposalOrigin::UserChat
    } else {
        ProposalOrigin::Proactive
    }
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

    fn fetched(&self, s: &mut Store, run: &str, row: &StoredEvent) -> ToolResult<()> {
        let n = s
            .event_rowid(&row.bridge, &row.event.id)
            .map_err(unavailable)?
            .ok_or(ToolError::Unavailable)?;
        s.record_fetched(
            run,
            row.event.id.as_str(),
            &Fetched::Event(n),
            self.clock.now().into(),
        )
        .map_err(unavailable)
    }

    fn propose(
        &self,
        s: &mut Store,
        run: &HostRun,
        rec: SessionRecord,
        key: CallKey,
        a: ProposeAction,
        verified_preconditions: Vec<NewProposalPrecondition>,
    ) -> ToolResult<Done> {
        a.check().map_err(invalid)?;
        rec.setup
            .proposes
            .allows(rec.setup.kind, &a)
            .map_err(refused)?;
        let now = self.clock.now();
        let mut packet = a.packet(Provenance::Dev, now.into());
        let mut context = DevContext::default();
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
        for name in &a.objects {
            let object = match s.fetched_object(&rec.id, &a.bridge, name.as_str()) {
                Ok(Ok(object)) => object,
                Ok(Err(Missing::Dropped)) => return Err(invalid(FETCH_AGAIN)),
                Ok(Err(Missing::Never)) => {
                    return Err(invalid("This session has not fetched that object."));
                }
                Err(AgentsError::Conflict(_)) => {
                    return Err(refused("This object does not match the ref and bridge."));
                }
                Err(_) => return Err(ToolError::Unavailable),
            };
            if object.bridge != a.bridge || &object.object.r#ref != name {
                return Err(refused("This object does not match the ref and bridge."));
            }
            context.objects.push(object);
        }
        let pb = a
            .playbook_id
            .clone()
            .or_else(|| rec.setup.playbook_id.clone());
        let origin = origin_of(run, pb.as_ref());
        let extras = ProposalExtras {
            preconditions: verified_preconditions,
            depends_on: a.depends_on,
            playbook_id: pb,
            origin: Some(origin),
        };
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
            .propose_as_agent_with_extras(&rec.id, &params, &extras, check.as_ref(), now)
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

    #[allow(clippy::too_many_arguments)]
    fn save_suggestion(
        &self,
        run: &HostRun,
        tool: McpTool,
        key: CallKey,
        words: DoneWords,
        suggestion: Suggestion,
        playbook_id: Option<PlaybookId>,
        require_workstream: bool,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let owner = run.clone();
        let owner_origin = run.clone();
        self.job(run, tool, move |this, s, rec| {
            let ws: Option<WorkstreamId> = rec.setup.workstream.clone();
            if require_workstream && ws.is_none() {
                return Err(refused("This suggestion requires a workstream."));
            }
            owner.once(key, || {
                let pb = playbook_id.or_else(|| rec.setup.playbook_id.clone());
                let origin = origin_of(&owner_origin, pb.as_ref());
                let now = this.clock.now();
                let (id, executed) = s
                    .propose_suggestion_as_agent(
                        &rec.id,
                        ws.as_ref(),
                        &suggestion,
                        origin,
                        pb.as_ref(),
                        None,
                        now,
                    )
                    .map_err(|e| match e {
                        CallError::Refused(err) if err.code == ApiErrorCode::Conflict => {
                            refused(&err.message)
                        }
                        other => call_error(other),
                    })?;
                this.executor.carry(executed);
                this.links.changes().proposals();
                if ws.is_some() {
                    this.links.changes().workstreams();
                }
                Ok(Done {
                    words,
                    data: data(&json!({ "proposal": id }))?,
                })
            })
        })
    }

    async fn verify_preconditions(
        &self,
        run: &HostRun,
        a: &ProposeAction,
    ) -> ToolResult<Vec<NewProposalPrecondition>> {
        if a.preconditions.is_empty() {
            return Ok(Vec::new());
        }
        let target_bridges: BTreeSet<BridgeId> = a
            .preconditions
            .iter()
            .map(|pre| pre.bridge.clone().unwrap_or_else(|| a.bridge.clone()))
            .collect();
        let run_check = run.clone();
        let action_check = a.clone();
        let bridges_for_store = target_bridges.clone();
        let (source_events, fetched_objects, receipts_by_bridge): (
            Vec<Event>,
            Vec<Value>,
            BTreeMap<BridgeId, Vec<Ref>>,
        ) = self
            .store
            .call(move |s| {
                let rec = match live(s, &run_check, McpTool::ProposeAction) {
                    Ok(rec) => rec,
                    Err(e) => return Ok(Err(e)),
                };
                if let Err(msg) = rec.setup.proposes.allows(rec.setup.kind, &action_check) {
                    return Ok(Err(refused(msg)));
                }
                let mut source_events = Vec::with_capacity(action_check.sources.len());
                for source in &action_check.sources {
                    if let Ok(Some(row)) = s.event(&source.bridge, &source.id)
                        && !row.event.deleted
                    {
                        source_events.push(row.event);
                    }
                }
                let mut fetched_objects = Vec::new();
                for name in &action_check.objects {
                    if let Ok(Ok(obj)) =
                        s.fetched_object(&rec.id, &action_check.bridge, name.as_str())
                        && let Ok(val) = serde_json::to_value(&obj.object)
                    {
                        fetched_objects.push(val);
                    }
                }
                let mut receipts = BTreeMap::new();
                for bridge in bridges_for_store {
                    let list = s
                        .recent_action_receipts_for_bridge(&bridge, 50)
                        .unwrap_or_default();
                    receipts.insert(bridge, list);
                }
                Ok(Ok((source_events, fetched_objects, receipts)))
            })
            .await
            .map_err(unavailable)??;

        let mut prov = self
            .provenance
            .snapshot_for(&run.session, &source_events, &fetched_objects);
        let mut verified = Vec::with_capacity(a.preconditions.len());
        for pre in &a.preconditions {
            let target_bridge = pre.bridge.clone().unwrap_or_else(|| a.bridge.clone());
            match prov.check_precondition_value(&pre.value) {
                ProvenanceCheck::Grounded => {
                    verified.push(NewProposalPrecondition {
                        bridge: target_bridge,
                        name: pre.name.clone(),
                        value: pre.value.clone(),
                    });
                }
                ProvenanceCheck::NeedsLiveLookup { ungrounded } => {
                    let caller = self.links.action_caller(&target_bridge).map_err(|_| {
                        refused(&format!(
                            "Precondition `{}` on `{target_bridge}` uses ungrounded value(s) ({}) not observed in tool data from this run, and `{target_bridge}` is currently unavailable for live verification.",
                            pre.name,
                            ungrounded.join(", ")
                        ))
                    })?;
                    let mut map = Map::new();
                    map.insert(pre.name.as_str().to_owned(), pre.value.clone());
                    let preconditions = Preconditions::try_from(map)
                        .map_err(|e| invalid(format!("precondition `{}`: {e}", pre.name)))?;
                    let req = CheckRequest {
                        preconditions,
                        ignore_receipts: receipts_by_bridge
                            .get(&target_bridge)
                            .cloned()
                            .unwrap_or_default(),
                    };
                    match caller.client.check_preconditions(&req).await {
                        Ok(CheckResponse::Ok) => {
                            prov.record_tool_result(&pre.value);
                            self.provenance.record_value(&run.session, &pre.value);
                            verified.push(NewProposalPrecondition {
                                bridge: target_bridge,
                                name: pre.name.clone(),
                                value: pre.value.clone(),
                            });
                        }
                        Ok(CheckResponse::Failed { found, message, .. }) => {
                            let detail = match message {
                                Some(m) if !m.trim().is_empty() => format!("{found} ({m})"),
                                _ => found,
                            };
                            return Err(refused(&format!(
                                "Precondition `{}` on `{target_bridge}` was not grounded in tool data from this run, and the bridge currently reports `{detail}`.",
                                pre.name
                            )));
                        }
                        Ok(CheckResponse::Unsupported { .. }) | Err(_) => {
                            return Err(refused(&format!(
                                "Precondition `{}` on `{target_bridge}` contains ungrounded value(s) ({}) not seen in tool results from this run, and could not be confirmed live.",
                                pre.name,
                                ungrounded.join(", ")
                            )));
                        }
                    }
                }
            }
        }
        Ok(verified)
    }
}

fn mask_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let std::borrow::Cow::Owned(masked) = mask_all(text) {
                *text = masked;
            }
        }
        Value::Array(items) => {
            for item in items {
                mask_value(item);
            }
        }
        Value::Object(map) => {
            let needs_key_mask = map
                .keys()
                .any(|k| matches!(mask_all(k), std::borrow::Cow::Owned(_)));
            if needs_key_mask {
                let old = std::mem::take(map);
                for (key, mut val) in old {
                    mask_value(&mut val);
                    map.insert(mask_all(&key).into_owned(), val);
                }
            } else {
                for val in map.values_mut() {
                    mask_value(val);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

impl DaemonTools for Tools {
    fn playbook_permission(
        &self,
        playbook_id: PlaybookId,
    ) -> BoxFuture<'_, Option<PlaybookPermission>> {
        let store = self.store.clone();
        Box::pin(async move {
            store
                .call(move |s| {
                    Ok(s.get_playbook(&playbook_id)
                        .ok()
                        .map(|pb| PlaybookPermission {
                            enabled: pb.enabled,
                            autonomy: pb.autonomy,
                        }))
                })
                .await
                .ok()
                .flatten()
        })
    }

    fn spawn_subagent(
        &self,
        run: &HostRun,
        key: CallKey,
        a: SpawnSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let this = self.clone();
        let owner = run.clone();
        Box::pin(async move {
            a.check().map_err(invalid)?;
            // Deterministic playbook enforcement double-check on daemon side too!
            if owner.record.turn_source == TurnSource::EventDriven {
                let Some(pb_id) = a.playbook_id.clone() else {
                    return Err(refused(SPAWN_PLAYBOOK_REQUIRED));
                };
                let perm = this.playbook_permission(pb_id).await;
                if !perm.is_some_and(|p| p.permits(a.capability)) {
                    return Err(refused(SPAWN_PLAYBOOK_NOT_PERMITTED));
                }
            }
            let (ws_id, parent_session) = this
                .job(&owner, McpTool::SpawnSubagent, move |_, _, rec| {
                    let Some(ws) = rec.setup.workstream.clone() else {
                        return Err(refused("spawn_subagent requires a workstream."));
                    };
                    Ok((ws, rec.id))
                })
                .await?;
            let Some(host) = this
                .host
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            else {
                return Err(ToolError::Unavailable);
            };
            let spawned = spawn_subagent_session(
                &host,
                &this.store,
                &this.data_dir,
                &this.sandbox,
                SpawnSubagentParams {
                    workstream: ws_id,
                    parent_session: Some(parent_session),
                    label: a.label,
                    task: a.task,
                    capability: a.capability,
                    playbook_id: a.playbook_id,
                    model: a.model,
                },
            )
            .await
            .map_err(|e| refused(e.as_str()))?;
            let _ = key;
            Ok(Done {
                words: DoneWords::SubagentSpawned,
                data: data(&json!({ "session": spawned }))?,
            })
        })
    }

    fn propose_subagent(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        if let Err(e) = a.check() {
            return Box::pin(async move { Err(invalid(e)) });
        }
        let pb = a.playbook_id;
        let suggestion = Suggestion::SubagentLaunch {
            title: a.title,
            task: a.task,
            capability: a.capability,
            model: a.model,
            why: a.why,
        };
        self.save_suggestion(
            run,
            McpTool::ProposeSubagent,
            key,
            DoneWords::SubagentProposed,
            suggestion,
            pb,
            true,
        )
    }

    fn propose_add_folder(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeAddFolder,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        if let Err(e) = a.check() {
            return Box::pin(async move { Err(invalid(e)) });
        }
        let pb = a.playbook_id;
        let suggestion = Suggestion::WorkstreamAddFolder {
            path: a.path,
            reason: a.reason,
        };
        self.save_suggestion(
            run,
            McpTool::ProposeAddFolder,
            key,
            DoneWords::FolderProposed,
            suggestion,
            pb,
            true,
        )
    }

    fn propose_playbook(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposePlaybook,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        if let Err(e) = a.check() {
            return Box::pin(async move { Err(invalid(e)) });
        }
        let suggestion = match a.playbook_id {
            Some(playbook_id) => Suggestion::PlaybookUpdate {
                playbook_id,
                name: a.name,
                prompt: a.prompt,
                autonomy: a.autonomy,
                model: a.model,
                reason: a.reason,
            },
            None => Suggestion::PlaybookCreate {
                name: a.name,
                prompt: a.prompt,
                autonomy: a.autonomy,
                model: a.model,
                reason: a.reason,
            },
        };
        self.save_suggestion(
            run,
            McpTool::ProposePlaybook,
            key,
            DoneWords::PlaybookProposed,
            suggestion,
            None,
            false,
        )
    }

    fn propose_promise(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposePromise,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        if let Err(e) = a.check() {
            return Box::pin(async move { Err(invalid(e)) });
        }
        let due = match a.due.as_deref() {
            Some(raw) => match raw.parse::<jiff::civil::Date>() {
                Ok(d) => Some(d),
                Err(_) => return Box::pin(async move { Err(invalid("due must be YYYY-MM-DD")) }),
            },
            None => None,
        };
        let to = match a.to {
            Some(name) => {
                let id = OpaqueId::try_from(name.as_str()).map_err(|e| invalid(format!("to: {e}")));
                let id = match id {
                    Ok(id) => id,
                    Err(e) => return Box::pin(async move { Err(e) }),
                };
                Some(armageddon_proto::Actor {
                    id,
                    name,
                    display_name: None,
                    is_me: false,
                    is_bot: false,
                })
            }
            None => None,
        };
        let pb = a.playbook_id;
        let suggestion = Suggestion::PromiseAdd {
            to,
            text: a.text,
            due,
        };
        self.save_suggestion(
            run,
            McpTool::ProposePromise,
            key,
            DoneWords::PromiseProposed,
            suggestion,
            pb,
            true,
        )
    }

    fn propose_archive_workstream(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeArchiveWorkstream,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        if let Err(e) = a.check() {
            return Box::pin(async move { Err(invalid(e)) });
        }
        let pb = a.playbook_id;
        let suggestion = Suggestion::WorkstreamArchive {
            reason: a.reason.trim().to_owned(),
        };
        self.save_suggestion(
            run,
            McpTool::ProposeArchiveWorkstream,
            key,
            DoneWords::WorkstreamArchiveProposed,
            suggestion,
            pb,
            true,
        )
    }

    fn propose_unlink_events(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeUnlinkEvents,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        if let Err(e) = a.check() {
            return Box::pin(async move { Err(invalid(e)) });
        }
        let pb = a.playbook_id;
        let events = a
            .events
            .into_iter()
            .map(|ev| UnlinkEvent {
                bridge: ev.bridge,
                event_id: ev.id,
                label: None,
                occurred_at: None,
            })
            .collect();
        let suggestion = Suggestion::WorkstreamUnlinkEvents {
            events,
            reason: a.reason.trim().to_owned(),
        };
        self.save_suggestion(
            run,
            McpTool::ProposeUnlinkEvents,
            key,
            DoneWords::WorkstreamUnlinkEventsProposed,
            suggestion,
            pb,
            true,
        )
    }

    fn propose_git_push(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeGitPush,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let this = self.clone();
        let owner = run.clone();
        Box::pin(async move {
            a.check().map_err(invalid)?;
            let remote = RemoteUrl::try_from(a.remote.as_str())
                .map_err(|e| invalid(format!("remote: {e}")))?;
            let branch = BranchName::try_from(a.branch.as_str())
                .map_err(|e| invalid(format!("branch: {e}")))?;
            let base = a
                .base
                .as_deref()
                .map(|s| CommitSha::try_from(s).map_err(|e| invalid(format!("base: {e}"))))
                .transpose()?;
            let new =
                CommitSha::try_from(a.new.as_str()).map_err(|e| invalid(format!("new: {e}")))?;
            let payload = GitPush {
                folder: a.folder.clone(),
                remote,
                branch,
                base: base.clone(),
                new: new.clone(),
                author: Signature {
                    name: a.author_name,
                    email: a.author_email,
                },
                committer: Signature {
                    name: a.committer_name,
                    email: a.committer_email,
                },
                message: a.message,
                change: a.change,
            };
            payload.check().map_err(|ps| {
                invalid(
                    ps.into_iter()
                        .map(|p| format!("{}: {}", p.path, p.message))
                        .collect::<Vec<_>>()
                        .join("; "),
                )
            })?;

            // Validate folder belongs to workstream first.
            let folder_check = a.folder.clone();
            let ws_id = this
                .job(&owner, McpTool::ProposeGitPush, move |_, s, rec| {
                    let Some(ws_id) = rec.setup.workstream.clone() else {
                        return Err(refused("propose_git_push requires a workstream."));
                    };
                    let ws = s
                        .workstream(&GetWorkstream { id: ws_id.clone() })
                        .map_err(call_error)?;
                    let canon_target = std::fs::canonicalize(&folder_check).ok();
                    let allowed = ws.head.folders.iter().any(|f| {
                        f == &folder_check
                            || (canon_target.is_some()
                                && std::fs::canonicalize(f).ok() == canon_target)
                    });
                    if !allowed {
                        return Err(refused(
                            "folder is not a granted write folder of this workstream.",
                        ));
                    }
                    Ok(ws_id)
                })
                .await?;

            // Compute diff directly from git objects (isolated ephemeral bare dir).
            let push_diff = compute_push_diff(&this.data_dir, &a.folder, base.as_ref(), &new)
                .await
                .map_err(invalid)?;

            let owner_inner = owner.clone();
            let pb_arg = a.playbook_id;
            let why_now = a.why_now;
            this.job(&owner, McpTool::ProposeGitPush, move |this, s, rec| {
                owner_inner.once(key, || {
                    let bridges = s.bridges().map_err(unavailable)?;
                    let bridge = payload
                        .change
                        .as_ref()
                        .and_then(|c| {
                            let sys = c.system();
                            bridges.iter().find(|b| b.id.as_str() == sys)
                        })
                        .or_else(|| bridges.first())
                        .map(|b| b.id.clone())
                        .ok_or_else(|| {
                            refused("No bridge registered to record git.push proposal.")
                        })?;
                    let pb = pb_arg.or_else(|| rec.setup.playbook_id.clone());
                    let origin = origin_of(&owner_inner, pb.as_ref());
                    let now = this.clock.now();
                    let packet = armageddon_proto::local_api::proposals::Packet {
                        why_now,
                        summary: None,
                        sources: Vec::new(),
                        checked: Vec::new(),
                        risk: None,
                        alternatives: Vec::new(),
                        finding: None,
                        provenance: Provenance::Dev,
                        prepared_at: now.into(),
                    };
                    let draft = PushDraft {
                        bridge,
                        workstream: ws_id,
                        session: Some(rec.id),
                        playbook: pb,
                        origin,
                        payload,
                        push: push_diff,
                        packet,
                    };
                    let (id, executed) = s.propose_push(&draft, now).map_err(call_error)?;
                    this.executor.carry(executed);
                    this.links.changes().proposals();
                    this.links.changes().workstreams();
                    Ok(Done {
                        words: DoneWords::GitPushProposed,
                        data: data(&json!({ "proposal": id }))?,
                    })
                })
            })
            .await
        })
    }

    fn propose_action(
        &self,
        run: &HostRun,
        key: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let this = self.clone();
        let owner = run.clone();
        Box::pin(async move {
            a.check().map_err(invalid)?;
            let verified = this.verify_preconditions(&owner, &a).await?;
            let owner_inner = owner.clone();
            this.job(&owner, McpTool::ProposeAction, move |this, s, rec| {
                owner_inner.once(key.clone(), || {
                    this.propose(s, &owner_inner, rec, key, a, verified)
                })
            })
            .await
        })
    }

    fn withdraw_proposal(
        &self,
        run: &HostRun,
        key: CallKey,
        a: WithdrawProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let owner = run.clone();
        self.job(run, McpTool::WithdrawProposal, move |this, s, rec| {
            a.check().map_err(invalid)?;
            owner.once(key, || {
                let now: Timestamp = this.clock.now().into();
                let (changed, executed) = s
                    .withdraw_proposal_by_agent(&a.proposal_id, &rec.id, now)
                    .map_err(|e| match e {
                        CallError::Refused(err) if err.code == ApiErrorCode::Conflict => {
                            refused(&err.message)
                        }
                        CallError::Refused(err) if err.code == ApiErrorCode::NotFound => {
                            data(&err.message).map_or(ToolError::Unavailable, ToolError::NotFound)
                        }
                        other => call_error(other),
                    })?;
                if changed {
                    this.executor.carry(executed);
                }
                Ok(Done {
                    words: DoneWords::ProposalWithdrawn,
                    data: data(&json!({
                        "proposal_id": a.proposal_id,
                        "withdrawn": changed,
                    }))?,
                })
            })
        })
    }

    fn events_search(&self, run: &HostRun, a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>> {
        let id = run.run.0.clone();
        self.job(run, McpTool::EventsSearch, move |this, s, rec| {
            a.check().map_err(invalid)?;
            let query = SearchQuery {
                bridge: a.bridge,
                kind: a.kind,
                from: a.from,
                to: a.to,
                limit: usize::try_from(a.limit.unwrap_or(20)).map_err(unavailable)?,
                ..SearchQuery::new(a.query)
            };
            let (found, more) = s.search_page(&query).map_err(unavailable)?;
            let mut events = Vec::new();
            for row in found {
                this.fetched(s, &id, &row)?;
                let e = row.event;
                let excerpt = e
                    .text
                    .as_ref()
                    .map(|t| mask_all(t.as_str()).chars().take(300).collect::<String>());
                events.push(json!({
                    "ref": {"bridge": row.bridge, "id": e.id},
                    "kind": e.kind,
                    "occurred_at": e.occurred_at,
                    "subject": e.subject,
                    "title": e.title,
                    "author": e.actor,
                    "url": e.url,
                    "excerpt": excerpt
                }));
            }
            let mut payload = json!({"events": events, "more": more});
            mask_value(&mut payload);
            this.provenance.record_value(&rec.id, &payload);
            data(&payload)
        })
    }

    fn events_get(&self, run: &HostRun, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        let id = run.run.0.clone();
        self.job(run, McpTool::EventsGet, move |this, s, rec| {
            a.check().map_err(invalid)?;
            let mut events = Vec::new();
            let mut missing = Vec::new();
            for name in a.events {
                match s.event(&name.bridge, &name.id).map_err(unavailable)? {
                    Some(mut row) if !row.event.deleted => {
                        this.fetched(s, &id, &row)?;
                        row.event.raw = None;
                        let mut event = serde_json::to_value(row.event).map_err(unavailable)?;
                        event["bridge"] = json!(name.bridge);
                        events.push(event);
                    }
                    _ => missing.push(name),
                }
            }
            let mut payload = json!({"events": events, "missing": missing});
            mask_value(&mut payload);
            this.provenance.record_value(&rec.id, &payload);
            data(&payload)
        })
    }

    fn workstream_get(&self, run: &HostRun, a: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.job(run, McpTool::WorkstreamGet, move |this, s, rec| {
            a.check().map_err(invalid)?;
            let id = a
                .workstream
                .parse()
                .map_err(|_| invalid("Invalid workstream id."))?;
            let w = s.workstream(&GetWorkstream { id }).map_err(call_error)?;
            let mut payload = json!({
                "workstream": {
                    "id": w.head.id,
                    "title": w.head.title,
                    "status": w.head.state,
                    "priority": w.head.priority,
                    "goal": w.goal,
                    "write_folders": w.head.folders,
                    "subjects": w.links,
                    "events": w.since_looked,
                    "promises": w.commitments,
                    "notes": w.notes,
                    "pins": [],
                    "proposals": w.decisions
                }
            });
            mask_value(&mut payload);
            this.provenance.record_value(&rec.id, &payload);
            data(&payload)
        })
    }

    fn workstream_note(
        &self,
        run: &HostRun,
        key: CallKey,
        a: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let owner = run.clone();
        self.job(run, McpTool::WorkstreamNote, move |this, s, rec| {
            a.check().map_err(invalid)?;
            let id = a
                .workstream
                .parse()
                .map_err(|_| invalid("Invalid workstream id."))?;
            owner.once(key, || {
                let by = author_of(&rec);
                let note = s
                    .add_note_as(&AddNote { id, text: a.text }, by, this.clock.now())
                    .map_err(call_error)?;
                this.links.changes().workstreams();
                Ok(Done {
                    words: DoneWords::NoteAdded,
                    data: data(&json!({"note":note.id}))?,
                })
            })
        })
    }

    fn new_request(&self) -> ToolResult<armageddon_proto::RequestId> {
        armageddon_core::ids::request_id(self.clock.now()).map_err(unavailable)
    }

    fn bridge_request(
        &self,
        run: &HostRun,
        key: CallKey,
        request: armageddon_proto::RequestId,
        a: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let submission = Submission {
            run: run.clone(),
            key,
            request,
        };
        Box::pin(async move {
            a.check().map_err(invalid)?;
            let deadline = self
                .clock
                .now()
                .checked_add(jiff::SignedDuration::from_secs(600))
                .map_err(unavailable)?;
            let id = self
                .links
                .request_for(&a.bridge, a.kind, a.params, deadline, Some(submission))
                .await
                .map_err(|e| data(&e).map_or(ToolError::Unavailable, ToolError::Refused))?;
            Ok(Done {
                words: DoneWords::RequestSent,
                data: Data::from(json!({"request_id":id})),
            })
        })
    }

    fn pin_set(&self, run: &HostRun, key: CallKey, a: PinSet) -> BoxFuture<'_, ToolResult<Done>> {
        let owner = run.clone();
        self.job(run, McpTool::PinSet, move |this, s, rec| {
            owner.once(key, || {
                let (pin, version) = this
                    .executor
                    .set_pin_in(s, &rec.id, &a)
                    .map_err(pin_refused)?;
                Ok(Done {
                    words: DoneWords::Pinned,
                    data: data(&json!({"pin": pin, "version": version}))?,
                })
            })
        })
    }

    fn dropped(&self, _: &HostRun, tool: McpTool, _: Option<CallKey>) {
        tracing::debug!(?tool, "agent tool call interrupted");
    }

    fn dynamic_tools(&self) -> Vec<armageddon_agents::mcp::DynamicToolSpec> {
        armageddon_agents::mcp::dynamic::tools_from_hellos(&self.links.live_hellos())
    }
}

pub(crate) struct Submission {
    run: HostRun,
    key: CallKey,
    pub request: armageddon_proto::RequestId,
}

impl Submission {
    pub(crate) fn start(
        &self,
        s: &mut Store,
        row: &armageddon_core::store::NewRequest,
        now: jiff::Timestamp,
        max: u32,
    ) -> Result<bool, armageddon_proto::local_api::ApiError> {
        use armageddon_core::store::AgentRequestStart;
        use armageddon_proto::local_api::{ApiError, ApiErrorCode};
        let refused = || {
            ApiError::new(
                ApiErrorCode::Unavailable,
                "This run cannot start the request.",
            )
        };
        let rec = live(s, &self.run, McpTool::BridgeRequest).map_err(|_| refused())?;
        let key = self.key.as_str();
        if !rec.bridge_waits.iter().any(|w| {
            w.request == row.id && w.key == key && w.bridge == row.bridge && w.kind == row.kind
        }) {
            return Err(refused());
        }
        if let Some(previous) = s.agent_request(&rec.id, key).map_err(|_| refused())?
            && previous.id == row.id
        {
            if previous.params != row.params
                || previous.bridge != row.bridge
                || previous.kind != row.kind
            {
                return Err(refused());
            }
            return Ok(false);
        }
        if s.open_requests(&row.bridge).map_err(|_| refused())? >= max {
            return Err(ApiError::new(
                ApiErrorCode::Unavailable,
                "The bridge has too many requests open.",
            ));
        }
        match s
            .new_agent_request(row, &rec.id, key, now)
            .map_err(|_| refused())?
        {
            AgentRequestStart::Created => Ok(true),
            AgentRequestStart::Pending(id) if id == row.id => Ok(false),
            _ => Err(refused()),
        }
    }
}
