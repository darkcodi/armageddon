//! Workstreams, proposals, autonomy, Activity, a bridge's Recent, suggestions and
//! `dev.propose` (plan §3.3), answered from core's store.
//!
//! - **Read** answers what the store holds now.
//! - **Operate and Decide** change it in one store job each. A call core gives an `Executed`
//!   for (an approval, `answer_unknown`, deferral or Undo, `workstreams.create`, `workstreams.watch`,
//!   `autonomy.apply`, `suggestions.accept`, `bridges.check_action`, `dev.propose`) runs
//!   through the [`Executor`](crate::executor), which carries it inside that same job (I2); the
//!   rest mark the topics inside theirs. Either way a caller that goes away leaves nothing core
//!   recorded undone, and the `inbox` and `workstreams` topics see the change.
//! - **`bridges.check_action`** asks the bridge through the executor's one road, never sending
//!   again, and answers the action as Recent shows it once the answer is recorded. A bridge that
//!   can't be called is `unavailable`.
//! - **`workstreams.set_state`** into or out of Archived changes which items Activity lists:
//!   marked, inside its job, for every `activity` subscriber to take a fresh snapshot.
//! - **Recheck** reads fresh evidence, runs one tool-free redraft outside the writer, then
//!   revalidates and records a pending revision in a change job. It never calls the executor.
//! - `dev.propose` is served only with `--dev`.
//!
//! A refusal is core's own `ApiError`: `not_found`, `invalid_params` at the field's path (the
//! payload's at `payload.…`), `conflict`.

use std::sync::Arc;

use armageddon_agents::claude::user_mcp::discover_user_mcps;
use armageddon_core::store::{CallError, PayloadCheck, Store};
use armageddon_proto::local_api::proposals::Suggestion;
use armageddon_proto::local_api::tools::WorkstreamTools;
use armageddon_proto::local_api::workstreams::{GetWorkstream, WorkstreamState};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, Empty, Params, ProposalId};
use jiff::tz::TimeZone;
use serde::Serialize;
use serde_json::Value;

use super::Ctx;
use crate::changes::LeadWake;
use crate::executor::ExecutorError;
use crate::store::StoreCallError;

/// Answer a proposal or workstream call.
pub async fn call(ctx: &Ctx, params: Params) -> Result<Value, ApiError> {
    let check = || ctx.payloads.clone() as Arc<dyn PayloadCheck + Send + Sync>;
    match params {
        // Read.
        Params::WorkstreamsList(p) => ok(&read(ctx, move |s| Ok(s.workstreams(&p)?)).await?),
        Params::WorkstreamsGet(p) => ok(&read(ctx, move |s| s.workstream(&p)).await?),
        Params::WorkstreamsTimeline(p) => ok(&read(ctx, move |s| s.timeline(&p)).await?),
        Params::ProposalsGet(p) => {
            let timer = ctx.timer.clone();
            ok(&read(ctx, move |s| {
                s.proposal_in(&p, timer.now(), &TimeZone::system())
            })
            .await?)
        }
        Params::ProposalsList(p) => {
            let timer = ctx.timer.clone();
            ok(&read(ctx, move |s| {
                s.proposal_page_in(&p, timer.now(), &TimeZone::system())
            })
            .await?)
        }
        Params::AutonomyGet(_) => {
            let registry = ctx.registry.clone();
            ok(&read(ctx, move |s| {
                // Settings reads bridges.list between two equal revisions. An
                // update can commit before Registry publishes its new name or
                // mode (keyring cleanup can still be in progress). Giving out
                // the new revision then could bind it to old display facts.
                // Both lists are ordered by bridge ID.
                if s.bridges()?
                    .into_iter()
                    .ne(registry.list().into_iter().map(|b| b.registration))
                    || !crate::executor::autonomy_published(s, registry.links(), None)?
                {
                    return Err(CallError::Refused(ApiError::new(
                        ApiErrorCode::Unavailable,
                        "A bridge is changing. Reload Autonomy to review it.",
                    )));
                }
                Ok(s.autonomy()?)
            })
            .await?)
        }
        Params::ActivityList(p) => ok(&read(ctx, move |s| s.activity(&p)).await?),
        Params::BridgesRecent(p) => ok(&read(ctx, move |s| s.recent(&p)).await?),
        // Operate.
        Params::ProposalsDefer(p) => ok(&ctx.executor.defer(p).await.map_err(executor_error)?),
        Params::ProposalsReject(p) => {
            let of = Some(p.id.clone());
            ok(&change(ctx, of, move |s, now| s.reject(&p, now)).await?)
        }
        Params::ProposalsDismiss(p) => {
            let of = Some(p.id.clone());
            ok(&change(ctx, of, move |s, now| s.dismiss(&p, now)).await?)
        }
        Params::ProposalsRestore(p) => {
            let of = Some(p.id.clone());
            ok(&change(ctx, of, move |s, now| s.restore(&p, now)).await?)
        }
        Params::ProposalsFeedback(p) => {
            change(ctx, None, move |s, now| s.feedback(&p, now)).await?;
            ok(&Empty {})
        }
        Params::ProposalsCancelCountdown(p) => {
            let of = Some(p.id.clone());
            ok(&change(ctx, of, move |s, now| s.cancel_countdown(&p, now)).await?)
        }
        Params::ProposalsSaveDraft(p) => {
            let of = Some(p.id.clone());
            ok(&change(ctx, of, move |s, now| s.save_draft(&p, now)).await?)
        }
        Params::WorkstreamsCreate(p) => {
            let mut head = ctx
                .executor
                .create_workstream(p)
                .await
                .map_err(executor_error)?;
            if let Some(agents) = &ctx.agents
                && head.lead_session.is_none()
            {
                match crate::agents::lead_ops::ensure_lead_session(
                    &ctx.store,
                    &ctx.changes,
                    &agents.data_dir,
                    &agents.sandbox,
                    head.id.clone(),
                    ctx.timer.now(),
                )
                .await
                {
                    Ok(sid) => head.lead_session = Some(sid),
                    Err(e) => {
                        tracing::warn!(workstream = head.id.as_str(), error = %e, "could not create initial Lead session")
                    }
                }
            }
            ok(&head)
        }
        Params::WorkstreamsUpdate(p) => {
            let changes = ctx.changes.clone();
            let executor = ctx.executor.clone();
            ok(&change(ctx, None, move |s, now| {
                let was = s
                    .workstream(&GetWorkstream { id: p.id.clone() })
                    .ok()
                    .map(|w| w.head.state);
                let head = s.update_workstream(&p, now)?;
                if let Some(was) = was {
                    let closed =
                        |state| matches!(state, WorkstreamState::Done | WorkstreamState::Archived);
                    if closed(was) != closed(head.state) {
                        executor.rearm();
                    }
                    if (was == WorkstreamState::Archived)
                        != (head.state == WorkstreamState::Archived)
                    {
                        changes.activity_reset();
                    }
                }
                Ok(head)
            })
            .await?)
        }
        Params::WorkstreamsDelete(p) => {
            let ws_id = p.id.clone();
            let changes = ctx.changes.clone();
            let sessions = change(ctx, None, move |s, now| {
                let sessions = s.delete_workstream(&p, now)?;
                changes.activity_reset();
                changes.agents();
                Ok(sessions)
            })
            .await?;
            if let Some(agents) = &ctx.agents {
                for sid in &sessions {
                    let _ = agents.host.stop(sid).await;
                }
                crate::agents::lead_ops::cleanup_deleted_session_dirs(
                    &agents.data_dir,
                    &ws_id,
                    &sessions,
                );
            }
            ok(&Empty {})
        }
        Params::WorkstreamsSetFolders(p) => {
            ok(&change(ctx, None, move |s, now| s.set_workstream_folders(&p, now)).await?)
        }
        Params::WorkstreamsToolsGet(p) => {
            let id = p.id.clone();
            let (global, overrides) =
                read(ctx, move |s| s.workstream_tool_overrides(&p.id)).await?;
            let effective = global.resolve(&overrides);
            let (_, discovered_mcps) = discover_user_mcps(ctx.claude_json.as_deref());
            ok(&WorkstreamTools {
                id,
                overrides,
                effective,
                global,
                discovered_mcps,
            })
        }
        Params::WorkstreamsToolsSet(p) => {
            let id = p.id.clone();
            let (global, overrides) = change(ctx, None, move |s, now| {
                s.set_workstream_tool_overrides(&p, now)
            })
            .await?;
            let effective = global.resolve(&overrides);
            let (_, discovered_mcps) = discover_user_mcps(ctx.claude_json.as_deref());
            ok(&WorkstreamTools {
                id,
                overrides,
                effective,
                global,
                discovered_mcps,
            })
        }
        Params::WorkstreamProposalsList(_) => {
            ok(&read(ctx, |s| Ok(s.list_workstream_proposals()?)).await?)
        }
        Params::WorkstreamProposalsApprove(p) => {
            let changes = ctx.changes.clone();
            let executor = ctx.executor.clone();
            let (mut head, moved_events) = change(ctx, None, move |s, now| {
                let (head, events, executed) = s.approve_workstream_proposal(&p, now)?;
                executor.carry(executed);
                changes.home();
                Ok((head, events))
            })
            .await?;
            if let Some(agents) = &ctx.agents
                && head.lead_session.is_none()
            {
                match crate::agents::lead_ops::ensure_lead_session(
                    &ctx.store,
                    &ctx.changes,
                    &agents.data_dir,
                    &agents.sandbox,
                    head.id.clone(),
                    ctx.timer.now(),
                )
                .await
                {
                    Ok(sid) => head.lead_session = Some(sid),
                    Err(e) => {
                        tracing::warn!(workstream = head.id.as_str(), error = %e, "could not create Lead session on approve")
                    }
                }
            }
            if !moved_events.is_empty() {
                ctx.changes.lead_wake(LeadWake::Events(head.id.clone()));
            }
            ok(&head)
        }
        Params::WorkstreamProposalsMerge(p) => {
            let changes = ctx.changes.clone();
            let executor = ctx.executor.clone();
            let head = change(ctx, None, move |s, now| {
                let (head, executed) = s.merge_workstream_proposal(&p, now)?;
                executor.carry(executed);
                changes.home();
                Ok(head)
            })
            .await?;
            ctx.changes.lead_wake(LeadWake::Events(head.id.clone()));
            ok(&head)
        }
        Params::WorkstreamProposalsDiscard(p) => {
            let changes = ctx.changes.clone();
            change(ctx, None, move |s, now| {
                s.discard_workstream_proposal(&p, now)?;
                changes.home();
                Ok(())
            })
            .await?;
            ok(&Empty {})
        }
        Params::WorkstreamsNote(p) => {
            ok(&change(ctx, None, move |s, now| s.add_note(&p, now)).await?)
        }
        Params::WorkstreamsWatch(p) => {
            ok(&ctx.executor.add_watch(p).await.map_err(executor_error)?)
        }
        Params::WorkstreamsMarkShown(p) => {
            change(ctx, None, move |s, now| s.mark_shown(&p, now)).await?;
            ok(&Empty {})
        }
        // Between open columns only: no watch ends and no move or
        // archived view changes, so neither the executor nor activity
        // needs telling.
        Params::WorkstreamsMove(p) => {
            ok(&change(ctx, None, move |s, now| s.move_workstream(&p, now)).await?)
        }
        Params::WorkstreamsSetState(p) => {
            let changes = ctx.changes.clone();
            let executor = ctx.executor.clone();
            ok(&change(ctx, None, move |s, now| {
                let get = GetWorkstream { id: p.id.clone() };
                let was = s.workstream(&get)?.head.state;
                let head = s.set_workstream_state(&p, now)?;
                // Closing the linked stream or reopening a competing one
                // can invalidate a pending move.
                let closed =
                    |state| matches!(state, WorkstreamState::Done | WorkstreamState::Archived);
                if closed(was) != closed(head.state) {
                    executor.rearm();
                }
                if (was == WorkstreamState::Archived) != (head.state == WorkstreamState::Archived) {
                    changes.activity_reset();
                }
                Ok(head)
            })
            .await?)
        }
        Params::BridgesCheckAction(p) => {
            let missing = format!("no action {} on {}", p.idempotency_key, p.bridge);
            match ctx.executor.check_action(p).await.map_err(executor_error)? {
                Some(item) => ok(&item),
                None => Err(ApiError::new(ApiErrorCode::NotFound, missing)),
            }
        }
        Params::CommitmentsAdd(p) => {
            ok(&change(ctx, None, move |s, now| s.add_commitment(&p, now)).await?)
        }
        Params::CommitmentsUpdate(p) => {
            ok(&change(ctx, None, move |s, now| s.update_commitment(&p, now)).await?)
        }
        Params::CommitmentsDelete(p) => {
            change(ctx, None, move |s, now| s.delete_commitment(&p, now)).await?;
            ok(&Empty {})
        }
        Params::DevPropose(p) if ctx.dev => ok(&ctx
            .executor
            .propose(p, check())
            .await
            .map_err(executor_error)?),
        // Decide.
        Params::ProposalsApprove(p) => {
            ok(&ctx.executor.approve(p).await.map_err(executor_error)?)
        }
        Params::ProposalsEditAndApprove(p) => ok(&ctx
            .executor
            .edit_and_approve(p, check())
            .await
            .map_err(executor_error)?),
        Params::ProposalsApproveGroup(p) => ok(&ctx
            .executor
            .approve_group(p)
            .await
            .map_err(executor_error)?),
        Params::ProposalsApproveWorkstream(p) => ok(&ctx
            .executor
            .approve_workstream(p, ctx.registry.clone())
            .await
            .map_err(|e| match e {
                ExecutorError::Call(CallError::Refused(error)) => error,
                // A decoder error can quote part of a stored registration or hello.
                _ => ApiError::new(ApiErrorCode::Internal, "Could not approve the workstream."),
            })?),
        Params::ProposalsAnswerUnknown(p) => ok(&ctx
            .executor
            .answer_unknown(p)
            .await
            .map_err(executor_error)?),
        Params::AutonomyApply(p) => ok(&ctx
            .executor
            .apply_autonomy(p)
            .await
            .map_err(executor_error)?),
        Params::SuggestionsAccept(p) => {
            let pid = p.id.clone();
            let folder_notice = read(ctx, move |s| {
                let Ok(prop) = s.proposal_in(
                    &armageddon_proto::local_api::proposals::GetProposal { id: pid },
                    jiff::Timestamp::now(),
                    &TimeZone::system(),
                ) else {
                    return Ok(None);
                };
                Ok(match prop.brief.what {
                    armageddon_proto::local_api::What::Suggestion(
                        Suggestion::WorkstreamAddFolder { path, .. },
                    ) => prop.brief.workstream.map(|w| (w.id, path)),
                    _ => None,
                })
            })
            .await
            .ok()
            .flatten();
            let brief = ctx
                .executor
                .accept_suggestion(p)
                .await
                .map_err(executor_error)?;
            if let Some((ws, path)) = folder_notice {
                ctx.changes.lead_wake(LeadWake::FolderAdded {
                    workstream: ws,
                    path,
                });
            }
            ok(&brief)
        }
        // `dev.propose` without `--dev`, which `methods::serves` refuses first (this guard is
        // a second wall: a dev-only method that makes proposals); and any other call, which
        // `methods::call` never sends here.
        params => Err(super::methods::not_served(params.method())),
    }
}

fn ok<T: Serialize>(value: &T) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()))
}

/// A read, in a store job.
async fn read<T, F>(ctx: &Ctx, job: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> Result<T, CallError> + Send + 'static,
{
    ctx.store
        .call(move |s| Ok(job(s)))
        .await
        .map_err(store_error)?
        .map_err(call_error)
}

/// A change core gives no `Executed` for, in a store job that marks the topics when it
/// succeeds: inside the job, so a caller gone still leaves the topics told. `of`: the proposal
/// it changed, whose Activity items are read again.
async fn change<T, F>(ctx: &Ctx, of: Option<ProposalId>, job: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&mut Store, jiff::Timestamp) -> Result<T, CallError> + Send + 'static,
{
    let timer = ctx.timer.clone();
    let changes = ctx.changes.clone();
    ctx.store
        .call(move |s| {
            Ok(job(s, timer.now()).inspect(|_| {
                changes.proposals();
                changes.workstreams();
                if let Some(of) = of {
                    changes.activity_of(of);
                }
            }))
        })
        .await
        .map_err(store_error)?
        .map_err(call_error)
}

/// Core's refusal as it is; its database failing is `internal`.
pub fn call_error(e: CallError) -> ApiError {
    match e {
        CallError::Refused(error) => error,
        e => super::methods::store_detail_error(e),
    }
}

fn executor_error(e: ExecutorError) -> ApiError {
    match e {
        ExecutorError::Call(e) => call_error(e),
        ExecutorError::Store(e) => store_error(e),
        ExecutorError::Uncallable(refused) => refused,
    }
}

fn store_error(e: StoreCallError) -> ApiError {
    super::methods::store_error(e)
}
