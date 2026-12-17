//! One governed selection. Nothing is returned until settlement succeeds.

use std::path::PathBuf;

use armageddon_proto::local_api::{
    agents::settings::{
        MAX_DAY_BUDGET_MICROS, MAX_ROLE_AT_ONCE, MAX_RUN_BUDGET_MICROS, MIN_BUDGET_MICROS,
        RoleSettings,
    },
    proposals::AgentRole,
};
use serde_json::Value;
use tokio::time::Instant;

use super::{Batch, Candidate, Prepared};
use crate::{
    Budget, InferenceRequest, Role,
    governor::{RunId, day::usd},
    runtime::{BoxFuture, Inference, InferenceError},
};

pub struct Config {
    /// The daemon's empty inference directory.
    pub cwd: PathBuf,
    pub settings: RoleSettings,
    /// Includes queue, writer preflight, model and settlement.
    pub deadline: Instant,
}

/// The writer rechecks settings and the exact members, then claims all
/// of them under this reservation in one transaction before returning Ok.
#[derive(Clone, PartialEq, Eq)]
pub struct Running {
    pub batch: Batch,
    pub run: RunId,
    pub settings: RoleSettings,
}

pub struct Completed {
    pub running: Running,
    /// An empty selection is a successful decline. All members are consumed.
    pub candidates: Vec<Candidate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreflightError {
    #[error("The evidence or settings changed.")]
    Changed,
    #[error("Commitment extraction is disabled.")]
    Disabled,
    #[error("The selection could not be claimed.")]
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExtractError {
    #[error("Invalid commitment settings.")]
    Settings,
    #[error("Commitment extraction was refused.")]
    Refused,
    #[error(transparent)]
    Preflight(#[from] PreflightError),
    #[error("Commitment extraction timed out.")]
    Timeout,
    #[error("Commitment extraction unavailable.")]
    Unavailable,
    #[error("Invalid commitment selection.")]
    Answer,
    #[error("Could not record the cost of commitment extraction.")]
    Settlement,
}

impl From<InferenceError> for ExtractError {
    fn from(error: InferenceError) -> Self {
        match error {
            InferenceError::Timeout(_) => Self::Timeout,
            InferenceError::NoOutput { .. } | InferenceError::Mismatch { .. } => Self::Answer,
            _ => Self::Unavailable,
        }
    }
}

type Check = Box<dyn FnOnce(Running) -> BoxFuture<'static, Result<(), PreflightError>> + Send>;

pub struct CommitmentRequest {
    prepared: Prepared,
    config: Config,
    budget: Option<Budget>,
    check: Check,
}

/// Only the governed path can construct this backend request.
pub struct AdmittedCommitments(InferenceRequest);

impl CommitmentRequest {
    pub(crate) fn budget(&self) -> Option<Budget> {
        self.budget
    }

    pub(crate) async fn preflight(
        self,
        run: RunId,
    ) -> Result<(AdmittedCommitments, Prepared, Running), ExtractError> {
        let Config {
            deadline,
            settings,
            cwd,
        } = self.config;
        if Instant::now() >= deadline {
            return Err(ExtractError::Timeout);
        }
        let running = Running {
            batch: self.prepared.batch.clone(),
            run,
            settings,
        };
        (self.check)(running.clone()).await?;
        let request = InferenceRequest {
            role: Role::Summarize,
            cwd,
            model: Some(running.settings.model.as_str().into()),
            budget: self.budget,
            prompt: self.prepared.prompt.user().to_owned(),
            system_prompt: self.prepared.prompt.system().to_owned(),
            timeout: deadline.saturating_duration_since(Instant::now()),
        };
        if request.timeout.is_zero() {
            return Err(ExtractError::Timeout);
        }
        Ok((AdmittedCommitments(request), self.prepared, running))
    }
}

impl AdmittedCommitments {
    pub(crate) fn into_parts(self) -> (InferenceRequest, Value) {
        (self.0, Prepared::schema())
    }
}

/// Dropping this future stops the call. Never retry a claim whose outcome
/// is uncertain, including cancellation inside or after the writer callback.
pub async fn extract<F>(
    inference: &dyn Inference,
    prepared: Prepared,
    config: Config,
    preflight: impl FnOnce(Running) -> F + Send + 'static,
) -> Result<Completed, ExtractError>
where
    F: Future<Output = Result<(), PreflightError>> + Send + 'static,
{
    let deadline = config.deadline;
    if Instant::now() >= deadline {
        return Err(ExtractError::Timeout);
    }
    let s = &config.settings;
    if !config.cwd.is_absolute()
        || s.role != AgentRole::Summarize
        || s.at_once > MAX_ROLE_AT_ONCE
        || (prepared.mask)(s.model.as_str()) != s.model.as_str()
        || s.per_day_micros
            .is_some_and(|b| !(MIN_BUDGET_MICROS..=MAX_DAY_BUDGET_MICROS).contains(&b))
    {
        return Err(ExtractError::Settings);
    }
    if s.at_once == 0 {
        return Err(ExtractError::Refused);
    }
    let budget = match s.per_run_micros {
        Some(b @ MIN_BUDGET_MICROS..=MAX_RUN_BUDGET_MICROS) => {
            Some(Budget::usd(usd(b)).map_err(|_| ExtractError::Settings)?)
        }
        Some(_) => return Err(ExtractError::Settings),
        None => None,
    };
    let request = CommitmentRequest {
        prepared,
        config,
        budget,
        check: Box::new(move |running| Box::pin(preflight(running))),
    };
    let completed = tokio::time::timeout_at(deadline, inference.commitments(request))
        .await
        .map_err(|_| ExtractError::Timeout)??;
    if Instant::now() >= deadline {
        return Err(ExtractError::Timeout);
    }
    Ok(completed)
}
