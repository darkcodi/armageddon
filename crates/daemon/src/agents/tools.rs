//! MCP authority is checked again against the session on disk, in the
//! same store job as the effect. Only the executor carries a proposal.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use armageddon_agents::McpTool;
use armageddon_agents::host::agent_role;
use armageddon_agents::host::{DaemonTools, HostRun, SessionRecord};
use armageddon_agents::mcp::catalogue::{
    BridgeRequest, Check, EventsGet, EventsSearch, PinSet, ProposeAction, WithdrawProposal,
    WorkstreamGet, WorkstreamNote, tools_for,
};
use armageddon_agents::mcp::host::ToolResult;
use armageddon_agents::mcp::{
    CallKey, Data, Done, DoneWords, Proposes, ProvenanceCheck, RunDataProvenance, ToolError,
};
use armageddon_agents::playbook::reply::REPLY_KINDS;
use armageddon_agents::runtime::BoxFuture;
use armageddon_core::clock::Clock;
use armageddon_core::store::{
    AgentsError, CallError, FETCH_AGAIN, Fetched, Missing, NewProposalPrecondition, ProposalExtras,
    SearchQuery, Store, StoredEvent,
};
use armageddon_core::token::mask_all;
use armageddon_proto::ids::OpaqueId;
use armageddon_proto::local_api::dev::{DevContext, DevPropose, Target};
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::Author;
use armageddon_proto::local_api::proposals::{GetProposal, Provenance, Source};
use armageddon_proto::local_api::workstreams::{AddNote, GetWorkstream};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, NoticeKind, StateName};
use armageddon_proto::{
    BridgeId, CheckRequest, CheckResponse, Event, Preconditions, Ref, Timestamp,
};
use serde_json::{Map, Value, json};

use crate::changes::Queued;
use crate::executor::Executor;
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

/// Core's refusal of a pin, in the tool's words: a problem keeps its field and reason, so the
/// model can fix its pin; a full page and an ended session say so; the rest is unavailable.
fn pin_refused(e: CallError) -> ToolError {
    let CallError::Refused(e) = e else {
        return ToolError::Unavailable;
    };
    match e.code {
        ApiErrorCode::InvalidParams => data(&e).map_or(ToolError::Unavailable, ToolError::Invalid),
        // The session was read in this job: only the workstream can be missing.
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
    if rec.is_panel()
        || s.assistant().map_err(unavailable)?.session.as_ref() == Some(&run.session)
        || rec.ended_at.is_some()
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
        rec: SessionRecord,
        key: CallKey,
        a: ProposeAction,
        verified_preconditions: Vec<NewProposalPrecondition>,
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
        let extras = ProposalExtras {
            preconditions: verified_preconditions,
            depends_on: a.depends_on,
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
                if let Err(msg) = rec.setup.proposes.allows(rec.setup.role, &action_check) {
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
                            "Precondition `{}` on `{target_bridge}` uses ungrounded value(s) ({}) not observed in tool data from this run, and `{target_bridge}` is currently unavailable for live verification. Read the live object from `{target_bridge}` first.",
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
                                "Precondition `{}` on `{target_bridge}` was not grounded in tool data from this run, and the bridge currently reports `{detail}`. Read the live object and re-propose grounded in real data.",
                                pre.name
                            )));
                        }
                        Ok(CheckResponse::Unsupported { .. }) | Err(_) => {
                            return Err(refused(&format!(
                                "Precondition `{}` on `{target_bridge}` contains ungrounded value(s) ({}) not seen in tool results from this run, and could not be confirmed live. Read the live object from `{target_bridge}` first.",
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

/// Recursively masks any `armb_*` bridge tokens in untrusted JSON tool output strings and keys.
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
                owner_inner.once(key.clone(), || this.propose(s, rec, key, a, verified))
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
                let changed = s
                    .withdraw_proposal_by_agent(&a.proposal_id, &rec.id, now)
                    .map_err(|e| match e {
                        CallError::Refused(err) if err.code == ApiErrorCode::Conflict => {
                            refused(&err.message)
                        }
                        other => call_error(other),
                    })?;
                if changed {
                    this.links.changes().proposals();
                    this.links.changes().workstreams();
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
                // Mask before cutting to 300 chars so a token straddling the cut is redacted whole.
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
                    "subjects": w.links,
                    "events": w.since_looked,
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
                let by = Author::Agent {
                    role: agent_role(rec.setup.role),
                };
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
        // Core checks the pin's bounds: its problems keep their fields.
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
    /// In Links' writer job. Check the actual run and reservation after
    /// potentially slow parameter validation. Old retries cannot submit
    /// against a later run, or against a reused key.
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
