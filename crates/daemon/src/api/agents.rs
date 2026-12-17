//! Stored agent sessions are readable without a running model. Commands go only to
//! the daemon's host, after the connection has checked the method's capability.

use armageddon_core::store::{AgentsError, Store};
use armageddon_proto::error::Problem;
use armageddon_proto::local_api::agents::asks::AskState;
use armageddon_proto::local_api::{ApiError, ApiErrorCode as Code, Params};
use serde::Serialize;
use serde_json::Value;

use super::Ctx;

pub(super) async fn call(ctx: &Ctx, params: Params) -> Result<Value, ApiError> {
    match params {
        Params::AgentsList(p) => stored(ctx, move |s| s.agents_page(&p)).await,
        Params::AgentsGet(p) => {
            stored(ctx, move |s| {
                s.agent_session(&p.session)?
                    .ok_or(AgentsError::NotFound("session"))
            })
            .await
        }
        Params::AgentsWaiting(p) => {
            stored(ctx, move |s| {
                s.ask_row(&p.ask)?
                    .filter(|row| row.session == p.session && row.state.needs_you())
                    .ok_or(AgentsError::NotFound("waiting ask"))
            })
            .await
        }
        Params::AgentsTranscript(p) => stored(ctx, move |s| s.transcript(&p)).await,
        Params::AgentsSettingsGet(_) => stored(ctx, |s| s.agent_settings()).await,
        Params::AgentsSettingsPut(p) => {
            p.check().map_err(invalid)?;
            stored(ctx, move |s| s.put_agent_settings(&p)).await
        }
        Params::AgentsOpenLive(_) | Params::AgentsLiveStarted(_) | Params::AgentsHandBack(_) => {
            Err(ApiError::new(
                Code::Unavailable,
                "live handover isn't available yet",
            ))
        }
        Params::AgentsInvestigate(_) => Err(ApiError::new(
            Code::Unavailable,
            "the investigation playbook isn't available yet",
        )),
        Params::AgentsStop(_)
        | Params::AgentsRetry(_)
        | Params::AgentsAnswerQuestion(_)
        | Params::AgentsAnswerPermission(_)
        | Params::AgentsMessage(_) => Err(ApiError::new(
            Code::Unavailable,
            "the agent host isn't running",
        )),
        other => Err(super::methods::not_served(other.method())),
    }
}

async fn stored<T, F>(ctx: &Ctx, job: F) -> Result<Value, ApiError>
where
    T: Serialize + Send + 'static,
    F: FnOnce(&mut Store) -> Result<T, AgentsError> + Send + 'static,
{
    let value = ctx
        .store
        .call(move |s| Ok(job(s)))
        .await
        .map_err(|e| ApiError::new(Code::Internal, e.to_string()))?
        .map_err(refused)?;
    serde_json::to_value(value).map_err(|e| ApiError::new(Code::Internal, e.to_string()))
}

fn invalid(problems: Vec<Problem>) -> ApiError {
    let mut error = ApiError::invalid_params(
        problems.first().map(|p| p.path.clone()),
        "invalid agent parameters",
    );
    error.details.problems = problems;
    error
}

fn refused(error: AgentsError) -> ApiError {
    match error {
        AgentsError::Invalid { path, message } => {
            ApiError::invalid_params(Some(path.into()), message)
        }
        AgentsError::NotFound(_) => ApiError::new(Code::NotFound, error.to_string()),
        AgentsError::Conflict(_) | AgentsError::DrafterBusy { .. } => {
            ApiError::new(Code::Conflict, error.to_string())
        }
        AgentsError::AskEnded { state } => ended(state),
        AgentsError::Store(e) => ApiError::new(Code::Internal, e.to_string()),
    }
}

/// Only the disposition and local time belong in a conflict, never the answer.
fn ended(state: AskState) -> ApiError {
    let (what, at) = match state {
        AskState::Answered { at, .. } => ("was answered", at),
        AskState::Withdrawn { at } => ("was withdrawn", at),
        AskState::Expired { at } => ("expired", at),
        AskState::Waiting => return ApiError::new(Code::Conflict, "the ask still waits"),
    };
    let when = at.as_jiff().to_zoned_datetime(jiff::tz::TimeZone::system());
    ApiError::new(
        Code::Conflict,
        format!("the ask {what} at {}", when.strftime("%H:%M")),
    )
}
