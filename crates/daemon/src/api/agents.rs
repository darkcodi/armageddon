//! Stored agent sessions are readable without a running model. Commands go only to
//! the daemon's host, after the connection has checked the method's capability.

pub(crate) mod incident;
mod review;

use armageddon_agents::host::{AskAdapter, Host, HostError, StoreError};
use armageddon_agents::prompt::Nonce;
use armageddon_core::store::{AgentsError, Store};
use armageddon_core::token::mask_all;
use armageddon_proto::error::Problem;
use armageddon_proto::local_api::Response;
use armageddon_proto::local_api::agents::asks::{AskState, QuestionAnswer};
use armageddon_proto::local_api::agents::live::HandBack;
use armageddon_proto::local_api::wire::encode_line_capped;
use armageddon_proto::local_api::{ApiError, ApiErrorCode as Code, AskId, Params, SessionId};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

use super::{Ctx, peer::Verdict, permissions::PermissionView};
use crate::agents::handovers::App;
use crate::agents::investigate::Start;
use crate::changes::Changes;
use crate::executor::Executor;
use armageddon_proto::local_api::agents::settings::{AgentSettings, PutAgentSettings};

pub(super) struct Caller {
    app: Arc<App>,
    id: u64,
    max_line: usize,
}

impl Caller {
    pub(super) fn prepare(
        app: Option<&Arc<App>>,
        params: &Params,
        id: u64,
        max_line: usize,
    ) -> Result<Option<Self>, ApiError> {
        let Some(app) = app else { return Ok(None) };
        match params {
            Params::AgentsLiveStarted(p) => {
                p.check().map_err(invalid)?;
                app.starting(p).map_err(command_error)?;
            }
            Params::AgentsOpenLive(_) | Params::AgentsHandBack(_) => {}
            _ => return Ok(None),
        }
        Ok(Some(Self {
            app: app.clone(),
            id,
            max_line,
        }))
    }
}

fn terminal(ctx: &Ctx, caller: Option<Caller>) -> Result<Caller, ApiError> {
    commands(ctx)?;
    caller.ok_or_else(|| {
        ApiError::new(
            Code::Unavailable,
            "a live terminal needs an authenticated app connection",
        )
    })
}

pub(super) async fn call(
    ctx: &Ctx,
    params: Params,
    caller: Option<Caller>,
    peer: Verdict,
) -> Result<Value, ApiError> {
    match params {
        Params::AgentsAssistant(_) => stored(ctx, |s| Ok(s.assistant()?)).await,
        Params::AgentsAskDetails(p) => {
            p.check().map_err(invalid)?;
            stored(ctx, move |s| s.ask_details(&p)).await
        }
        Params::AgentsAsk(p) => {
            // A receipt is immutable and needs neither the host nor the current
            // selection. Core repeats this check inside the acceptance transaction.
            let (p, receipt) = read(ctx, move |s| {
                let receipt = s.ask_receipt(&p)?;
                Ok((p, receipt))
            })
            .await?;
            if let Some(receipt) = receipt {
                return encode(receipt);
            }
            p.check().map_err(invalid)?;
            let commands = commands(ctx)?;
            let adapter = AskAdapter::new(commands.cwd.clone(), mask_all);
            encode(
                commands
                    .host
                    .submit_assistant(p, adapter)
                    .await
                    .map_err(command_error)?,
            )
        }
        Params::AgentsList(p) => visible(ctx, peer, move |s| s.agents_page(&p)).await,
        Params::AgentsGet(p) => {
            visible(ctx, peer, move |s| {
                s.agent_session(&p.session)?
                    .ok_or(AgentsError::NotFound("session"))
            })
            .await
        }
        Params::AgentsWaiting(p) => {
            visible(ctx, peer, move |s| {
                s.ask_row(&p.ask)?
                    .filter(|row| row.session == p.session && row.state.needs_you())
                    .ok_or(AgentsError::NotFound("waiting ask"))
            })
            .await
        }
        Params::AgentsTranscript(p) => visible(ctx, peer, move |s| s.transcript(&p)).await,
        Params::AgentsSettingsGet(_) => stored(ctx, |s| s.agent_settings()).await,
        Params::AgentsReviewProjects(p) => review::get(ctx, p).await,
        Params::AgentsApplyReviewProject(p) => review::apply(ctx, p).await,
        Params::AgentsIncidentSettings(p) => incident::get(ctx, p).await,
        Params::AgentsApplyIncidentSettings(p) => incident::apply(ctx, p).await,
        Params::AgentsSettingsPut(p) => {
            p.check().map_err(invalid)?;
            let limits = crate::agents::settings::limits(&p.settings)
                .map_err(|why| ApiError::invalid_params(Some("settings".into()), why))?;
            let running = ctx.agents.as_ref().map(|a| a.settings.clone());
            let links = ctx.registry.links().clone();
            let executor = ctx.executor.clone();
            stored(ctx, move |s| {
                let saved = put_settings(s, &p, links.changes(), &executor)?;
                if let Some(running) = running
                    && running.publish(&saved, limits)
                {
                    links.review_binding_changed();
                }
                Ok(saved)
            })
            .await
        }
        Params::AgentsOpenLive(p) => {
            ordinary(ctx, &p.session).await?;
            let caller = terminal(ctx, caller)?;
            let offer = caller.app.open(&p.session).await.map_err(command_error)?;
            // The normal writer substitutes an error for a line over the cap.
            // No terminal can be launched from that answer, even on a healthy socket.
            if let Ok(response) = Response::ok(caller.id, &offer)
                && encode_line_capped(&response, caller.max_line).is_ok()
            {
                return response.outcome;
            }
            caller.app.discard(HandBack {
                session: p.session,
                live: offer.live,
            });
            Err(ApiError::new(
                Code::Internal,
                "couldn't send the live handover",
            ))
        }
        Params::AgentsLiveStarted(p) => {
            let caller = terminal(ctx, caller)?;
            caller
                .app
                .started(&ctx.store, p)
                .await
                .map_err(command_error)?;
            encode(armageddon_proto::local_api::Empty {})
        }
        Params::AgentsHandBack(p) => {
            terminal(ctx, caller)?
                .app
                .back(&p)
                .await
                .map_err(command_error)?;
            head(ctx, peer, p.session).await
        }
        Params::AgentsInvestigate(p) => {
            let commands = commands(ctx)?;
            let cwd = commands.cwd.clone();
            let at = ctx.timer.now().into();
            let nonce = Nonce::fresh()
                .map_err(|_| ApiError::new(Code::Internal, "couldn't prepare an investigation"))?;
            let start = read(ctx, move |s| Start::prepare(s, p.on, at, nonce, &cwd)).await?;
            let id = start.run(&commands.host).await.map_err(command_error)?;
            head(ctx, peer, id).await
        }
        Params::AgentsStop(p) => {
            host(ctx)?.stop(&p.session).await.map_err(command_error)?;
            head(ctx, peer, p.session).await
        }
        Params::AgentsRetry(p) => {
            ordinary(ctx, &p.session).await?;
            host(ctx)?.retry(&p.session).await.map_err(command_error)?;
            head(ctx, peer, p.session).await
        }
        Params::AgentsMessage(p) => {
            p.check().map_err(invalid)?;
            ordinary(ctx, &p.session).await?;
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

async fn ordinary(ctx: &Ctx, id: &SessionId) -> Result<(), ApiError> {
    let panel = read(ctx, |s| Ok(s.assistant()?.session)).await?;
    if panel.as_ref() == Some(id) {
        return Err(ApiError::new(Code::Conflict, "Use Ask for this session."));
    }
    Ok(())
}

fn host(ctx: &Ctx) -> Result<&Host, ApiError> {
    Ok(&commands(ctx)?.host)
}

pub(super) fn commands(ctx: &Ctx) -> Result<&crate::agents::Commands, ApiError> {
    ctx.agents
        .as_ref()
        .ok_or_else(|| ApiError::new(Code::Unavailable, "the agent host isn't running"))
}

async fn visible<T, F>(ctx: &Ctx, peer: Verdict, job: F) -> Result<Value, ApiError>
where
    T: Serialize + PermissionView + Send + 'static,
    F: FnOnce(&mut Store) -> Result<T, AgentsError> + Send + 'static,
{
    encode(read(ctx, job).await?.for_peer(peer))
}

async fn head(ctx: &Ctx, peer: Verdict, id: SessionId) -> Result<Value, ApiError> {
    visible(ctx, peer, move |s| {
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

/// In the writer job. Any committed revision retires every ready incident
/// (core's `incident_policy`), and an ask gate can retire a pending move,
/// without returning effects. Wake the executor and fixed reads for both.
pub(crate) fn put_settings(
    s: &mut Store,
    p: &PutAgentSettings,
    changes: &Changes,
    executor: &Executor,
) -> Result<AgentSettings, AgentsError> {
    let saved = s.put_agent_settings(p)?;
    executor.rearm();
    changes.recheck_reads();
    Ok(saved)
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
