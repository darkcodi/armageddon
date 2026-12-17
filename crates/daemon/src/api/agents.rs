//! Stored agent sessions are readable without a running model. Commands go only to
//! the daemon's host, after the connection has checked the method's capability.

use armageddon_agents::host::{Host, HostError, StoreError};
use armageddon_agents::prompt::Nonce;
use armageddon_core::store::{AgentsError, Store};
use armageddon_proto::error::Problem;
use armageddon_proto::local_api::agents::asks::{AskState, QuestionAnswer};
use armageddon_proto::local_api::{ApiError, ApiErrorCode as Code, AskId, Params, SessionId};
use serde::Serialize;
use serde_json::Value;

use super::Ctx;
use crate::agents::investigate::Start;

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
            let limits = crate::agents::settings::limits(&p.settings)
                .map_err(|why| ApiError::invalid_params(Some("settings".into()), why))?;
            let running = ctx.agents.as_ref().map(|a| a.settings.clone());
            stored(ctx, move |s| {
                let saved = s.put_agent_settings(&p)?;
                if let Some(running) = running {
                    running.publish(&saved, limits);
                }
                Ok(saved)
            })
            .await
        }
        Params::AgentsOpenLive(_) | Params::AgentsLiveStarted(_) | Params::AgentsHandBack(_) => {
            Err(ApiError::new(
                Code::Unavailable,
                "live handover isn't available yet",
            ))
        }
        Params::AgentsInvestigate(p) => {
            let commands = commands(ctx)?;
            let cwd = commands.cwd.clone();
            let at = ctx.timer.now().into();
            let nonce = Nonce::fresh()
                .map_err(|_| ApiError::new(Code::Internal, "couldn't prepare an investigation"))?;
            let start = read(ctx, move |s| Start::prepare(s, p.on, at, nonce, &cwd)).await?;
            let id = start.run(&commands.host).await.map_err(command_error)?;
            head(ctx, id).await
        }
        Params::AgentsStop(p) => {
            host(ctx)?.stop(&p.session).await.map_err(command_error)?;
            head(ctx, p.session).await
        }
        Params::AgentsRetry(p) => {
            host(ctx)?.retry(&p.session).await.map_err(command_error)?;
            head(ctx, p.session).await
        }
        Params::AgentsMessage(p) => {
            p.check().map_err(invalid)?;
            // Another message may already have arrived before we answer. Only
            // the host knows the number assigned to this particular command.
            let entry = host(ctx)?
                .message_entry(&p.session, &p.text)
                .await
                .map_err(command_error)?;
            encode(entry)
        }
        Params::AgentsAnswerPermission(p) => {
            p.check().map_err(invalid)?;
            host(ctx)?
                .answer_permission(&p.ask, p.choice, ctx.timer.now().into())
                .await
                .map_err(command_error)?;
            answered(ctx, p.ask).await
        }
        Params::AgentsAnswerQuestion(p) => {
            p.check().map_err(invalid)?;
            let choice = matches!(p.answer, QuestionAnswer::Choice { .. });
            host(ctx)?
                .answer_question(&p.ask, p.answer, ctx.timer.now().into())
                .await
                .map_err(|e| {
                    if choice && matches!(e, HostError::Invalid(_)) {
                        ApiError::invalid_params(Some("answer.index".into()), e.to_string())
                    } else {
                        command_error(e)
                    }
                })?;
            answered(ctx, p.ask).await
        }
        other => Err(super::methods::not_served(other.method())),
    }
}

fn host(ctx: &Ctx) -> Result<&Host, ApiError> {
    Ok(&commands(ctx)?.host)
}

fn commands(ctx: &Ctx) -> Result<&crate::agents::Commands, ApiError> {
    ctx.agents
        .as_ref()
        .ok_or_else(|| ApiError::new(Code::Unavailable, "the agent host isn't running"))
}

async fn head(ctx: &Ctx, id: SessionId) -> Result<Value, ApiError> {
    stored(ctx, move |s| {
        s.session_brief(&id)?
            .ok_or(AgentsError::NotFound("session"))
    })
    .await
}

/// An answer is immutable. The waiting ask on the head may already be a new one.
async fn answered(ctx: &Ctx, id: AskId) -> Result<Value, ApiError> {
    stored(ctx, move |s| {
        s.ask_row(&id)?.ok_or(AgentsError::NotFound("ask"))
    })
    .await
}

fn command_error(e: HostError) -> ApiError {
    use HostError as H;
    use StoreError as S;
    let code = match e {
        H::NotFound | H::Store(S::NotFound(_)) => {
            return ApiError::new(Code::NotFound, "no such session or ask");
        }
        H::Conflict(_)
        | H::DrafterBusy { .. }
        | H::Ended
        | H::Store(S::Conflict(_) | S::DrafterBusy { .. }) => Code::Conflict,
        H::Invalid(_) | H::Store(S::Invalid(_)) => Code::InvalidParams,
        H::AskEnded { state } | H::Store(S::AskEnded { state }) => return ended(state),
        H::Busy | H::Gone | H::Full => Code::Unavailable,
        H::Store(S::Failed(_)) => {
            return ApiError::new(
                Code::Internal,
                "the agent store couldn't complete the command",
            );
        }
    };
    ApiError::new(code, e.to_string())
}

async fn stored<T, F>(ctx: &Ctx, job: F) -> Result<Value, ApiError>
where
    T: Serialize + Send + 'static,
    F: FnOnce(&mut Store) -> Result<T, AgentsError> + Send + 'static,
{
    encode(read(ctx, job).await?)
}

async fn read<T, F>(ctx: &Ctx, job: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&mut Store) -> Result<T, AgentsError> + Send + 'static,
{
    ctx.store
        .call(move |s| Ok(job(s)))
        .await
        .map_err(|e| ApiError::new(Code::Internal, e.to_string()))?
        .map_err(refused)
}

fn encode(value: impl Serialize) -> Result<Value, ApiError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_failures_keep_their_kind_and_internal_store_words_stay_private() {
        for e in [HostError::Busy, HostError::Full, HostError::Gone] {
            assert_eq!(command_error(e).code, Code::Unavailable);
        }
        assert_eq!(command_error(HostError::NotFound).code, Code::NotFound);
        assert_eq!(command_error(HostError::Ended).code, Code::Conflict);
        let failed = command_error(HostError::Store(StoreError::Failed("private".into())));
        assert_eq!(failed.code, Code::Internal);
        assert!(!failed.message.contains("private"));
    }
}
