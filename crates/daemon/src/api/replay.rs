//! `triage.replay` (Proposal §9): re-run Stage-1 triage over selected stored events in
//! dry-run mode (default) or "run for real" mode, comparing old vs. new decisions side-by-side.

use std::collections::HashMap;

use armageddon_agents::host::{BudgetVerdict, HostError, IntakeStore};
use armageddon_agents::mcp::dynamic::tools_from_hellos;
use armageddon_agents::playbook::generic::{GenericPlaybookInput, GenericPlaybookRun};
use armageddon_agents::prompt::Nonce;
use armageddon_agents::triage::{
    EventKey, Fallback, Floor, OpenWork, Rule, Skip, TriageEvent, TriagePlaybook, Verdict, Why,
    WorkstreamOp, replay_events,
};
use armageddon_core::store::{CallError, NewEventDecision, StoredEvent};
use armageddon_proto::error::Problem;
use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::ids::{SessionId, WorkstreamId};
use armageddon_proto::local_api::playbooks::Playbook;
use armageddon_proto::local_api::triage::{
    EventTriage, ReplayComparison, ReplayContext, ReplayTriage, ReplayTriageResult, TriageOutcome,
    WorkstreamDecision,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use armageddon_proto::text::cleaned;
use armageddon_proto::{Event, Timestamp};
use serde_json::Value;

use super::Ctx;
use crate::agents::open_work_from_core;

struct PreparedEvent {
    stored: StoredEvent,
    old: Option<EventTriage>,
    open_work: OpenWork,
}

fn invalid(problems: Vec<Problem>) -> ApiError {
    let mut error = ApiError::invalid_params(
        problems.first().map(|p| p.path.clone()),
        "invalid replay parameters",
    );
    error.details.problems = problems;
    error
}

fn event_title(event: &Event) -> String {
    for raw in [event.title.as_deref(), event.subject_title.as_deref()]
        .into_iter()
        .flatten()
    {
        let clean = cleaned(raw, MAX_LABEL_CHARS);
        if !clean.is_empty() {
            return clean;
        }
    }
    cleaned(event.kind.as_str(), MAX_LABEL_CHARS)
}

fn skipped_decision(
    at: Timestamp,
    stored: &StoredEvent,
    workstream: WorkstreamDecision,
    skip: Skip,
) -> EventTriage {
    let (short, reason) = match skip {
        Skip::History => (
            "historical backfill",
            "Skipped: occurred before scope tracking began.",
        ),
        Skip::Tombstone => (
            "deleted at source",
            "Skipped: event was deleted at the source.",
        ),
        Skip::Mine => ("own message", "Skipped: your own message or action."),
        Skip::ArmageddonSent => (
            "sent by Armageddon",
            "Skipped: echo of an action sent by Armageddon.",
        ),
        Skip::Superseded => (
            "superseded by newer revision",
            "Skipped: superseded by a newer revision.",
        ),
    };
    EventTriage {
        record_seq: None,
        at,
        bridge: stored.bridge.clone(),
        event_id: stored.event.id.clone(),
        event_revision: stored.revision,
        outcome: TriageOutcome::Skipped {
            reason: short.to_owned(),
        },
        playbook: None,
        workstream,
        needs_you: false,
        reason: reason.to_owned(),
        runs: Vec::new(),
        dismissed: false,
        dismissed_at: None,
    }
}

fn verdict_decision(
    at: Timestamp,
    stored: &StoredEvent,
    workstream: WorkstreamDecision,
    verdict: &Verdict,
) -> EventTriage {
    let playbook = verdict.playbook.as_ref().map(|p| p.as_str().to_owned());
    let (outcome, reason) = match &verdict.why {
        Why::Rule { rule } => {
            let text = match rule {
                Rule::Answered => "Answered by your reply in the thread.",
                Rule::ReviewRequested => "Review requested directly.",
                Rule::Alert => "Serious alert triggered investigation.",
                Rule::AlertResolved => "Alert resolved.",
            };
            (TriageOutcome::Decided, text.to_owned())
        }
        Why::Model { why, raised } => {
            let trimmed = why.trim();
            let reason = if !trimmed.is_empty() {
                trimmed.to_owned()
            } else {
                match raised {
                    Some(Floor::DirectMessage) => "Kept visible: direct message.".to_owned(),
                    Some(Floor::Mention) => "Kept visible: mentioned you.".to_owned(),
                    Some(Floor::Assigned) => "Kept visible: assigned to you.".to_owned(),
                    None => "Triaged by model.".to_owned(),
                }
            };
            (TriageOutcome::Decided, reason)
        }
        Why::Fallback { fallback } => {
            let (short, reason) = match fallback {
                Fallback::CallFailed { .. } => (
                    "model call failed",
                    "Fallback: triage model call failed; surfaced for review.",
                ),
                Fallback::Missing => (
                    "missing verdict",
                    "Fallback: model omitted a verdict; surfaced for review.",
                ),
                Fallback::Duplicated => (
                    "duplicated verdict",
                    "Fallback: model returned duplicate verdicts; surfaced for review.",
                ),
                Fallback::TooLarge => (
                    "event too large",
                    "Fallback: event exceeded triage payload budget; surfaced for review.",
                ),
            };
            (
                TriageOutcome::Fallback {
                    reason: short.to_owned(),
                },
                reason.to_owned(),
            )
        }
    };
    EventTriage {
        record_seq: None,
        at,
        bridge: stored.bridge.clone(),
        event_id: stored.event.id.clone(),
        event_revision: stored.revision,
        outcome,
        playbook,
        workstream,
        needs_you: verdict.needs_you,
        reason,
        runs: Vec::new(),
        dismissed: false,
        dismissed_at: None,
    }
}

fn preview_workstream(op: &WorkstreamOp, existing: Option<&WorkstreamId>) -> WorkstreamDecision {
    match op {
        WorkstreamOp::Link { workstream } => WorkstreamDecision::Linked {
            workstream: workstream.clone(),
        },
        WorkstreamOp::None => match existing {
            Some(ws) => WorkstreamDecision::Linked {
                workstream: ws.clone(),
            },
            None => WorkstreamDecision::None,
        },
        WorkstreamOp::Create { .. } | WorkstreamOp::Hide => WorkstreamDecision::None,
    }
}

pub(super) async fn call(ctx: &Ctx, p: ReplayTriage) -> Result<Value, ApiError> {
    p.check().map_err(invalid)?;
    let commands = super::agents::commands(ctx)?.clone();
    let selection = p.selection.clone();
    let context = p.context;

    let (prepared, playbooks): (Vec<PreparedEvent>, Vec<Playbook>) = ctx
        .store
        .call(move |s| -> Result<Result<_, CallError>, _> {
            let selected = match s.events_for_replay(&selection) {
                Ok(rows) => rows,
                Err(e) => return Ok(Err(e)),
            };
            let playbooks = s.enabled_playbooks()?;
            let mut prepared = Vec::with_capacity(selected.len());
            for (stored, old) in selected {
                let at = match context {
                    ReplayContext::AtThatTime => Some(stored.event.occurred_at),
                    ReplayContext::Now => None,
                };
                let ow = open_work_from_core(s.open_work_for_event(
                    &stored.bridge,
                    &stored.event.subject,
                    &stored.event.refs,
                    at,
                )?);
                prepared.push(PreparedEvent {
                    stored,
                    old,
                    open_work: ow,
                });
            }
            Ok(Ok((prepared, playbooks)))
        })
        .await
        .map_err(super::methods::store_error)?
        .map_err(super::proposals::call_error)?;

    if prepared.is_empty() {
        let result = ReplayTriageResult {
            items: Vec::new(),
            dry_run: p.dry_run,
            executed_runs: Vec::new(),
            cost_micros: 0,
        };
        return serde_json::to_value(&result)
            .map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()));
    }

    let triage_playbooks: Vec<TriagePlaybook> = playbooks
        .iter()
        .map(|pb| TriagePlaybook {
            id: pb.id.clone(),
            name: pb.name.clone(),
            when: pb.when.clone(),
        })
        .collect();

    let triage_events: Vec<TriageEvent> = prepared
        .iter()
        .map(|item| TriageEvent {
            bridge: Some(item.stored.bridge.clone()),
            event: item.stored.event.clone(),
            workstream: item.open_work.workstreams.first().map(|w| w.title.clone()),
            answered: false,
            history: false,
            sent_by_armageddon: false,
            open_work: item.open_work.clone(),
        })
        .collect();

    let outcome = replay_events(
        triage_events,
        &triage_playbooks,
        commands.inference.as_ref(),
        &commands.triage,
    )
    .await;

    let mut verdicts: HashMap<EventKey, Verdict> = outcome.triaged.verdicts.into_iter().collect();
    let mut skipped: HashMap<EventKey, Skip> = outcome.triaged.skipped.into_iter().collect();

    let now_ts: Timestamp = ctx.timer.now().into();
    let bridge_tools = if p.dry_run {
        Vec::new()
    } else {
        tools_from_hellos(&ctx.registry.links().live_hellos())
    };
    let mut executed_runs: Vec<SessionId> = Vec::new();
    let mut items: Vec<ReplayComparison> = Vec::with_capacity(prepared.len());

    for item in prepared {
        let key = EventKey::Stored {
            bridge: item.stored.bridge.clone(),
            id: item.stored.event.id.clone(),
        };
        let existing_ws = item.open_work.workstreams.first().map(|w| &w.id);

        let new = if let Some(skip) = skipped.remove(&key) {
            let ws = match existing_ws {
                Some(ws) => WorkstreamDecision::Linked {
                    workstream: ws.clone(),
                },
                None => WorkstreamDecision::None,
            };
            skipped_decision(now_ts, &item.stored, ws, skip)
        } else if let Some(verdict) = verdicts.remove(&key) {
            let ws_decision = if p.dry_run {
                preview_workstream(&verdict.workstream_op, existing_ws)
            } else if verdict.workstream_op == WorkstreamOp::None {
                preview_workstream(&WorkstreamOp::None, existing_ws)
            } else {
                commands
                    .intake_store
                    .apply_workstream_op(
                        item.stored.bridge.clone(),
                        item.stored.event.id.clone(),
                        item.stored.event.subject.clone(),
                        item.stored.event.refs.to_vec(),
                        verdict.workstream_op.clone(),
                    )
                    .await
                    .unwrap_or(WorkstreamDecision::None)
            };

            let mut decision =
                verdict_decision(now_ts, &item.stored, ws_decision.clone(), &verdict);

            if !p.dry_run
                && let Some(playbook_id) = &verdict.playbook
                && let Some(playbook) = playbooks.iter().find(|pb| &pb.id == playbook_id)
                && !playbook.do_instructions.trim().is_empty()
            {
                let effective_ws = match &ws_decision {
                    WorkstreamDecision::Linked { workstream }
                    | WorkstreamDecision::Created { workstream } => Some(workstream.clone()),
                    WorkstreamDecision::None => existing_ws.cloned(),
                };
                let ws_title = match &verdict.workstream_op {
                    WorkstreamOp::Create { title, .. } => Some(title.clone()),
                    _ => item.open_work.workstreams.first().map(|w| w.title.clone()),
                };
                let subject_key = match &effective_ws {
                    Some(ws) => ws.as_str().to_owned(),
                    None => format!("{}:{}", item.stored.bridge, item.stored.event.subject),
                };

                match commands
                    .intake_store
                    .check_playbook_budget(playbook.id.clone(), subject_key.clone(), now_ts)
                    .await
                {
                    Ok(BudgetVerdict::Blocked { reason }) => {
                        decision.needs_you = true;
                        decision.reason = reason;
                    }
                    Ok(BudgetVerdict::Allowed) => {
                        if let Ok(thread) = commands
                            .intake_store
                            .thread(
                                item.stored.bridge.clone(),
                                item.stored.event.subject.clone(),
                            )
                            .await
                            && let Ok(me) = commands.intake_store.me().await
                            && let Ok(guidance) = commands
                                .intake_store
                                .drafter_guidance(item.stored.bridge.clone())
                                .await
                            && let Ok(nonce) = Nonce::fresh()
                            && let Ok(run) = GenericPlaybookRun::new(
                                &GenericPlaybookInput {
                                    playbook,
                                    bridge: &item.stored.bridge,
                                    triggers: std::slice::from_ref(&item.stored.event),
                                    thread: &thread,
                                    me: &me,
                                    workstream_id: effective_ws.as_ref(),
                                    workstream_title: ws_title.as_deref(),
                                    open_work: &item.open_work,
                                    guidance: &guidance.guidance,
                                    bridge_tools: &bridge_tools,
                                    now: now_ts,
                                },
                                nonce,
                            )
                        {
                            let budget_usd = playbook
                                .budget
                                .per_run_micros
                                .map(armageddon_agents::governor::day::usd);
                            let setup = run.into_setup(
                                commands.cwd.clone(),
                                Some(playbook.model.as_str().to_owned()),
                                budget_usd,
                                effective_ws,
                                nonce,
                            );
                            match commands
                                .host
                                .start_given_with_guides(setup, None, guidance.guide_ids)
                                .await
                            {
                                Ok(session_id) => {
                                    let _ = commands
                                        .intake_store
                                        .record_playbook_run(
                                            session_id.clone(),
                                            playbook.id.clone(),
                                            subject_key,
                                            now_ts,
                                        )
                                        .await;
                                    decision.runs.push(session_id.clone());
                                    executed_runs.push(session_id);
                                }
                                Err(HostError::Refused(reason)) => {
                                    decision.needs_you = true;
                                    decision.reason = reason;
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        error = %e,
                                        playbook = playbook.id.as_str(),
                                        "triage.replay could not launch playbook run"
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            playbook = playbook.id.as_str(),
                            "triage.replay budget check failed"
                        );
                    }
                }
            }

            decision
        } else {
            verdict_decision(
                now_ts,
                &item.stored,
                WorkstreamDecision::None,
                &Verdict {
                    playbook: None,
                    playbook_name: None,
                    workstream_op: WorkstreamOp::None,
                    needs_you: true,
                    why: Why::Fallback {
                        fallback: Fallback::Missing,
                    },
                },
            )
        };

        let changed = item.old.as_ref().is_none_or(|o| {
            o.playbook != new.playbook
                || o.needs_you != new.needs_you
                || o.workstream != new.workstream
                || o.outcome != new.outcome
        });
        items.push(ReplayComparison {
            bridge: item.stored.bridge,
            event_id: item.stored.event.id.clone(),
            event_title: event_title(&item.stored.event),
            occurred_at: item.stored.event.occurred_at,
            old: item.old,
            new,
            changed,
        });
    }

    if !p.dry_run && !items.is_empty() {
        let new_decisions: Vec<NewEventDecision> = items
            .iter()
            .map(|item| NewEventDecision {
                bridge: item.new.bridge.clone(),
                event_id: item.new.event_id.clone(),
                event_revision: item.new.event_revision,
                outcome: item.new.outcome.clone(),
                playbook: item.new.playbook.clone(),
                workstream: item.new.workstream.clone(),
                needs_you: item.new.needs_you,
                reason: item.new.reason.clone(),
                runs: item.new.runs.clone(),
            })
            .collect();
        let changes = ctx.changes.clone();
        ctx.store
            .call(move |s| {
                s.record_replay_decisions(now_ts, &new_decisions)?;
                changes.proposals();
                Ok(())
            })
            .await
            .map_err(super::methods::store_error)?;
    }

    let result = ReplayTriageResult {
        items,
        dry_run: p.dry_run,
        executed_runs,
        cost_micros: outcome.cost_micros,
    };
    serde_json::to_value(&result).map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()))
}
