//! Requests (SPEC §9.6, §13): checked, stored as `created`, then sent by a task of their own
//! with the same `request_id` and bytes on every retry. The task ends when the send does; a
//! request's deadline is kept by one sweeper for every bridge, which marks each open request
//! past its deadline `expired`, after a restart too. An outcome, on time or late, decides the
//! final state (§13.2: late results are still stored).

use std::sync::{Arc, Weak};
use std::time::Duration;

use armageddon_bridge::{BridgeClient, CallError, PreparedRequest, RequestDelivery, TokioPacer};
use armageddon_core::ids::request_id;
use armageddon_core::store::{NewRequest, ResultCheck};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use armageddon_proto::requests::{ChangeDiffResult, ObjectResult, PingResult};
use armageddon_proto::vocab::{RequestKind, StandardRequestKind};
use armageddon_proto::{
    BridgeId, ErrorCode, ErrorDetail, RequestCall, RequestId, RequestOutcome, ScopeId, Timestamp,
};
use jiff::SignedDuration;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, Semaphore};

use super::{Counted, Known, Links, lock};
use crate::ingest::hello::Schemas;
use crate::schema;
use crate::store::{StoreCallError, StoreHandle};
use crate::timer::{RECHECK, Timer};

/// How long a Scan now may run (SPEC §13.4's `scan`, from the app).
pub const SCAN_NOW_DEADLINE: Duration = Duration::from_secs(5 * 60);

impl Links {
    /// Starts a request: checked, stored, and sent by a task of its own. Gives its id.
    pub async fn request(
        &self,
        id: &BridgeId,
        kind: RequestKind,
        params: Map<String, Value>,
        deadline: jiff::Timestamp,
    ) -> Result<RequestId, ApiError> {
        self.request_for(id, kind, params, deadline, None).await
    }

    pub(crate) async fn request_for(
        &self,
        id: &BridgeId,
        kind: RequestKind,
        params: Map<String, Value>,
        deadline: jiff::Timestamp,
        agent: Option<crate::agents::Submission>,
    ) -> Result<RequestId, ApiError> {
        let callable = self.callable(id)?;
        let now = self.timer.now();
        if deadline <= now {
            return Err(ApiError::invalid_params(
                Some("deadline".into()),
                "the deadline has passed",
            ));
        }
        if !callable.known.request_kinds.contains(&kind) {
            return Err(ApiError::invalid_params(
                Some("kind".into()),
                format!("the bridge doesn't answer {kind} requests"),
            ));
        }
        let call = RequestCall {
            request_id: match &agent {
                Some(a) => a.request.clone(),
                None => request_id(now).map_err(|e| {
                    ApiError::new(ApiErrorCode::Internal, format!("no request id: {e:?}"))
                })?,
            },
            kind: kind.clone(),
            params,
            deadline: deadline.into(),
        };
        // On a blocking thread, in the bridge's turn: a vendor kind's params are checked
        // against its schema, which can take a few seconds on a large value.
        let turn = tokio::time::timeout(self.config.timeouts.call, self.check_turn(id))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| {
                ApiError::new(
                    ApiErrorCode::Unavailable,
                    "the bridge's checks are busy; try again",
                )
            })?;
        let schemas = callable.known.schemas.clone();
        let (call, checked) = tokio::task::spawn_blocking(move || {
            let checked = check_params(&call, &schemas);
            drop(turn);
            (call, checked)
        })
        .await
        .map_err(|e| ApiError::new(ApiErrorCode::Internal, format!("params unchecked: {e}")))?;
        checked?;
        let prepared = PreparedRequest::new(&call)
            .map_err(|e| ApiError::invalid_params(Some("params".into()), e.to_string()))?;

        let row = NewRequest {
            id: call.request_id.clone(),
            bridge: id.clone(),
            kind,
            params: call.params.clone(),
            deadline: call.deadline,
        };
        let max = self.config.max_open_requests;
        let stored = self
            .store
            .call(move |s| {
                if let Some(agent) = agent {
                    return Ok(agent.start(s, &row, now, max));
                }
                if s.open_requests(&row.bridge)? >= max {
                    return Ok(Err(ApiError::new(
                        ApiErrorCode::Unavailable,
                        format!("the bridge has {max} requests open; try again when one ends"),
                    )));
                }
                s.new_request(&row, now)?;
                Ok(Ok(true))
            })
            .await
            .map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()))??;
        if !stored {
            return Ok(call.request_id);
        }
        self.sweep.notify_one();

        let send = Send::new(self, id, &call, callable, prepared);
        if let Some(link) = lock(&self.bridges).get_mut(id)
            && !self.closed()
        {
            while link.requests.try_join_next().is_some() {}
            link.requests.spawn_on(send.run(), &self.runtime);
        }
        Ok(call.request_id)
    }

    /// `bridges.scan_now`: a `scan` request for `scopes`, or all of them, due in 5 minutes.
    pub async fn scan_now(
        &self,
        id: &BridgeId,
        scopes: Vec<ScopeId>,
    ) -> Result<RequestId, ApiError> {
        if let Some(known) = self.known(id) {
            for (i, scope) in scopes.iter().enumerate() {
                if !known.scopes.contains(scope) {
                    return Err(ApiError::invalid_params(
                        Some(format!("scopes[{i}]")),
                        format!("{scope} isn't one of the bridge's scopes"),
                    ));
                }
            }
        }
        let params = if scopes.is_empty() {
            Map::new()
        } else {
            let mut params = Map::new();
            params.insert("scopes".into(), json!(scopes));
            params
        };
        let deadline = self
            .timer
            .now()
            .checked_add(
                SignedDuration::try_from(SCAN_NOW_DEADLINE).unwrap_or(SignedDuration::ZERO),
            )
            .map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()))?;
        let kind = RequestKind::from(StandardRequestKind::Scan);
        self.request(id, kind, params, deadline).await
    }
}

/// The params as the kind wants them: a standard kind's by proto's types, a vendor kind's by
/// its hello's `params_schema`.
fn check_params(call: &RequestCall, schemas: &Schemas) -> Result<(), ApiError> {
    if let Some(parsed) = call.standard_params() {
        return parsed.map(|_| ()).map_err(ApiError::from);
    }
    if let Some(validator) = schemas.params.get(&call.kind)
        && let Some(problem) = schema::first_problem(validator, &Value::Object(call.params.clone()))
    {
        return Err(ApiError::invalid_params(Some("params".into()), problem));
    }
    Ok(())
}

/// `check`'s answer, or, if it panics, the result marked as not checked: the outcome still
/// decides its request, and a result the daemon couldn't check is never given out.
fn guarded(check: impl FnOnce() -> ResultCheck) -> ResultCheck {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).unwrap_or_else(|_| {
        tracing::error!("a result's check failed; it is kept, marked as not checked");
        ResultCheck::Invalid("the daemon could not check this result".to_owned())
    })
}

/// Whether an outcome's result is what its kind gives: a standard kind's by proto's types, a
/// vendor kind's by its hello's `result_schema`. A result that isn't is stored, marked, with
/// the first problem. CPU work on up to 4 MiB: run it on a blocking thread, in the bridge's
/// turn (`Links::check_turn`). A check that fails marks the result as not checked.
pub fn check_result(
    kind: &RequestKind,
    outcome: &RequestOutcome,
    schemas: &Schemas,
) -> ResultCheck {
    guarded(|| check(kind, outcome, schemas))
}

fn check(kind: &RequestKind, outcome: &RequestOutcome, schemas: &Schemas) -> ResultCheck {
    let Some(result) = &outcome.result else {
        return ResultCheck::None;
    };
    fn read<T: DeserializeOwned>(outcome: &RequestOutcome) -> ResultCheck {
        match outcome.result_as::<T>() {
            Some(Err(e)) => ResultCheck::Invalid(match e.field {
                Some(field) => format!("{field}: {}", e.message),
                None => e.message,
            }),
            _ => ResultCheck::Valid,
        }
    }
    match kind.standard() {
        Some(StandardRequestKind::Object) => read::<ObjectResult>(outcome),
        Some(StandardRequestKind::ChangeDiff) => read::<ChangeDiffResult>(outcome),
        Some(StandardRequestKind::TestPing) => read::<PingResult>(outcome),
        Some(
            standard @ (StandardRequestKind::Scan
            | StandardRequestKind::Thread
            | StandardRequestKind::Search),
        ) => ResultCheck::Invalid(format!(
            "{standard}'s answer is events: it has no result (SPEC §13.4)"
        )),
        None => match schemas.results.get(kind) {
            Some(validator) => match schema::first_problem(validator, result.as_value()) {
                Some(problem) => ResultCheck::Invalid(problem),
                None => ResultCheck::Valid,
            },
            None => ResultCheck::Valid,
        },
    }
}

/// One request being sent.
pub(super) struct Send {
    bridge: BridgeId,
    kind: RequestKind,
    client: Arc<BridgeClient>,
    permits: Arc<Semaphore>,
    known: Arc<Known>,
    prepared: PreparedRequest,
    deadline: jiff::Timestamp,
    timer: Arc<dyn Timer>,
    store: StoreHandle,
    /// For the bridge's turn to check a final answer.
    links: Weak<Links>,
    changes: Arc<crate::changes::Changes>,
    _counted: Counted,
}

impl Send {
    pub(super) fn new(
        links: &Links,
        id: &BridgeId,
        call: &RequestCall,
        callable: super::Callable,
        prepared: PreparedRequest,
    ) -> Self {
        Self {
            bridge: id.clone(),
            kind: call.kind.clone(),
            client: callable.client,
            permits: callable.permits,
            known: callable.known,
            prepared,
            deadline: call.deadline.as_jiff(),
            timer: links.timer.clone(),
            store: links.store.clone(),
            links: links.me.clone(),
            changes: links.changes().clone(),
            _counted: Counted::new(&links.tasks),
        }
    }

    /// The time left before the deadline, by the daemon's clock.
    fn left(&self) -> Duration {
        Duration::try_from(self.deadline.duration_since(self.timer.now())).unwrap_or_default()
    }

    /// Waits for a permit, then sends, holding it through every retry, then records how the
    /// send ended. Gives up at the deadline: the sweeper marks the request then.
    async fn run(self) {
        let permit =
            match tokio::time::timeout(self.left(), self.permits.clone().acquire_owned()).await {
                Ok(Ok(permit)) => permit,
                _ => return,
            };
        let sent = self
            .client
            .send_request(&self.prepared, self.left(), &TokioPacer::start())
            .await;
        drop(permit);
        self.record(sent.delivery).await;
    }

    pub(super) async fn record(self, delivery: RequestDelivery) {
        let id = self.prepared.id().clone();
        let bridge = self.bridge.clone();
        // Validation can queue behind another answer. The local settlement
        // time belongs to the writer that decides whether this answer is late.
        let timer = self.timer.clone();
        let changes = self.changes.clone();
        let recorded = match delivery {
            RequestDelivery::Accepted => {
                self.store
                    .call(move |s| s.request_sent(&id, timer.now()))
                    .await
            }
            RequestDelivery::Final(outcome) => {
                let kind = self.kind.clone();
                let known = self.known.clone();
                let turn = self.links.upgrade();
                let turn = match &turn {
                    Some(links) => links.check_turn(&self.bridge).await,
                    None => None,
                };
                let checked = tokio::task::spawn_blocking(move || {
                    let check = check_result(&kind, &outcome, &known.schemas);
                    drop(turn);
                    (outcome, check)
                })
                .await;
                let Ok((outcome, check)) = checked else {
                    tracing::error!(
                        bridge = %self.bridge,
                        "a final outcome's check was cancelled; the request will expire"
                    );
                    return;
                };
                self.store
                    .call(move |s| {
                        let (_, receipt) =
                            s.record_outcome_with_changes(&bridge, &outcome, &check, timer.now())?;
                        changes.requests(receipt);
                        Ok(())
                    })
                    .await
            }
            RequestDelivery::Refused(error) | RequestDelivery::Failed(error) => {
                let detail = detail(&error);
                self.store
                    .call(move |s| {
                        changes.requests(s.request_failed_with_changes(
                            &id,
                            &detail,
                            timer.now(),
                        )?);
                        Ok(())
                    })
                    .await
            }
        };
        if let Err(e) = recorded {
            tracing::error!(error = %e, "couldn't record how a request was sent");
        }
    }
}

/// Why a request couldn't be delivered: the bridge's own error when it gave one.
fn detail(error: &CallError) -> ErrorDetail {
    match error {
        CallError::Status {
            error: Some(detail),
            ..
        }
        | CallError::Unauthorized(Some(detail)) => (**detail).clone(),
        CallError::Expired => ErrorDetail::new(ErrorCode::Expired, error.to_string()),
        other => ErrorDetail::new(ErrorCode::Unavailable, other.to_string()),
    }
}

/// The one task that keeps every request's deadline: at each wake it marks every open request
/// past its deadline `expired`, then sleeps until the earliest open deadline, at most a minute
/// at a time, or until a new request is made. Ends when the store closes.
pub(super) async fn sweeper(
    timer: Arc<dyn Timer>,
    store: StoreHandle,
    sweep: Arc<Notify>,
    changes: Arc<crate::changes::Changes>,
) {
    loop {
        let now = timer.now();
        let publish = changes.clone();
        let next = store
            .call(move |s| {
                publish.requests(s.expire_requests_with_changes(now)?);
                s.next_deadline()
            })
            .await;
        let next: Option<Timestamp> = match next {
            Ok(next) => next,
            Err(StoreCallError::Closed) => return,
            Err(e) => {
                tracing::error!(error = %e, "couldn't expire requests");
                None
            }
        };
        let recheck = now
            .checked_add(SignedDuration::try_from(RECHECK).unwrap_or(SignedDuration::ZERO))
            .unwrap_or(now);
        let wake = next.map_or(recheck, |n| n.as_jiff().min(recheck));
        tokio::select! {
            () = timer.sleep_until(wake) => {}
            () = sweep.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_that_fails_keeps_the_result_marked_unchecked() {
        assert_eq!(guarded(|| ResultCheck::Valid), ResultCheck::Valid);
        let failed = guarded(|| panic!("a dependency's bug"));
        assert_eq!(
            failed,
            ResultCheck::Invalid("the daemon could not check this result".to_owned())
        );
    }
}
