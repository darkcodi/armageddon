//! Persistent Workstream Lead lifecycle, coalesced event wakes, and ephemeral Subagent spawning.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_agents::EffectiveTools;
use armageddon_agents::claude::user_mcp::discover_user_mcps;
use armageddon_agents::host::{
    Ends, Host, HostError, HostSessionId, SessionRecord as HostSessionRecord, SessionSetup, Turn,
    TurnKind,
};
use armageddon_agents::lead::{
    LeadWakeThrottle, PlaybookStrip, PromiseSummary, SYSTEM_PROMPT as LEAD_SYSTEM_PROMPT,
    ThrottleDecision, WakeSignature, WakeTrigger, WakeTurn, WorkstreamContext, rollup_event_batch,
};
use armageddon_agents::mcp::Proposes;
use armageddon_agents::model::{AgentKind, SessionId, SubagentCapability};
use armageddon_agents::prompt::Nonce;
use armageddon_agents::sandbox::{canonical_existing, default_deny_read_with_socket};
use armageddon_agents::subagent::{
    InheritedPlaybook, SYSTEM_PROMPT as SUBAGENT_SYSTEM_PROMPT, SubagentTask,
    build as build_subagent_prompt,
};
use armageddon_core::effects::SubagentLaunchRequest;
use armageddon_core::store::{Store, StoreError};
use armageddon_proto::ids::{BridgeId, EventId};
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::ids::{ModelName, PlaybookId, WorkstreamId};
use armageddon_proto::local_api::workstreams::GetWorkstream;
use tokio::sync::mpsc::UnboundedReceiver;

use super::record::to_core;
use super::store::SandboxPaths;
use crate::changes::{Changes, LeadWake};
use crate::links::Links;
use crate::store::{StoreCallError, StoreHandle};

/// Creates and returns a private daemon-owned empty directory (`0700`), never a user write folder.
pub(crate) fn ensure_empty_session_dir(data_dir: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = data_dir.join("sessions").join(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("session dir {}: {e}", dir.display()))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("session dir chmod {}: {e}", dir.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(&dir).map_err(|e| format!("session dir {}: {e}", dir.display()))?;
    }
    dir.canonicalize()
        .map_err(|e| format!("session dir canonicalize {}: {e}", dir.display()))
}

fn usd(micros: u64) -> f64 {
    armageddon_agents::governor::day::usd(micros)
}

fn resolve_ws_tools(
    s: &Store,
    sandbox: &SandboxPaths,
    ws_id: &WorkstreamId,
    kind: AgentKind,
    capability: SubagentCapability,
) -> (
    armageddon_proto::local_api::tools::ToolPolicy,
    Vec<String>,
    EffectiveTools,
) {
    let policy = s.effective_tool_policy(Some(ws_id)).unwrap_or_default();
    let enabled = policy.enabled_mcps();
    let active_mcps = if enabled.is_empty() {
        Vec::new()
    } else {
        let (_, discovered) = discover_user_mcps(sandbox.claude_json_path().as_deref());
        enabled
            .into_iter()
            .filter(|name| discovered.iter().any(|d| d.name == *name))
            .collect()
    };
    let effective = EffectiveTools::resolve(kind, capability, &policy, &active_mcps);
    (policy, active_mcps, effective)
}

/// Ensures a persistent `Lead` session exists and is bound to `ws_id`, parked asleep in `Idle`
/// (zero spawned processes) so the Lead Chat composer works immediately even on a 0-event
/// workstream.
pub(crate) fn ensure_lead_session_in(
    s: &mut Store,
    changes: &Changes,
    data_dir: &Path,
    sandbox: &SandboxPaths,
    ws_id: &WorkstreamId,
    now: jiff::Timestamp,
) -> Result<HostSessionId, String> {
    let ws = s
        .workstream(&GetWorkstream { id: ws_id.clone() })
        .map_err(|e| format!("workstream {ws_id}: {e}"))?;
    if let Some(existing) = ws.head.lead_session {
        return Ok(existing);
    }

    let settings = s
        .agent_settings()
        .map_err(|e| format!("agent settings: {e}"))?;
    let cwd = ensure_empty_session_dir(data_dir, ws_id.as_str())?;
    let deny_read = default_deny_read_with_socket(
        sandbox.home.as_deref(),
        sandbox.data_dir.as_deref(),
        sandbox.runtime_dir.as_deref(),
        sandbox.api_socket.as_deref(),
    );
    let sandbox_dir = Some(data_dir.join("run"));
    let sid = armageddon_core::ids::session_id(now).map_err(|e| format!("session id: {e}"))?;
    let at: armageddon_proto::Timestamp = now.into();
    let model = settings.lead.default_model.as_str().to_owned();
    let (tool_policy, active_mcps, effective) = resolve_ws_tools(
        s,
        sandbox,
        ws_id,
        AgentKind::Lead,
        SubagentCapability::ReadOnly,
    );
    let write_dirs = if effective.needs_write_dirs() {
        let raw: Vec<PathBuf> = ws.head.folders.iter().map(PathBuf::from).collect();
        canonical_existing(&raw)
    } else {
        Vec::new()
    };
    let setup = SessionSetup {
        kind: AgentKind::Lead,
        capability: SubagentCapability::ReadOnly,
        cwd,
        write_dirs,
        deny_read,
        sandbox_dir,
        model: Some(model.clone()),
        prompt: Some(LEAD_SYSTEM_PROMPT.to_owned()),
        budget_usd: settings.lead.per_run_micros.map(usd),
        workstream: Some(ws_id.clone()),
        parent_session: None,
        label: Some("Lead".to_owned()),
        playbook_id: None,
        first: Turn::you("Ready."),
        ends: Ends::Idle,
        proposes: Proposes::Any,
        nonce: Nonce::fresh().ok(),
        tool_policy,
        active_mcps,
    };
    let mut rec = HostSessionRecord {
        id: sid.clone(),
        claude: SessionId::random(),
        setup,
        model,
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at,
        },
        started_at: at,
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        claude_started: false,
        cut_mid_turn: false,
        resumed_after_restart: false,
        queued_turn: None,
        turn_source: armageddon_agents::mcp::TurnSource::EventDriven,
        bridge_waits: Vec::new(),
        question: None,
        open_tools: Vec::new(),
        given_through: None,
        pressed_through: None,
    };

    // Core enforces `None -> Queued -> Working -> Idle` with no process ever started.
    let core_q = to_core(&rec).map_err(|e| e.to_string())?;
    s.save_session(&core_q, at).map_err(|e| e.to_string())?;

    rec.state = SessionState::Working { doing: None };
    rec.running_since = Some(at);
    let core_w = to_core(&rec).map_err(|e| e.to_string())?;
    s.save_session(&core_w, at).map_err(|e| e.to_string())?;

    rec.state = SessionState::Idle;
    rec.running_since = None;
    let core_i = to_core(&rec).map_err(|e| e.to_string())?;
    let saved = s.save_session(&core_i, at).map_err(|e| e.to_string())?;

    s.set_workstream_lead_session(ws_id, Some(&sid))
        .map_err(|e| format!("bind lead session: {e}"))?;
    changes.session(&saved.asks);
    changes.touch_workstreams(std::slice::from_ref(ws_id));
    Ok(sid)
}

/// Async wrapper around [`ensure_lead_session_in`].
pub(crate) async fn ensure_lead_session(
    store: &StoreHandle,
    changes: &Arc<Changes>,
    data_dir: &Path,
    sandbox: &SandboxPaths,
    ws_id: WorkstreamId,
    now: jiff::Timestamp,
) -> Result<HostSessionId, String> {
    let changes = changes.clone();
    let data_dir = data_dir.to_owned();
    let sandbox = sandbox.clone();
    store
        .call(move |s| {
            Ok(ensure_lead_session_in(
                s, &changes, &data_dir, &sandbox, &ws_id, now,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

/// Builds a [`WakeTurn`] from live store state for `ws_id`.
pub(crate) fn build_wake_turn(
    s: &Store,
    links: &Links,
    sandbox: &SandboxPaths,
    ws_id: &WorkstreamId,
    trigger: WakeTrigger,
) -> Result<WakeTurn, String> {
    build_wake_turn_with_tools(s, bridge_tools_from_links(links), sandbox, ws_id, trigger)
}

fn bridge_tools_from_links(links: &Links) -> Vec<String> {
    let hellos = links.live_hellos();
    armageddon_agents::mcp::dynamic::tools_from_hellos(&hellos)
        .into_iter()
        .map(|t| t.mcp_name)
        .collect()
}

fn build_wake_turn_with_tools(
    s: &Store,
    available_bridge_tools: Vec<String>,
    sandbox: &SandboxPaths,
    ws_id: &WorkstreamId,
    trigger: WakeTrigger,
) -> Result<WakeTurn, String> {
    let ws = s
        .workstream(&GetWorkstream { id: ws_id.clone() })
        .map_err(|e| format!("workstream {ws_id}: {e}"))?;
    let playbooks = s
        .enabled_playbooks()
        .map_err(|e| format!("enabled playbooks: {e}"))?
        .into_iter()
        .map(|pb| PlaybookStrip {
            id: pb.id,
            name: pb.name,
            autonomy: pb.autonomy,
            prompt: pb.prompt,
        })
        .collect();
    let promises = ws
        .commitments
        .into_iter()
        .filter(|c| c.done_at.is_none())
        .map(|c| PromiseSummary {
            id: c.id.as_str().to_owned(),
            to: c.to.map(|a| a.name),
            text: c.text,
            due: c.due.map(|d| d.to_string()),
        })
        .collect();
    let (_, _, effective) = resolve_ws_tools(
        s,
        sandbox,
        ws_id,
        AgentKind::Lead,
        SubagentCapability::ReadOnly,
    );
    let enabled_tools = effective
        .extra_builtins()
        .into_iter()
        .map(|t| t.name().to_owned())
        .collect();
    let enabled_mcps = effective.extra_mcp_names();
    Ok(WakeTurn {
        workstream: WorkstreamContext {
            id: ws.head.id,
            title: ws.head.title,
            goal: ws.goal,
            state: ws.head.state,
            priority: ws.head.priority,
            write_folders: ws.head.folders,
            promises,
            playbooks,
            available_bridge_tools,
            enabled_tools,
            enabled_mcps,
        },
        trigger,
    })
}

/// Parameters to spawn an ephemeral Subagent attached to a workstream and its parent Lead.
#[derive(Clone, Debug)]
pub(crate) struct SpawnSubagentParams {
    pub workstream: WorkstreamId,
    pub parent_session: Option<HostSessionId>,
    pub label: String,
    pub task: String,
    pub capability: SubagentCapability,
    pub playbook_id: Option<PlaybookId>,
    pub model: Option<ModelName>,
}

/// Spawns an ephemeral `Subagent` session through `host.start`.
pub(crate) async fn spawn_subagent_session(
    host: &Host,
    store: &StoreHandle,
    data_dir: &Path,
    sandbox: &SandboxPaths,
    params: SpawnSubagentParams,
) -> Result<HostSessionId, String> {
    let data_dir = data_dir.to_owned();
    let sandbox = sandbox.clone();
    let setup = store
        .call(
            move |s| -> Result<Result<SessionSetup, String>, StoreError> {
                let ws = match s.workstream(&GetWorkstream {
                    id: params.workstream.clone(),
                }) {
                    Ok(ws) => ws,
                    Err(e) => return Ok(Err(format!("workstream {}: {e}", params.workstream))),
                };
                let settings = match s.agent_settings() {
                    Ok(st) => st,
                    Err(e) => return Ok(Err(format!("agent settings: {e}"))),
                };
                let inherited_pb = params.playbook_id.as_ref().and_then(|pb_id| {
                    s.get_playbook(pb_id).ok().map(|pb| InheritedPlaybook {
                        id: pb.id,
                        name: pb.name,
                        prompt: pb.prompt,
                    })
                });
                let pb_model = params
                    .playbook_id
                    .as_ref()
                    .and_then(|pb_id| s.get_playbook(pb_id).ok())
                    .and_then(|pb| pb.model);
                let model = params
                    .model
                    .or(pb_model)
                    .map(|m| m.as_str().to_owned())
                    .unwrap_or_else(|| settings.subagent.default_model.as_str().to_owned());
                let (tool_policy, active_mcps, effective) = resolve_ws_tools(
                    s,
                    &sandbox,
                    &params.workstream,
                    AgentKind::Subagent,
                    params.capability,
                );
                let raw_folders: Vec<PathBuf> = ws.head.folders.iter().map(PathBuf::from).collect();
                let write_dirs = if effective.needs_write_dirs() {
                    canonical_existing(&raw_folders)
                } else {
                    Vec::new()
                };
                let deny_read = default_deny_read_with_socket(
                    sandbox.home.as_deref(),
                    sandbox.data_dir.as_deref(),
                    sandbox.runtime_dir.as_deref(),
                    sandbox.api_socket.as_deref(),
                );
                let nonce = match Nonce::fresh() {
                    Ok(n) => n,
                    Err(e) => return Ok(Err(format!("nonce: {e}"))),
                };
                let task_input = SubagentTask {
                    label: params.label.clone(),
                    task: params.task,
                    capability: params.capability,
                    write_folders: write_dirs.iter().map(|p| p.display().to_string()).collect(),
                    workstream_id: Some(params.workstream.clone()),
                    workstream_summary: Some(ws.head.title),
                    playbook: inherited_pb,
                    enabled_tools: effective
                        .extra_builtins()
                        .into_iter()
                        .map(|t| t.name().to_owned())
                        .collect(),
                    enabled_mcps: effective.extra_mcp_names(),
                };
                let rendered = match build_subagent_prompt(&nonce, &task_input) {
                    Ok(t) => t,
                    Err(e) => return Ok(Err(format!("subagent prompt: {e}"))),
                };
                let sub_id = match armageddon_core::ids::session_id(jiff::Timestamp::now()) {
                    Ok(id) => id,
                    Err(e) => return Ok(Err(format!("session id: {e}"))),
                };
                let cwd = match ensure_empty_session_dir(&data_dir, sub_id.as_str()) {
                    Ok(d) => d,
                    Err(e) => return Ok(Err(e)),
                };
                Ok(Ok(SessionSetup {
                    kind: AgentKind::Subagent,
                    capability: params.capability,
                    cwd,
                    write_dirs,
                    deny_read,
                    sandbox_dir: Some(data_dir.join("run")),
                    model: Some(model),
                    prompt: Some(SUBAGENT_SYSTEM_PROMPT.to_owned()),
                    budget_usd: settings.subagent.per_run_micros.map(usd),
                    workstream: Some(params.workstream),
                    parent_session: params.parent_session,
                    label: Some(params.label),
                    playbook_id: params.playbook_id,
                    first: Turn::of(rendered, TurnKind::First),
                    ends: Ends::Done,
                    proposes: Proposes::Any,
                    nonce: Some(nonce),
                    tool_policy,
                    active_mcps,
                }))
            },
        )
        .await
        .map_err(|e| e.to_string())??;

    host.start(setup).await.map_err(|e| e.to_string())
}

/// Removes Claude leftovers and the daemon-owned empty session directory for deleted sessions.
pub(crate) fn cleanup_deleted_session_dirs(
    data_dir: &Path,
    workstream: &WorkstreamId,
    sessions: &[HostSessionId],
) {
    let ws_dir = data_dir.join("sessions").join(workstream.as_str());
    let _ = std::fs::remove_dir_all(&ws_dir);
    for sid in sessions {
        let sub_dir = data_dir.join("sessions").join(sid.as_str());
        let _ = std::fs::remove_dir_all(&sub_dir);
    }
}

const EVENT_WAKE_COALESCE: Duration = Duration::from_millis(25);

struct WakeDeliveryCtx {
    host: Host,
    store: StoreHandle,
    links: Arc<Links>,
    changes: Arc<Changes>,
    data_dir: PathBuf,
    sandbox: SandboxPaths,
}

/// Background worker delivering coalesced `Events` wakes and other Lead wake triggers.
pub(super) async fn deliver_wakes(
    host: Host,
    store: StoreHandle,
    links: Arc<Links>,
    changes: Arc<Changes>,
    data_dir: PathBuf,
    sandbox: SandboxPaths,
    rx: UnboundedReceiver<LeadWake>,
) {
    let ctx = WakeDeliveryCtx {
        host,
        store,
        links,
        changes,
        data_dir,
        sandbox,
    };
    deliver_wakes_with_throttle(ctx, rx, LeadWakeThrottle::default()).await;
}

async fn deliver_wakes_with_throttle(
    ctx: WakeDeliveryCtx,
    mut rx: UnboundedReceiver<LeadWake>,
    mut throttle: LeadWakeThrottle,
) {
    let mut pending_events: BTreeSet<WorkstreamId> = BTreeSet::new();
    let mut deferred_events: BTreeMap<WorkstreamId, tokio::time::Instant> = BTreeMap::new();
    let mut other_wakes: Vec<LeadWake> = Vec::new();
    loop {
        if pending_events.is_empty() && other_wakes.is_empty() {
            if let Some(next_deferred) = earliest_deferred(&deferred_events) {
                tokio::select! {
                    maybe = rx.recv() => match maybe {
                        Some(first) => push_wake(
                            first,
                            &mut pending_events,
                            &mut deferred_events,
                            &mut other_wakes,
                        ),
                        None => return,
                    },
                    () = tokio::time::sleep_until(next_deferred) => {
                        promote_due_deferred(
                            &mut deferred_events,
                            &mut pending_events,
                            tokio::time::Instant::now().max(next_deferred),
                        );
                    }
                }
            } else {
                let Some(first) = rx.recv().await else {
                    return;
                };
                push_wake(
                    first,
                    &mut pending_events,
                    &mut deferred_events,
                    &mut other_wakes,
                );
            }
            if pending_events.is_empty() && other_wakes.is_empty() {
                continue;
            }
        }
        // Brief coalescing window so bursts of linked events wake the Lead in one batch.
        let deadline = tokio::time::Instant::now() + EVENT_WAKE_COALESCE;
        loop {
            tokio::select! {
                maybe = rx.recv() => match maybe {
                    Some(w) => push_wake(
                        w,
                        &mut pending_events,
                        &mut deferred_events,
                        &mut other_wakes,
                    ),
                    None => return,
                },
                () = tokio::time::sleep_until(deadline) => break,
            }
        }
        promote_due_deferred(
            &mut deferred_events,
            &mut pending_events,
            tokio::time::Instant::now(),
        );
        let ws_batch: Vec<WorkstreamId> = std::mem::take(&mut pending_events).into_iter().collect();
        for ws_id in ws_batch {
            match deliver_events_wake(&ctx, ws_id.clone(), &mut throttle).await {
                EventWakeOutcome::Deferred(until) => {
                    deferred_events.insert(ws_id, tokio::time::Instant::from_std(until));
                }
                EventWakeOutcome::Delivered | EventWakeOutcome::Skipped => {}
            }
        }
        for wake in std::mem::take(&mut other_wakes) {
            deliver_single_wake(&ctx, wake).await;
        }
    }
}

fn push_wake(
    wake: LeadWake,
    pending_events: &mut BTreeSet<WorkstreamId>,
    deferred_events: &mut BTreeMap<WorkstreamId, tokio::time::Instant>,
    other_wakes: &mut Vec<LeadWake>,
) {
    match wake {
        LeadWake::Events(ws) => {
            deferred_events.remove(&ws);
            pending_events.insert(ws);
        }
        other => other_wakes.push(other),
    }
}

fn earliest_deferred(
    deferred_events: &BTreeMap<WorkstreamId, tokio::time::Instant>,
) -> Option<tokio::time::Instant> {
    deferred_events.values().copied().min()
}

fn promote_due_deferred(
    deferred_events: &mut BTreeMap<WorkstreamId, tokio::time::Instant>,
    pending_events: &mut BTreeSet<WorkstreamId>,
    now: tokio::time::Instant,
) {
    deferred_events.retain(|ws, until| {
        if *until <= now {
            pending_events.insert(ws.clone());
            false
        } else {
            true
        }
    });
}

#[derive(Debug)]
pub(super) struct ReadyEventWake {
    pub(super) lead_id: HostSessionId,
    pub(super) turn: Turn,
    pub(super) event_keys: Vec<(BridgeId, EventId)>,
    pub(super) signatures: Vec<WakeSignature>,
}

#[derive(Debug)]
pub(super) enum PreparedEventWake {
    Empty,
    Deferred(Instant),
    DeliverNow(ReadyEventWake),
}

#[derive(Debug)]
pub(super) enum PrepareEventWakeError {
    Store(StoreCallError),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventWakeOutcome {
    Delivered,
    Deferred(Instant),
    Skipped,
}

pub(super) struct EventWakeEnv<'a> {
    pub(super) store: &'a StoreHandle,
    pub(super) changes: &'a Arc<Changes>,
    pub(super) data_dir: &'a Path,
    pub(super) sandbox: &'a SandboxPaths,
    pub(super) available_bridge_tools: Vec<String>,
}

pub(super) async fn prepare_event_wake(
    env: EventWakeEnv<'_>,
    ws_id: &WorkstreamId,
    throttle: &mut LeadWakeThrottle,
    now: Instant,
) -> Result<PreparedEventWake, PrepareEventWakeError> {
    let ws_read = ws_id.clone();
    let undelivered = env
        .store
        .call(move |s| s.undelivered_workstream_events(&ws_read))
        .await
        .map_err(PrepareEventWakeError::Store)?;
    if undelivered.is_empty() {
        return Ok(PreparedEventWake::Empty);
    }

    let event_keys: Vec<(BridgeId, EventId)> = undelivered
        .iter()
        .map(|ev| (ev.bridge.clone(), ev.event.id.clone()))
        .collect();
    let rollup = rollup_event_batch(&undelivered);

    if let ThrottleDecision::DeferUntil(until) = throttle.decide(ws_id, &rollup.signatures, now) {
        return Ok(PreparedEventWake::Deferred(until));
    }

    let changes_c = env.changes.clone();
    let data_dir_c = env.data_dir.to_owned();
    let sandbox_c = env.sandbox.clone();
    let ws_c = ws_id.clone();
    let available_bridge_tools = env.available_bridge_tools;
    let trigger = WakeTrigger::EventBatch {
        events: rollup.events,
        rolled_up: rollup.rolled_up,
    };

    let (lead_id, turn) = env
        .store
        .call(
            move |s| -> Result<Result<(HostSessionId, Turn), String>, StoreError> {
                let lead_id = match ensure_lead_session_in(
                    s,
                    &changes_c,
                    &data_dir_c,
                    &sandbox_c,
                    &ws_c,
                    jiff::Timestamp::now(),
                ) {
                    Ok(id) => id,
                    Err(e) => return Ok(Err(e)),
                };
                let wake_turn = match build_wake_turn_with_tools(
                    s,
                    available_bridge_tools,
                    &sandbox_c,
                    &ws_c,
                    trigger,
                ) {
                    Ok(w) => w,
                    Err(e) => return Ok(Err(e)),
                };
                let nonce = match Nonce::fresh() {
                    Ok(n) => n,
                    Err(e) => return Ok(Err(e.to_string())),
                };
                let rendered = match wake_turn.render(&nonce) {
                    Ok(t) => t,
                    Err(e) => return Ok(Err(e.to_string())),
                };
                Ok(Ok((lead_id, Turn::more(rendered))))
            },
        )
        .await
        .map_err(PrepareEventWakeError::Store)?
        .map_err(PrepareEventWakeError::Failed)?;

    Ok(PreparedEventWake::DeliverNow(ReadyEventWake {
        lead_id,
        turn,
        event_keys,
        signatures: rollup.signatures,
    }))
}

async fn deliver_events_wake(
    ctx: &WakeDeliveryCtx,
    ws_id: WorkstreamId,
    throttle: &mut LeadWakeThrottle,
) -> EventWakeOutcome {
    let now = tokio::time::Instant::now().into_std();
    let env = EventWakeEnv {
        store: &ctx.store,
        changes: &ctx.changes,
        data_dir: &ctx.data_dir,
        sandbox: &ctx.sandbox,
        available_bridge_tools: bridge_tools_from_links(&ctx.links),
    };
    let ready = match prepare_event_wake(env, &ws_id, throttle, now).await {
        Ok(PreparedEventWake::DeliverNow(ready)) => ready,
        Ok(PreparedEventWake::Empty) => return EventWakeOutcome::Skipped,
        Ok(PreparedEventWake::Deferred(until)) => {
            tracing::debug!(
                workstream = ws_id.as_str(),
                "deferring duplicate template-only Lead event wake"
            );
            return EventWakeOutcome::Deferred(until);
        }
        Err(PrepareEventWakeError::Failed(e)) => {
            tracing::warn!(
                workstream = ws_id.as_str(),
                error = %e,
                "could not prepare Lead event wake"
            );
            return EventWakeOutcome::Skipped;
        }
        Err(PrepareEventWakeError::Store(e)) => {
            tracing::warn!(
                workstream = ws_id.as_str(),
                error = %e,
                "store closed preparing Lead event wake"
            );
            return EventWakeOutcome::Skipped;
        }
    };

    let ReadyEventWake {
        lead_id,
        turn,
        event_keys,
        signatures,
    } = ready;

    match ctx.host.more(&lead_id, turn, 0).await {
        Ok(()) => {
            let ws_mark = ws_id.clone();
            let _ = ctx
                .store
                .call(move |s| {
                    let _ = s.mark_events_delivered(&ws_mark, &event_keys)?;
                    Ok(())
                })
                .await;
            throttle.record_delivered(&ws_id, &signatures, tokio::time::Instant::now().into_std());
            EventWakeOutcome::Delivered
        }
        Err(HostError::Ended) => {
            tracing::debug!(
                workstream = ws_id.as_str(),
                lead = lead_id.as_str(),
                "Lead session is ended; leaving events undelivered"
            );
            EventWakeOutcome::Skipped
        }
        Err(e) => {
            tracing::warn!(
                workstream = ws_id.as_str(),
                lead = lead_id.as_str(),
                error = %e,
                "could not queue Lead event wake"
            );
            EventWakeOutcome::Skipped
        }
    }
}

async fn deliver_single_wake(ctx: &WakeDeliveryCtx, wake: LeadWake) {
    let links_c = ctx.links.clone();
    let changes_c = ctx.changes.clone();
    let data_dir_c = ctx.data_dir.clone();
    let sandbox_c = ctx.sandbox.clone();
    let prep = ctx
        .store
        .call(
            move |s| -> Result<Option<(HostSessionId, Turn)>, StoreError> {
                let (ws_id, trigger, kind) = match wake {
                    LeadWake::Events(_) => return Ok(None),
                    LeadWake::FolderAdded { workstream, path } => (
                        workstream,
                        WakeTrigger::Custom {
                            note: "Write folder granted to this workstream.".to_owned(),
                            data: serde_json::json!({ "folder": path }),
                        },
                        TurnKind::More,
                    ),
                    LeadWake::StaleProposal { proposal, reason } => {
                        let Ok(p) =
                            s.proposal(&armageddon_proto::local_api::proposals::GetProposal {
                                id: proposal.clone(),
                            })
                        else {
                            return Ok(None);
                        };
                        let Some(ws_id) = p.brief.workstream.map(|w| w.id) else {
                            return Ok(None);
                        };
                        (
                            ws_id,
                            WakeTrigger::StaleProposal {
                                proposal_id: proposal.as_str().to_owned(),
                                reason,
                            },
                            TurnKind::More,
                        )
                    }
                    LeadWake::SubagentEnded {
                        workstream,
                        session,
                        label,
                        status,
                        summary,
                    } => (
                        workstream,
                        WakeTrigger::SubagentCompleted {
                            session_id: session,
                            label,
                            status,
                            summary,
                        },
                        TurnKind::More,
                    ),
                };
                let Ok(lead_id) = ensure_lead_session_in(
                    s,
                    &changes_c,
                    &data_dir_c,
                    &sandbox_c,
                    &ws_id,
                    jiff::Timestamp::now(),
                ) else {
                    return Ok(None);
                };
                let Ok(wake_turn) = build_wake_turn(s, &links_c, &sandbox_c, &ws_id, trigger)
                else {
                    return Ok(None);
                };
                let Ok(nonce) = Nonce::fresh() else {
                    return Ok(None);
                };
                let Ok(rendered) = wake_turn.render(&nonce) else {
                    return Ok(None);
                };
                Ok(Some((lead_id, Turn::of(rendered, kind))))
            },
        )
        .await;

    let Ok(Some((lead_id, turn))) = prep else {
        return;
    };
    if let Err(e) = ctx.host.more(&lead_id, turn, 0).await {
        tracing::debug!(lead = lead_id.as_str(), error = %e, "could not queue Lead wake");
    }
}

/// Background worker spawning accepted `Suggestion::SubagentLaunch` requests immediately.
pub(super) async fn deliver_subagent_launches(
    host: Host,
    store: StoreHandle,
    data_dir: PathBuf,
    sandbox: SandboxPaths,
    mut rx: UnboundedReceiver<SubagentLaunchRequest>,
) {
    while let Some(req) = rx.recv().await {
        let Some(ws_id) = req.workstream else {
            tracing::warn!(
                proposal = req.proposal.as_str(),
                "subagent.launch without workstream"
            );
            continue;
        };
        let parent_session = {
            let ws_c = ws_id.clone();
            store
                .call(move |s| {
                    Ok(s.workstream(&GetWorkstream { id: ws_c })
                        .ok()
                        .and_then(|w| w.head.lead_session))
                })
                .await
                .ok()
                .flatten()
        };
        let res = spawn_subagent_session(
            &host,
            &store,
            &data_dir,
            &sandbox,
            SpawnSubagentParams {
                workstream: ws_id.clone(),
                parent_session,
                label: req.title,
                task: req.task,
                capability: req.capability,
                playbook_id: None,
                model: req.model,
            },
        )
        .await;
        if let Err(e) = res {
            tracing::warn!(
                workstream = ws_id.as_str(),
                proposal = req.proposal.as_str(),
                error = %e,
                "failed to spawn accepted subagent.launch"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use armageddon_agents::lead::{LeadWakeThrottle, MAX_SAMPLES_PER_TEMPLATE, rollup_event_batch};
    use armageddon_core::store::{
        CategorizeAction, CategorizeItem, FastLinkBatch, Mode, Registration, Store,
    };
    use armageddon_proto::local_api::ids::WorkstreamId;
    use armageddon_proto::local_api::workstreams::{CreateWorkstream, GetWorkstream, Priority};
    use armageddon_proto::{BridgeId, Event, OpaqueId, PerItem, Timestamp};
    use serde_json::json;

    use super::{
        EventWakeEnv, PreparedEventWake, SandboxPaths, earliest_deferred, prepare_event_wake,
        promote_due_deferred, push_wake,
    };
    use crate::changes::{Changes, LeadWake};
    use crate::store::{StoreHandle, StoreThread};

    fn ts(hms: &str) -> Timestamp {
        format!("2026-12-20T{hms}Z").parse().unwrap()
    }

    fn register_bridge(s: &mut Store, id: &str, name: &str, port: u16) -> BridgeId {
        let bridge = BridgeId::try_from(id).unwrap();
        let reg = Registration {
            id: bridge.clone(),
            name: name.into(),
            mode: Mode::Url(format!("http://127.0.0.1:{port}").parse().unwrap()),
            enabled: true,
            created_at: ts("08:00:00"),
            removing: false,
        };
        s.insert_bridge(&reg).unwrap();
        bridge
    }

    fn splunk_event(i: usize, tenant: &str, host: &str) -> Event {
        let min = (i / 60) % 60;
        let sec = i % 60;
        let at = format!("2026-12-20T10:{min:02}:{sec:02}Z");
        serde_json::from_value(json!({
            "id": format!("splunk:event:app~8~4E1F:8:{i}@1797328500{i:03}"),
            "kind": "query.result",
            "occurred_at": at,
            "scope": "query:gw-errors",
            "subject": "splunk:search:armageddon/gw-errors",
            "text": format!(
                "{at} ERROR req=a9f3c12b tenant={tenant} timeout connecting to db shard {i} (10.0.1.8:5432)"
            ),
            "fields": {"index": "prod", "host": host},
        }))
        .unwrap()
    }

    fn slack_event(id: &str, occurred_at: &str, text: &str) -> Event {
        serde_json::from_value(json!({
            "id": id,
            "kind": "message.mention",
            "occurred_at": occurred_at,
            "scope": "channel:C1",
            "subject": id,
            "text": text,
            "mentions_me": true,
        }))
        .unwrap()
    }

    fn extract_wake_json(rendered: &str) -> serde_json::Value {
        let (_, after_open) = rendered
            .split_once("<<<DATA ")
            .expect("rendered wake turn must contain <<<DATA marker");
        let (_, after_header) = after_open
            .split_once(">>>\n")
            .expect("rendered wake turn must close <<<DATA header");
        let (json_body, _) = after_header
            .split_once("\n<<<END DATA ")
            .expect("rendered wake turn must contain <<<END DATA marker");
        serde_json::from_str(json_body).expect("<<<DATA>>> payload must be valid JSON")
    }

    async fn ingest_and_link(
        store: &StoreHandle,
        bridge: BridgeId,
        ws_id: WorkstreamId,
        events: Vec<Event>,
        at: Timestamp,
    ) {
        let expected = u32::try_from(events.len()).unwrap();
        store
            .call(move |s| {
                let items: Vec<PerItem<Event>> =
                    events.iter().cloned().map(PerItem::Valid).collect();
                let receipt = s.ingest_events_with_changes(&bridge, &items, at.as_jiff())?;
                assert!(
                    receipt.response.rejected.is_empty(),
                    "unexpected rejected events: {:?}",
                    receipt.response.rejected
                );
                assert_eq!(receipt.response.accepted, expected);
                let link_items: Vec<CategorizeItem> = events
                    .into_iter()
                    .map(|ev| CategorizeItem {
                        bridge: bridge.clone(),
                        event_id: ev.id,
                        why: Some("test link".into()),
                        action: CategorizeAction::Link {
                            workstream_ids: vec![ws_id.clone()],
                        },
                        fast_link_key: None,
                    })
                    .collect();
                s.apply_fast_links(&FastLinkBatch {
                    at,
                    through: None,
                    items: link_items,
                    rules: Vec::new(),
                })
                .unwrap();
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn prepare_event_wake_rolls_up_200_splunk_errors_and_marks_all_delivered() {
        let tmp = tempfile::tempdir().unwrap();
        let (thread, store) = StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
        let changes = Arc::new(Changes::new());

        let (splunk, ws_id) = store
            .call(|s| {
                let splunk = register_bridge(s, "splunk", "Splunk", 47891);
                let (ws, _) = s
                    .create_workstream(
                        &CreateWorkstream {
                            key: OpaqueId::try_from("ws-rollup-200").unwrap(),
                            title: "Gateway DB timeouts".into(),
                            goal: Some("Investigate shard timeouts".into()),
                            priority: Priority::High,
                            links: Vec::new(),
                            folders: Vec::new(),
                        },
                        ts("09:00:00").as_jiff(),
                    )
                    .unwrap();
                Ok((splunk, ws.id))
            })
            .await
            .unwrap();

        let events: Vec<Event> = (0..200)
            .map(|i| {
                let tenant = match i % 3 {
                    0 => "acme_corp",
                    1 => "globex_inc",
                    _ => "initech",
                };
                let host = format!("web-{:02}", i % 6);
                splunk_event(i, tenant, &host)
            })
            .collect();
        ingest_and_link(&store, splunk, ws_id.clone(), events, ts("10:10:00")).await;

        let mut throttle = LeadWakeThrottle::new(Duration::from_millis(50), 10, 50);
        let t0 = Instant::now();
        let prepared = prepare_event_wake(
            EventWakeEnv {
                store: &store,
                changes: &changes,
                data_dir: tmp.path(),
                sandbox: &SandboxPaths::default(),
                available_bridge_tools: Vec::new(),
            },
            &ws_id,
            &mut throttle,
            t0,
        )
        .await
        .unwrap();

        let PreparedEventWake::DeliverNow(ready) = prepared else {
            panic!("expected DeliverNow, got {prepared:?}");
        };
        assert_eq!(ready.event_keys.len(), 200);

        let payload = extract_wake_json(&ready.turn.text);
        let trigger = &payload["trigger"];
        assert_eq!(trigger["trigger"], "event_batch");
        assert_eq!(
            trigger["events"].as_array().unwrap().len(),
            MAX_SAMPLES_PER_TEMPLATE
        );
        let rolled_up = trigger["rolled_up"].as_array().unwrap();
        assert_eq!(rolled_up.len(), 1);
        assert_eq!(rolled_up[0]["total_count"], 200);
        assert_eq!(rolled_up[0]["omitted_count"], 197);

        let ws_mark = ws_id.clone();
        let keys = ready.event_keys;
        let marked = store
            .call(move |s| s.mark_events_delivered(&ws_mark, &keys))
            .await
            .unwrap();
        assert_eq!(marked, 200);

        let ws_check = ws_id.clone();
        let remaining = store
            .call(move |s| s.undelivered_workstream_events(&ws_check))
            .await
            .unwrap();
        assert!(remaining.is_empty());

        drop(store);
        thread.join();
    }

    #[tokio::test]
    async fn prepare_event_wake_defers_duplicate_wave_and_breaks_through_on_slack_or_expiry() {
        let tmp = tempfile::tempdir().unwrap();
        let (thread, store) = StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
        let changes = Arc::new(Changes::new());

        let (splunk, slack, ws_id) = store
            .call(|s| {
                let splunk = register_bridge(s, "splunk", "Splunk", 47891);
                let slack = register_bridge(s, "slack", "Slack", 47892);
                let (ws, _) = s
                    .create_workstream(
                        &CreateWorkstream {
                            key: OpaqueId::try_from("ws-throttle-waves").unwrap(),
                            title: "Gateway DB timeouts".into(),
                            goal: None,
                            priority: Priority::High,
                            links: Vec::new(),
                            folders: Vec::new(),
                        },
                        ts("09:00:00").as_jiff(),
                    )
                    .unwrap();
                Ok((splunk, slack, ws.id))
            })
            .await
            .unwrap();

        let cooldown = Duration::from_millis(50);
        let mut throttle = LeadWakeThrottle::new(cooldown, 10, 50);
        let t0 = Instant::now();

        // Wave 1: 20 matching Splunk errors deliver immediately.
        let wave1: Vec<Event> = (0..20)
            .map(|i| splunk_event(i, "acme_corp", "web-01"))
            .collect();
        ingest_and_link(&store, splunk.clone(), ws_id.clone(), wave1, ts("10:01:00")).await;

        let PreparedEventWake::DeliverNow(ready1) = prepare_event_wake(
            EventWakeEnv {
                store: &store,
                changes: &changes,
                data_dir: tmp.path(),
                sandbox: &SandboxPaths::default(),
                available_bridge_tools: Vec::new(),
            },
            &ws_id,
            &mut throttle,
            t0,
        )
        .await
        .unwrap() else {
            panic!("expected wave 1 to deliver immediately");
        };
        assert_eq!(ready1.event_keys.len(), 20);
        let ws_mark1 = ws_id.clone();
        let keys1 = ready1.event_keys;
        store
            .call(move |s| {
                let _ = s.mark_events_delivered(&ws_mark1, &keys1)?;
                Ok(())
            })
            .await
            .unwrap();
        throttle.record_delivered(&ws_id, &ready1.signatures, t0);

        // Wave 2: 10 identical Splunk errors within cooldown defer and stay undelivered.
        let wave2: Vec<Event> = (20..30)
            .map(|i| splunk_event(i, "globex_inc", "web-02"))
            .collect();
        ingest_and_link(&store, splunk.clone(), ws_id.clone(), wave2, ts("10:02:00")).await;

        let t1 = t0 + Duration::from_millis(10);
        let deferred = prepare_event_wake(
            EventWakeEnv {
                store: &store,
                changes: &changes,
                data_dir: tmp.path(),
                sandbox: &SandboxPaths::default(),
                available_bridge_tools: Vec::new(),
            },
            &ws_id,
            &mut throttle,
            t1,
        )
        .await
        .unwrap();
        assert!(
            matches!(deferred, PreparedEventWake::Deferred(until) if until == t0 + cooldown),
            "expected Deferred(t0 + cooldown), got {deferred:?}"
        );

        let ws_check = ws_id.clone();
        let still_undelivered = store
            .call(move |s| s.undelivered_workstream_events(&ws_check))
            .await
            .unwrap();
        assert_eq!(still_undelivered.len(), 10);

        // Adding 1 Slack message (entity event) immediately flips the decision to DeliverNow
        // carrying both the Slack message and the rolled-up Wave 2 Splunk errors.
        let slack_id = "slack:msg:C1:1734259000.000100";
        ingest_and_link(
            &store,
            slack,
            ws_id.clone(),
            vec![slack_event(
                slack_id,
                "2026-12-20T10:02:30Z",
                "Are payments still timing out?",
            )],
            ts("10:02:31"),
        )
        .await;

        let t2 = t0 + Duration::from_millis(20);
        let PreparedEventWake::DeliverNow(ready2) = prepare_event_wake(
            EventWakeEnv {
                store: &store,
                changes: &changes,
                data_dir: tmp.path(),
                sandbox: &SandboxPaths::default(),
                available_bridge_tools: Vec::new(),
            },
            &ws_id,
            &mut throttle,
            t2,
        )
        .await
        .unwrap() else {
            panic!("expected entity event to break through cooldown immediately");
        };
        assert_eq!(ready2.event_keys.len(), 11);

        let payload2 = extract_wake_json(&ready2.turn.text);
        let trigger2 = &payload2["trigger"];
        let evs2 = trigger2["events"].as_array().unwrap();
        assert_eq!(evs2.len(), 1 + MAX_SAMPLES_PER_TEMPLATE);
        assert_eq!(evs2[0]["event"]["id"], slack_id);
        let rolled2 = trigger2["rolled_up"].as_array().unwrap();
        assert_eq!(rolled2.len(), 1);
        assert_eq!(rolled2[0]["total_count"], 10);
        assert_eq!(rolled2[0]["omitted_count"], 7);

        let ws_mark2 = ws_id.clone();
        let keys2 = ready2.event_keys;
        store
            .call(move |s| {
                let _ = s.mark_events_delivered(&ws_mark2, &keys2)?;
                Ok(())
            })
            .await
            .unwrap();
        throttle.record_delivered(&ws_id, &ready2.signatures, t2);

        // Wave 3: 5 duplicate Splunk errors defer until cooldown expires, then deliver cleanly.
        let wave3: Vec<Event> = (30..35)
            .map(|i| splunk_event(i, "initech", "web-03"))
            .collect();
        ingest_and_link(&store, splunk, ws_id.clone(), wave3, ts("10:03:00")).await;

        let deferred3 = prepare_event_wake(
            EventWakeEnv {
                store: &store,
                changes: &changes,
                data_dir: tmp.path(),
                sandbox: &SandboxPaths::default(),
                available_bridge_tools: Vec::new(),
            },
            &ws_id,
            &mut throttle,
            t2 + Duration::from_millis(10),
        )
        .await
        .unwrap();
        assert!(matches!(
            deferred3,
            PreparedEventWake::Deferred(until) if until == t2 + cooldown
        ));

        let PreparedEventWake::DeliverNow(ready3) = prepare_event_wake(
            EventWakeEnv {
                store: &store,
                changes: &changes,
                data_dir: tmp.path(),
                sandbox: &SandboxPaths::default(),
                available_bridge_tools: Vec::new(),
            },
            &ws_id,
            &mut throttle,
            t2 + cooldown,
        )
        .await
        .unwrap() else {
            panic!("expected wave 3 to deliver once cooldown expires");
        };
        assert_eq!(ready3.event_keys.len(), 5);
        let payload3 = extract_wake_json(&ready3.turn.text);
        let rolled3 = payload3["trigger"]["rolled_up"].as_array().unwrap();
        assert_eq!(rolled3.len(), 1);
        assert_eq!(rolled3[0]["total_count"], 5);
        assert_eq!(rolled3[0]["omitted_count"], 2);

        drop(store);
        thread.join();
    }

    #[tokio::test]
    async fn deferred_wake_skips_lead_creation_and_scheduler_helpers_promote_due() {
        let tmp = tempfile::tempdir().unwrap();
        let (thread, store) = StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
        let changes = Arc::new(Changes::new());

        let (splunk, ws_id) = store
            .call(|s| {
                let splunk = register_bridge(s, "splunk", "Splunk", 47891);
                let (ws, _) = s
                    .create_workstream(
                        &CreateWorkstream {
                            key: OpaqueId::try_from("ws-defer-no-lead").unwrap(),
                            title: "No Lead created on defer".into(),
                            goal: None,
                            priority: Priority::Normal,
                            links: Vec::new(),
                            folders: Vec::new(),
                        },
                        ts("09:00:00").as_jiff(),
                    )
                    .unwrap();
                Ok((splunk, ws.id))
            })
            .await
            .unwrap();

        let wave: Vec<Event> = (0..5)
            .map(|i| splunk_event(i, "acme_corp", "web-01"))
            .collect();
        ingest_and_link(&store, splunk, ws_id.clone(), wave, ts("10:04:00")).await;

        let ws_read = ws_id.clone();
        let undelivered = store
            .call(move |s| s.undelivered_workstream_events(&ws_read))
            .await
            .unwrap();
        let rollup = rollup_event_batch(&undelivered);

        let cooldown = Duration::from_millis(50);
        let mut throttle = LeadWakeThrottle::new(cooldown, 10, 50);
        let t0 = Instant::now();
        throttle.record_delivered(&ws_id, &rollup.signatures, t0);

        let outcome = prepare_event_wake(
            EventWakeEnv {
                store: &store,
                changes: &changes,
                data_dir: tmp.path(),
                sandbox: &SandboxPaths::default(),
                available_bridge_tools: Vec::new(),
            },
            &ws_id,
            &mut throttle,
            t0 + Duration::from_millis(10),
        )
        .await
        .unwrap();
        assert!(matches!(
            outcome,
            PreparedEventWake::Deferred(until) if until == t0 + cooldown
        ));

        let ws_check = ws_id.clone();
        let lead_session = store
            .call(move |s| {
                Ok(s.workstream(&GetWorkstream { id: ws_check })
                    .unwrap()
                    .head
                    .lead_session)
            })
            .await
            .unwrap();
        assert!(lead_session.is_none());

        drop(store);
        thread.join();

        // Scheduler helpers: earliest deadline, cancellation on new wake, and promotion on due.
        let ws_a: WorkstreamId = "ws_01JFW000000000000000000001".parse().unwrap();
        let ws_b: WorkstreamId = "ws_01JFW000000000000000000002".parse().unwrap();
        let base = tokio::time::Instant::now();
        let mut pending = BTreeSet::new();
        let mut deferred = BTreeMap::new();
        let mut other = Vec::new();
        deferred.insert(ws_a.clone(), base + Duration::from_millis(50));
        deferred.insert(ws_b.clone(), base + Duration::from_millis(120));

        assert_eq!(
            earliest_deferred(&deferred),
            Some(base + Duration::from_millis(50))
        );

        push_wake(
            LeadWake::Events(ws_b.clone()),
            &mut pending,
            &mut deferred,
            &mut other,
        );
        assert!(pending.contains(&ws_b));
        assert!(!deferred.contains_key(&ws_b));
        assert!(deferred.contains_key(&ws_a));

        promote_due_deferred(
            &mut deferred,
            &mut pending,
            base + Duration::from_millis(49),
        );
        assert!(!pending.contains(&ws_a));
        assert!(deferred.contains_key(&ws_a));

        promote_due_deferred(
            &mut deferred,
            &mut pending,
            base + Duration::from_millis(50),
        );
        assert!(pending.contains(&ws_a));
        assert!(deferred.is_empty());
        assert_eq!(earliest_deferred(&deferred), None);
        assert!(other.is_empty());
    }

    #[test]
    fn build_wake_turn_includes_state_and_excludes_completed_promises() {
        use armageddon_agents::lead::WakeTrigger;
        use armageddon_proto::local_api::workstreams::{
            AddCommitment, UpdateCommitment, WorkstreamState,
        };

        let mut store = Store::open_in_memory().unwrap();
        let (head, _) = store
            .create_workstream(
                &CreateWorkstream {
                    key: OpaqueId::try_from("ws-wake-ctx").unwrap(),
                    title: "PAY-77".into(),
                    goal: Some("Finish rollout".into()),
                    priority: Priority::High,
                    links: vec![],
                    folders: vec![],
                },
                ts("09:00:00").as_jiff(),
            )
            .unwrap();
        let ws_id = head.id;
        store
            .set_workstream_state(
                &armageddon_proto::local_api::workstreams::SetWorkstreamState {
                    id: ws_id.clone(),
                    state: WorkstreamState::Done,
                },
                ts("09:05:00").as_jiff(),
            )
            .unwrap();

        let done_cmt = store
            .add_commitment(
                &AddCommitment {
                    workstream: ws_id.clone(),
                    to: None,
                    text: "Already shipped".into(),
                    due: None,
                },
                ts("09:01:00").as_jiff(),
            )
            .unwrap();
        store
            .update_commitment(
                &UpdateCommitment {
                    id: done_cmt.id,
                    to: None,
                    text: None,
                    due: None,
                    done: Some(true),
                },
                ts("09:02:00").as_jiff(),
            )
            .unwrap();
        let open_cmt = store
            .add_commitment(
                &AddCommitment {
                    workstream: ws_id.clone(),
                    to: None,
                    text: "Still pending".into(),
                    due: None,
                },
                ts("09:03:00").as_jiff(),
            )
            .unwrap();

        let turn = super::build_wake_turn_with_tools(
            &store,
            Vec::new(),
            &SandboxPaths::default(),
            &ws_id,
            WakeTrigger::UserChat {
                message: "Status?".into(),
            },
        )
        .unwrap();
        assert_eq!(turn.workstream.state, WorkstreamState::Done);
        assert_eq!(turn.workstream.promises.len(), 1);
        assert_eq!(turn.workstream.promises[0].id, open_cmt.id.as_str());
        assert_eq!(turn.workstream.promises[0].text, "Still pending");
    }
}
