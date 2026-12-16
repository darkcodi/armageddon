//! Calls the person makes through the app: settings (SPEC §9.2, §9.3) and Restart's bookkeeping.
//!
//! A settings put carries the bridge's secrets. They are forwarded once and forgotten (§9.3):
//! the put is borrowed for the one call, serialised by the client, and nothing here keeps,
//! logs or returns it.

use armageddon_bridge::CallError;
use armageddon_proto::local_api::bridges::Settings;
use armageddon_proto::local_api::{ApiError, ApiErrorCode, CallFailure, ErrorDetails};
use armageddon_proto::{BridgeId, SettingsPut, SettingsPutReply};
use tokio::sync::OwnedSemaphorePermit;

use super::{Callable, Links, lock};

impl Links {
    /// `bridges.settings_get`: the bridge's values, and its hello's settings schema.
    pub async fn settings(&self, id: &BridgeId) -> Result<Settings, ApiError> {
        let callable = self.callable(id)?;
        let permit = self.permit(&callable).await?;
        let settings = callable.client.settings().await.map_err(unavailable)?;
        drop(permit);
        self.saw_revision(id, settings.revision.clone());
        Ok(Settings {
            settings,
            schema: callable.known.settings_schema.clone(),
        })
    }

    /// `bridges.settings_put`, forwarded as it is. The bridge's `409` is `conflict` with its
    /// current revision when it can be read; its `422` is `invalid_settings` with its problems.
    pub async fn put_settings(
        &self,
        id: &BridgeId,
        put: &SettingsPut,
    ) -> Result<SettingsPutReply, ApiError> {
        let callable = self.callable(id)?;
        let permit = self.permit(&callable).await?;
        let answer = callable.client.put_settings(put).await;
        let outcome = match &answer {
            Ok(_) => "saved",
            Err(CallError::Status { status: 409, .. }) => "conflict",
            Err(CallError::Status { status: 422, .. }) => "refused",
            Err(_) => "failed",
        };
        tracing::info!(bridge = id.as_str(), outcome, "settings put");
        let reply = match answer {
            Ok(reply) => reply,
            Err(CallError::Status {
                status: 409, error, ..
            }) => {
                let revision = callable.client.settings().await.ok().map(|s| s.revision);
                if let Some(revision) = &revision {
                    self.saw_revision(id, revision.clone());
                }
                let message = error.map_or_else(
                    || "the settings changed elsewhere".to_owned(),
                    |e| e.message,
                );
                return Err(ApiError::with(
                    ApiErrorCode::Conflict,
                    message,
                    ErrorDetails {
                        revision,
                        ..ErrorDetails::default()
                    },
                ));
            }
            Err(CallError::Status {
                status: 422,
                error: Some(error),
                ..
            }) => {
                return Err(ApiError::with(
                    ApiErrorCode::InvalidSettings,
                    error.message,
                    ErrorDetails {
                        problems: error.problems,
                        ..ErrorDetails::default()
                    },
                ));
            }
            Err(e) => return Err(unavailable(e)),
        };
        drop(permit);
        if reply.restart_required
            && let Some(since) = callable.process_since
            && let Some(link) = lock(&self.bridges).get_mut(id)
        {
            link.restart_required = Some(since);
        }
        self.saw_revision(id, reply.revision.clone());
        // Even when the revision didn't move: `restart_required` may have.
        self.config.changes.bridge(id);
        Ok(reply)
    }

    /// One of the bridge's permits, waiting at most a call's time for one to free.
    pub(super) async fn permit(
        &self,
        callable: &Callable,
    ) -> Result<OwnedSemaphorePermit, ApiError> {
        match tokio::time::timeout(
            self.config.timeouts.call,
            callable.permits.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => Ok(permit),
            _ => Err(ApiError::new(
                ApiErrorCode::Unavailable,
                format!(
                    "the bridge is busy: all {} of its calls are in use",
                    callable.known.max_in_flight
                ),
            )),
        }
    }
}

/// How a call failed, by name.
pub(super) fn failure(error: &CallError) -> CallFailure {
    match error {
        CallError::Connect(_) | CallError::Build(_) => CallFailure::Connect,
        CallError::Timeout { .. } | CallError::Expired => CallFailure::Timeout,
        CallError::Network(_) => CallFailure::Network,
        CallError::Unauthorized(_) => CallFailure::Unauthorized,
        CallError::Status { status, .. } => CallFailure::Status { status: *status },
        CallError::Malformed { .. } => CallFailure::Malformed,
        CallError::TooLarge { .. } => CallFailure::TooLarge,
    }
}

/// A failed call, for the app: `unavailable`, saying how.
fn unavailable(error: CallError) -> ApiError {
    ApiError::with(
        ApiErrorCode::Unavailable,
        error.to_string(),
        ErrorDetails {
            failure: Some(failure(&error)),
            ..ErrorDetails::default()
        },
    )
}
