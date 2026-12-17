//! Attention changes presentation alone. Core owns the revision, intervals,
//! current reasons and counts. Do not dispatch any executor effects here.

use armageddon_core::store::{CallError, NoticeAttention, Store};
use armageddon_proto::local_api::attention::OutsideHours;
use armageddon_proto::local_api::{ApiError, ApiErrorCode, Empty, Notice, NoticeKind, Params};
use jiff::tz::TimeZone;
use serde_json::Value;

use super::Ctx;
use crate::changes::Changes;

/// Mark the Inbox in the committing job, even when the caller has gone.
pub(super) async fn call(ctx: &Ctx, params: Params) -> Result<Value, ApiError> {
    let changes = ctx.changes.clone();
    let timer = ctx.timer.clone();
    ctx.store
        .call(move |store| Ok(apply(store, &changes, params, timer.now())))
        .await
        .map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()))?
        .map_err(super::proposals::call_error)
}

fn apply(
    store: &mut Store,
    changes: &Changes,
    params: Params,
    now: jiff::Timestamp,
) -> Result<Value, CallError> {
    let answer = match params {
        Params::AttentionGet(_) => {
            if store.expire_focus(now)? {
                changes.proposals();
            }
            serde_json::to_value(store.attention()?)
        }
        Params::AttentionSet(form) => {
            let saved = store.set_attention(&form, now)?;
            changes.proposals();
            serde_json::to_value(saved)
        }
        Params::FocusStart(start) => {
            let focus = store.start_focus(&start, now, &TimeZone::system())?;
            changes.proposals();
            serde_json::to_value(focus)
        }
        Params::FocusStop(_) => {
            if store.stop_focus()? {
                changes.proposals();
            }
            serde_json::to_value(Empty {})
        }
        Params::FirstRunDone(_) => {
            store.finish_first_run(now)?;
            serde_json::to_value(Empty {})
        }
        _ => {
            return Err(CallError::Refused(super::methods::not_served(
                params.method(),
            )));
        }
    };
    answer.map_err(|e| CallError::Refused(ApiError::new(ApiErrorCode::Internal, e.to_string())))
}

/// The daemon selects which notices to push and how they should be shown.
/// No queue for later. Suppression never removes an Inbox row or an ask.
pub(super) fn show(notice: Notice, policy: &NoticeAttention) -> Option<Notice> {
    let settings = &policy.notifications;
    let (through, show) = match &notice {
        Notice::About { what, proposal, .. } => {
            let show = match what {
                NoticeKind::Arrived => settings.decisions,
                NoticeKind::Sent
                | NoticeKind::Failed
                | NoticeKind::Unknown
                | NoticeKind::CountdownStarted => settings.actions,
            };
            (proposal.breaks_through.is_some(), show)
        }
        Notice::Asked { .. } => (false, settings.asks),
        Notice::Health { .. } => (false, settings.bridge_health),
    };
    let quiet = !policy.in_working_hours && policy.outside_hours == OutsideHours::CollectQuietly;
    (through || !(policy.focused || quiet)).then(|| notice.shown(show))
}
