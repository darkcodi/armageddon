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

use armageddon_core::store::{CallError, PayloadCheck, Store};
use armageddon_proto::local_api::proposals::{SuggestionDeferral, SuggestionReceipt};
use armageddon_proto::local_api::workstreams::{GetWorkstream, WorkstreamState};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, DeferralId, Empty, Params, ProposalId};
use jiff::tz::TimeZone;
use serde::Serialize;
use serde_json::Value;

use super::Ctx;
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
        Params::ProposalsPreviewDeferSuggestions(_) => {
            let timer = ctx.timer.clone();
            let review = read(ctx, move |s| {
                s.preview_defer_suggestions(timer.now(), &TimeZone::system())
            })
            .await
            .map_err(deferral_error)?;
            review.check().map_err(|_| invalid_deferral())?;
            ok(&review)
        }
        Params::ProposalsSuggestionDeferral(p) => {
            // Reading the receipt can latch expiry. Keep it on the writer.
            let timer = ctx.timer.clone();
            let id = p.id.clone();
            let receipt = read(ctx, move |s| s.suggestion_deferral(&p, timer.now()))
                .await
                .map_err(deferral_error)?;
            if let Some(r) = &receipt {
                check_receipt(r, id.as_ref())?;
            }
            ok(&SuggestionDeferral { receipt })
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
        Params::ProposalsRecheck(p) => {
            let commands = super::agents::commands(ctx)?.clone();
            match commands
                .rechecks
                .recheck_or_draft(ctx, &commands, p.id.clone())
                .await?
            {
                crate::agents::recheck::Outcome::Draft(draft) => {
                    let check = check();
                    ok(&change(ctx, Some(p.id), move |s, now| {
                        draft.finish(s, check.as_ref(), now)
                    })
                    .await?)
                }
                crate::agents::recheck::Outcome::Sent(brief) => ok(&*brief),
            }
        }
        Params::ProposalsDeferSuggestions(p) => {
            let until = p.until;
            let r = ctx
                .executor
                .defer_suggestions(p)
                .await
                .map_err(executor_error)
                .map_err(deferral_error)?;
            check_receipt(&r, None)?;
            if r.until != until {
                return Err(invalid_deferral());
            }
            ok(&r)
        }
        Params::ProposalsUndoDefer(p) => {
            let id = p.id.clone();
            let r = ctx
                .executor
                .undo_defer(p)
                .await
                .map_err(executor_error)
                .map_err(deferral_error)?;
            check_receipt(&r, Some(&id))?;
            ok(&r)
        }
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
        Params::WorkstreamsCreate(p) => ok(&ctx
            .executor
            .create_workstream(p)
            .await
            .map_err(executor_error)?),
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
        // Legacy writes have no revision. The server cannot establish what the
        // person saw, even if this connection made a recent read.
        Params::AutonomySet(_) | Params::AutonomyRemoveOverride(_) => Err(ApiError::new(
            ApiErrorCode::Unavailable,
            "Update the app and review Autonomy again before changing it.",
        )),
        Params::SuggestionsAccept(p) => ok(&ctx
            .executor
            .accept_suggestion(p)
            .await
            .map_err(executor_error)?),
        // `dev.propose` without `--dev`, which `methods::serves` refuses first (this guard is
        // a second wall: a dev-only method that makes proposals); and any other call, which
        // `methods::call` never sends here.
        params => Err(super::methods::not_served(params.method())),
    }
}

fn check_receipt(r: &SuggestionReceipt, id: Option<&DeferralId>) -> Result<(), ApiError> {
    if id.is_some_and(|id| id != &r.id) {
        return Err(invalid_deferral());
    }
    r.check().map_err(|_| invalid_deferral())
}

fn invalid_deferral() -> ApiError {
    ApiError::new(
        ApiErrorCode::Internal,
        "Could not verify the suggestion deferral.",
    )
}

// A decoder diagnostic can include stored data. Keep typed refusals intact.
fn deferral_error(error: ApiError) -> ApiError {
    if error.code == ApiErrorCode::Internal {
        invalid_deferral()
    } else {
        error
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_deferral_receipt_must_match_the_selector_and_pass_the_wire_checks() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/proposals.defer_suggestions.json"
        ))
        .unwrap();
        let mut receipt: SuggestionReceipt =
            serde_json::from_value(fixture["response"]["result"].clone()).unwrap();
        check_receipt(&receipt, Some(&receipt.id)).unwrap();
        let other = "def_01JFP000000000000000000002".try_into().unwrap();
        assert_eq!(
            check_receipt(&receipt, Some(&other)).unwrap_err().code,
            ApiErrorCode::Internal
        );
        receipt.items.clear();
        assert_eq!(
            check_receipt(&receipt, None).unwrap_err().code,
            ApiErrorCode::Internal
        );
    }
}
