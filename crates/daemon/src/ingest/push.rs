//! The bridge → daemon endpoints (SPEC §8). Each reads its body, then makes one store job that
//! checks the bridge has a hello and does the work. Everything a push changes is changed inside
//! that job, after its commit, so a push whose caller gave up at the deadline leaves exactly
//! what a push that answered leaves; only its answer differs.

use std::sync::Arc;

use armageddon_core::store::{Store, StoreError};
use armageddon_proto::error::from_slice;
use armageddon_proto::hello::DaemonInfo;
use armageddon_proto::{
    ErrorCode, ErrorDetail, EventsPush, Hello, HelloResponse, OutcomesPush, PerItem, Problem,
    ProtocolVersion, PushResponse, Rejection, ScansPush, StatusPush,
};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use tokio::time::Instant;

use super::Ingest;
use super::auth::{BodySize, Caller};
use super::body;
use super::error::ApiError;
use super::hello;
use super::status::BridgeStatus;
use crate::store::StoreCallError;

/// A push stopped before its work, with what the log line needs.
struct Stop {
    error: ApiError,
    body: Option<usize>,
}

impl From<ApiError> for Stop {
    fn from(error: ApiError) -> Self {
        Self { error, body: None }
    }
}

/// What every push has: who sent it, its deadline, and its body.
struct Push {
    caller: armageddon_proto::BridgeId,
    deadline: Instant,
    bytes: Vec<u8>,
}

impl Ingest {
    /// The caller and deadlines, then the body.
    async fn push(&self, request: Request) -> Result<Push, Stop> {
        let (caller, deadline, body_deadline) = self.context(&request)?;
        let (parts, body) = request.into_parts();
        let read = body::read(&parts.headers, body, body_deadline)
            .await
            .map_err(|r| Stop {
                error: r.error,
                body: Some(r.inflated),
            })?;
        Ok(Push {
            caller,
            deadline,
            bytes: read.bytes,
        })
    }

    fn context(
        &self,
        request: &Request,
    ) -> Result<(armageddon_proto::BridgeId, Instant, Instant), ApiError> {
        let caller = request
            .extensions()
            .get::<Caller>()
            .map(|c| c.0.clone())
            .ok_or_else(ApiError::unauthorized)?;
        // The handler starts as the headers are read: the layers before it don't wait.
        let arrived = Instant::now();
        let deadline = arrived + self.push_timeout;
        let body_deadline = (arrived + self.body_timeout).min(deadline);
        Ok((caller, deadline, body_deadline))
    }

    /// Runs `job` on the store thread, giving up at `deadline` with 503. A job that has
    /// started still commits: the bridge sends again and gets duplicates.
    async fn store<T, F>(&self, deadline: Instant, job: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, StoreError> + Send + 'static,
    {
        match tokio::time::timeout_at(deadline, self.store.call(job)).await {
            Err(_) => Err(ApiError::unavailable(
                "the daemon didn't finish in time; send it again",
            )),
            Ok(Ok(value)) => Ok(value),
            Ok(Err(StoreCallError::Closed)) => Err(ApiError::unavailable("the daemon is stopping")),
            Ok(Err(e)) => {
                tracing::error!(error = %e, "a push's store job failed");
                Err(ApiError::internal("the daemon couldn't store this push"))
            }
        }
    }
}

/// The answer to a push: its body, or its refusal, with what the log line needs.
fn answer<T: Serialize>(result: Result<(T, usize), Stop>) -> Response {
    match result {
        Ok((value, size)) => with_size(json(&value), Some(size)),
        Err(stop) => with_size(stop.error.into_response(), stop.body),
    }
}

/// `200` with `value` as JSON.
fn json<T: Serialize>(value: &T) -> Response {
    match serde_json::to_vec(value) {
        Ok(bytes) => {
            let mut response = Response::new(axum::body::Body::from(bytes));
            response.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("application/json"),
            );
            response
        }
        Err(e) => {
            ApiError::internal(format!("the answer couldn't be written: {e}")).into_response()
        }
    }
}

fn with_size(mut response: Response, size: Option<usize>) -> Response {
    if let Some(size) = size {
        response.extensions_mut().insert(BodySize(size));
    }
    response
}

/// Gives `Ok(Err(HelloRequired))` from inside a store job.
struct HelloRequired;

fn gate<T>(result: Result<Result<T, HelloRequired>, ApiError>) -> Result<T, ApiError> {
    result?.map_err(|HelloRequired| ApiError::hello_required())
}

/// `POST /v1/hello` (SPEC §8.1).
pub async fn hello(State(ingest): State<Ingest>, request: Request) -> Response {
    answer(hello_inner(&ingest, request).await)
}

async fn hello_inner(ingest: &Ingest, request: Request) -> Result<(HelloResponse, usize), Stop> {
    let push = ingest.push(request).await?;
    let size = push.bytes.len();
    let stop = |error: ApiError| Stop {
        error,
        body: Some(size),
    };
    let parsed: Hello = match from_slice(&push.bytes) {
        Ok(hello) => hello,
        Err(e) if e.code == ErrorCode::InvalidJson => return Err(stop(ApiError::body(&e))),
        Err(e) => return Err(stop(ApiError::invalid_hello(vec![e.to_problem()]))),
    };
    let mode = ingest
        .registry
        .get(&push.caller)
        .map(|b| b.registration.mode)
        .ok_or_else(|| stop(ApiError::unauthorized()))?;

    // The schemas are compiled on a blocking thread: CPU work, and a dependency that could
    // panic on odd input must not take a worker down.
    let checked = Arc::new(parsed);
    let checking = checked.clone();
    let checks = tokio::task::spawn_blocking(move || hello::check(&checking, &mode));
    let _schemas = match tokio::time::timeout_at(push.deadline, checks).await {
        Err(_) => {
            return Err(stop(ApiError::unavailable(
                "the hello's schemas took too long to check",
            )));
        }
        Ok(Ok(Ok(schemas))) => schemas,
        Ok(Ok(Err(problems))) => return Err(stop(ApiError::invalid_hello(problems))),
        Ok(Err(_)) => {
            return Err(stop(ApiError::invalid_hello(vec![Problem::new(
                ".",
                "a schema in this hello couldn't be checked",
            )])));
        }
    };

    let warnings = hello::warnings(&checked);
    let id = push.caller.clone();
    let board = ingest.status.clone();
    let clock = ingest.clock.clone();
    ingest
        .store(push.deadline, move |s| {
            let now = clock.now();
            s.set_hello(&id, &checked, now)?;
            board.set(
                &id,
                BridgeStatus {
                    state: checked.state,
                    message: checked.message.clone(),
                    until: None,
                    at: now,
                },
            );
            Ok(())
        })
        .await
        .map_err(stop)?;
    Ok((
        HelloResponse {
            protocol: ProtocolVersion::CURRENT,
            daemon: DaemonInfo {
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            bridge_id: push.caller,
            warnings,
        },
        size,
    ))
}

/// `POST /v1/events` (SPEC §8.2).
pub async fn events(State(ingest): State<Ingest>, request: Request) -> Response {
    answer(
        async {
            let push = ingest.push(request).await?;
            let size = push.bytes.len();
            let parsed: EventsPush =
                from_slice(&push.bytes).map_err(|e| sized(ApiError::body(&e), size))?;
            let id = push.caller;
            let clock = ingest.clock.clone();
            let result = ingest
                .store(push.deadline, move |s| {
                    if !s.has_hello(&id)? {
                        return Ok(Err(HelloRequired));
                    }
                    Ok(Ok(s.ingest_events(&id, &parsed.events, clock.now())?))
                })
                .await;
            gate(result).map(|r| (r, size)).map_err(|e| sized(e, size))
        }
        .await,
    )
}

/// `POST /v1/scans` (SPEC §8.3).
pub async fn scans(State(ingest): State<Ingest>, request: Request) -> Response {
    answer(
        async {
            let push = ingest.push(request).await?;
            let size = push.bytes.len();
            let parsed: ScansPush =
                from_slice(&push.bytes).map_err(|e| sized(ApiError::body(&e), size))?;
            let id = push.caller.clone();
            let clock = ingest.clock.clone();
            let result = ingest
                .store(push.deadline, move |s| {
                    if !s.has_hello(&id)? {
                        return Ok(Err(HelloRequired));
                    }
                    let receipt = s.ingest_scans(&id, &parsed.scans, clock.now())?;
                    for index in &receipt.clamped {
                        let scan = parsed
                            .scans
                            .get(usize::try_from(*index).unwrap_or(usize::MAX))
                            .and_then(PerItem::valid)
                            .map(|r| r.scan_id.as_str().to_owned());
                        tracing::warn!(
                            bridge = id.as_str(),
                            scan = scan.as_deref().unwrap_or("-"),
                            "a scan report's window ended in the future; it ends now"
                        );
                    }
                    Ok(Ok(receipt.response))
                })
                .await;
            gate(result).map(|r| (r, size)).map_err(|e| sized(e, size))
        }
        .await,
    )
}

/// `POST /v1/outcomes` (SPEC §8.4). No action or request can be waiting yet (requests come in
/// M2-bridges, actions in M4), so every outcome is for an unknown key.
pub async fn outcomes(State(ingest): State<Ingest>, request: Request) -> Response {
    answer(
        async {
            let push = ingest.push(request).await?;
            let size = push.bytes.len();
            let parsed: OutcomesPush =
                from_slice(&push.bytes).map_err(|e| sized(ApiError::body(&e), size))?;
            let id = push.caller;
            let result = ingest
                .store(push.deadline, move |s| {
                    Ok(if s.has_hello(&id)? {
                        Ok(())
                    } else {
                        Err(HelloRequired)
                    })
                })
                .await;
            gate(result).map_err(|e| sized(e, size))?;
            let rejected = (0u32..)
                .zip(parsed.outcomes.iter())
                .map(|(index, item)| {
                    Rejection::of(index, item).unwrap_or_else(|| Rejection {
                        index,
                        id: None,
                        error: ErrorDetail::new(
                            ErrorCode::NotFound,
                            "no action or request is waiting for this outcome",
                        ),
                    })
                })
                .collect();
            Ok((
                PushResponse {
                    accepted: 0,
                    rejected,
                },
                size,
            ))
        }
        .await,
    )
}

/// `POST /v1/status` (SPEC §8.5): 204.
pub async fn status(State(ingest): State<Ingest>, request: Request) -> Response {
    let result: Result<usize, Stop> = async {
        let push = ingest.push(request).await?;
        let size = push.bytes.len();
        let parsed: StatusPush =
            from_slice(&push.bytes).map_err(|e| sized(ApiError::body(&e), size))?;
        let id = push.caller;
        let board = ingest.status.clone();
        let clock = ingest.clock.clone();
        let result = ingest
            .store(push.deadline, move |s| {
                if !s.has_hello(&id)? {
                    return Ok(Err(HelloRequired));
                }
                board.set(
                    &id,
                    BridgeStatus {
                        state: parsed.state,
                        message: parsed.message,
                        until: parsed.until,
                        at: clock.now(),
                    },
                );
                Ok(Ok(()))
            })
            .await;
        gate(result).map(|()| size).map_err(|e| sized(e, size))
    }
    .await;
    match result {
        Ok(size) => with_size(StatusCode::NO_CONTENT.into_response(), Some(size)),
        Err(stop) => with_size(stop.error.into_response(), stop.body),
    }
}

/// `GET /v1/coverage` (SPEC §8.6), for the scopes of the current hello.
pub async fn coverage(State(ingest): State<Ingest>, request: Request) -> Response {
    let context = ingest.context(&request);
    drop(request);
    answer(
        async {
            let (id, deadline, _) = context?;
            let result = ingest
                .store(deadline, move |s| {
                    if !s.has_hello(&id)? {
                        return Ok(Err(HelloRequired));
                    }
                    Ok(Ok(s.coverage_response(&id)?))
                })
                .await;
            Ok((gate(result)?, 0))
        }
        .await,
    )
}

fn sized(error: ApiError, size: usize) -> Stop {
    Stop {
        error,
        body: Some(size),
    }
}
