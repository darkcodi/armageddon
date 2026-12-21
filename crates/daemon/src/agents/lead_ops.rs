//! Persistent Workstream Lead lifecycle, coalesced event wakes, and ephemeral Subagent spawning.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::host::{
    Ends, Host, HostError, HostSessionId, SessionRecord as HostSessionRecord, SessionSetup, Turn,
    TurnKind,
};
use armageddon_agents::lead::{
    PlaybookStrip, PromiseSummary, SYSTEM_PROMPT as LEAD_SYSTEM_PROMPT, WakeTrigger, WakeTurn,
    WorkstreamContext,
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
use crate::store::StoreHandle;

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
    let setup = SessionSetup {
        kind: AgentKind::Lead,
        capability: SubagentCapability::ReadOnly,
        cwd,
        write_dirs: Vec::new(),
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
        .map(|c| PromiseSummary {
            id: c.id.as_str().to_owned(),
            to: c.to.map(|a| a.name),
            text: c.text,
            due: c.due.map(|d| d.to_string()),
        })
        .collect();
    let hellos = links.live_hellos();
    let available_bridge_tools = armageddon_agents::mcp::dynamic::tools_from_hellos(&hellos)
        .into_iter()
        .map(|t| t.mcp_name)
        .collect();
    Ok(WakeTurn {
        workstream: WorkstreamContext {
            id: ws.head.id,
            title: ws.head.title,
            goal: ws.goal,
            priority: ws.head.priority,
            write_folders: ws.head.folders,
            promises,
            playbooks,
            available_bridge_tools,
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
                let raw_folders: Vec<PathBuf> = ws.head.folders.iter().map(PathBuf::from).collect();
                let write_dirs = match params.capability {
                    SubagentCapability::WriteFolders => canonical_existing(&raw_folders),
                    SubagentCapability::ReadOnly => Vec::new(),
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

/// Background worker delivering coalesced `Events` wakes and other Lead wake triggers.
pub(super) async fn deliver_wakes(
    host: Host,
    store: StoreHandle,
    links: Arc<Links>,
    changes: Arc<Changes>,
    data_dir: PathBuf,
    sandbox: SandboxPaths,
    mut rx: UnboundedReceiver<LeadWake>,
) {
    let mut pending_events: BTreeSet<WorkstreamId> = BTreeSet::new();
    let mut other_wakes: Vec<LeadWake> = Vec::new();
    loop {
        if pending_events.is_empty() && other_wakes.is_empty() {
            let Some(first) = rx.recv().await else {
                return;
            };
            push_wake(first, &mut pending_events, &mut other_wakes);
        }
        // Brief coalescing window so bursts of linked events wake the Lead in one batch.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(25);
        loop {
            tokio::select! {
                maybe = rx.recv() => match maybe {
                    Some(w) => push_wake(w, &mut pending_events, &mut other_wakes),
                    None => return,
                },
                () = tokio::time::sleep_until(deadline) => break,
            }
        }
        let ws_batch: Vec<WorkstreamId> = std::mem::take(&mut pending_events).into_iter().collect();
        for ws_id in ws_batch {
            deliver_events_wake(&host, &store, &links, &changes, &data_dir, &sandbox, ws_id).await;
        }
        for wake in std::mem::take(&mut other_wakes) {
            deliver_single_wake(&host, &store, &links, &changes, &data_dir, &sandbox, wake).await;
        }
    }
}

fn push_wake(
    wake: LeadWake,
    pending_events: &mut BTreeSet<WorkstreamId>,
    other_wakes: &mut Vec<LeadWake>,
) {
    match wake {
        LeadWake::Events(ws) => {
            pending_events.insert(ws);
        }
        other => other_wakes.push(other),
    }
}

type EventWakePrep = (HostSessionId, Turn, Vec<(BridgeId, EventId)>);

async fn deliver_events_wake(
    host: &Host,
    store: &StoreHandle,
    links: &Arc<Links>,
    changes: &Arc<Changes>,
    data_dir: &Path,
    sandbox: &SandboxPaths,
    ws_id: WorkstreamId,
) {
    let links_c = links.clone();
    let changes_c = changes.clone();
    let data_dir_c = data_dir.to_owned();
    let sandbox_c = sandbox.clone();
    let ws_c = ws_id.clone();
    let prep = store
        .call(
            move |s| -> Result<Result<Option<EventWakePrep>, String>, StoreError> {
                let undelivered = s.undelivered_workstream_events(&ws_c)?;
                if undelivered.is_empty() {
                    return Ok(Ok(None));
                }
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
                let event_keys: Vec<(BridgeId, EventId)> = undelivered
                    .iter()
                    .map(|ev| (ev.bridge.clone(), ev.event.id.clone()))
                    .collect();
                let event_json: Vec<serde_json::Value> = undelivered
                    .into_iter()
                    .filter_map(|ev| serde_json::to_value(ev).ok())
                    .collect();
                let wake_turn = match build_wake_turn(
                    s,
                    &links_c,
                    &ws_c,
                    WakeTrigger::EventBatch { events: event_json },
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
                Ok(Ok(Some((lead_id, Turn::more(rendered), event_keys))))
            },
        )
        .await;

    let (lead_id, turn, event_keys) = match prep {
        Ok(Ok(Some(v))) => v,
        Ok(Ok(None)) => return,
        Ok(Err(e)) => {
            tracing::warn!(workstream = ws_id.as_str(), error = %e, "could not prepare Lead event wake");
            return;
        }
        Err(e) => {
            tracing::warn!(workstream = ws_id.as_str(), error = %e, "store closed preparing Lead event wake");
            return;
        }
    };

    match host.more(&lead_id, turn, 0).await {
        Ok(()) => {
            let ws_mark = ws_id.clone();
            let _ = store
                .call(move |s| {
                    let _ = s.mark_events_delivered(&ws_mark, &event_keys)?;
                    Ok(())
                })
                .await;
        }
        Err(HostError::Ended) => {
            tracing::debug!(
                workstream = ws_id.as_str(),
                lead = lead_id.as_str(),
                "Lead session is ended; leaving events undelivered"
            );
        }
        Err(e) => {
            tracing::warn!(
                workstream = ws_id.as_str(),
                lead = lead_id.as_str(),
                error = %e,
                "could not queue Lead event wake"
            );
        }
    }
}

async fn deliver_single_wake(
    host: &Host,
    store: &StoreHandle,
    links: &Arc<Links>,
    changes: &Arc<Changes>,
    data_dir: &Path,
    sandbox: &SandboxPaths,
    wake: LeadWake,
) {
    let links_c = links.clone();
    let changes_c = changes.clone();
    let data_dir_c = data_dir.to_owned();
    let sandbox_c = sandbox.clone();
    let prep = store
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
                let Ok(wake_turn) = build_wake_turn(s, &links_c, &ws_id, trigger) else {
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
    if let Err(e) = host.more(&lead_id, turn, 0).await {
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
