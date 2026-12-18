//! The bridge → daemon endpoints (SPEC §8). Each reads its body, then makes one store job that
//! checks the bridge has a hello and does the work. Everything a push changes is changed inside
//! that job, after its commit, so a push whose caller gave up at the deadline leaves exactly
//! what a push that answered leaves; only its answer differs.

use std::sync::Arc;

use armageddon_core::effects::Pushed;
use armageddon_core::store::{Recorded, Store, StoreError};
use armageddon_core::token::mask_all;
use armageddon_proto::error::from_slice;
use armageddon_proto::hello::DaemonInfo;
use armageddon_proto::local_api::bridges::{HelloRefused, MAX_REFUSED_PROBLEMS};
use armageddon_proto::{
    ErrorCode, ErrorDetail, EventsPush, Hello, HelloResponse, Outcome, OutcomesPush, PerItem,
    Problem, ProtocolVersion, PushResponse, Rejection, RequestId, ScansPush, StatusPush,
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
use crate::links::check_result;
use crate::pause::{self, PausePoint};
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
    caller: Caller,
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
        let at = self.clock.now();
        caller
            .publish(|| self.links.heard(&caller.id, at))
            .map_err(|e| sized(e, read.bytes.len()))?;
        Ok(Push {
            caller,
            deadline,
            bytes: read.bytes,
        })
    }

    fn context(&self, request: &Request) -> Result<(Caller, Instant, Instant), ApiError> {
        let caller = request
            .extensions()
            .get::<Caller>()
            .cloned()
            .ok_or_else(ApiError::unauthorized)?;
        // The handler starts as the headers are read: the layers before it don't wait.
        let arrived = Instant::now();
        let deadline = arrived + self.push_timeout;
        let body_deadline = (arrived + self.body_timeout).min(deadline);
        Ok((caller, deadline, body_deadline))
    }

    /// All non-hello work, including both outcomes jobs, requires a hello
    /// the current daemon can use. Check inside the same writer job.
    async fn after_hello<T, F>(
        &self,
        caller: &Caller,
        deadline: Instant,
        job: F,
    ) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, &Caller) -> Result<Result<T, ApiError>, StoreError> + Send + 'static,
    {
        let links = self.links.clone();
        self.store(caller, deadline, move |s, caller| {
            if links.needs_fresh_hello(&caller.id) || !s.has_hello(&caller.id)? {
                return Ok(Err(ApiError::hello_required()));
            }
            job(s, caller)
        })
        .await
    }

    /// Runs `job` on the store thread, giving up at `deadline` with 503. A job that has
    /// started still commits: the bridge sends again and gets duplicates.
    async fn store<T, F>(&self, caller: &Caller, deadline: Instant, job: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, &Caller) -> Result<Result<T, ApiError>, StoreError> + Send + 'static,
    {
        // Registration changes retire the caller on this same serial writer.
        // Once admitted the job can commit. A command can still exit
        // independently, so a hello checks its run again at publication.
        let caller = caller.clone();
        let work = self.store.call(move |s| {
            if let Err(e) = caller.check() {
                return Ok(Err(e));
            }
            job(s, &caller)
        });
        match tokio::time::timeout_at(deadline, work).await {
            Err(_) => Err(ApiError::unavailable(
                "the daemon didn't finish in time; send it again",
            )),
            Ok(Ok(value)) => value,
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

/// `POST /v1/hello` (SPEC §8.1).
pub async fn hello(State(ingest): State<Ingest>, request: Request) -> Response {
    let caller = request.extensions().get::<Caller>().cloned();
    let result = hello_inner(&ingest, request).await;
    if let (Err(stop), Some(caller)) = (&result, caller)
        && let Some(refusal) = refusal(&stop.error, ingest.clock.now())
        && let Err(e) = caller.publish(|| ingest.links.hello_refused(&caller.id, refusal))
    {
        return with_size(e.into_response(), stop.body);
    }
    answer(result)
}

/// What a refused hello leaves on the bridge's status: its problems, or a body that couldn't be
/// read as a hello as one problem, with its field as the path. A refusal of the token, or one
/// for time, says nothing of the hello, and leaves nothing. Tokens are masked: a problem can
/// quote what was sent.
fn refusal(error: &ApiError, at: jiff::Timestamp) -> Option<HelloRefused> {
    let detail = &error.detail;
    let masked = |p: &Problem| {
        Problem::new(
            mask_all(&p.path).into_owned(),
            mask_all(&p.message).into_owned(),
        )
    };
    let problems = match detail.code {
        ErrorCode::InvalidHello => detail
            .problems
            .iter()
            .take(MAX_REFUSED_PROBLEMS)
            .map(masked)
            .collect(),
        ErrorCode::InvalidJson | ErrorCode::TooLarge => vec![masked(&Problem::new(
            detail.field.clone().unwrap_or_default(),
            detail.message.clone(),
        ))],
        _ => return None,
    };
    Some(HelloRefused::new(at.into(), problems))
}

async fn hello_inner(ingest: &Ingest, request: Request) -> Result<(HelloResponse, usize), Stop> {
    // Capture the spawn before the body can be delayed.
    let process = request
        .extensions()
        .get::<Caller>()
        .and_then(|c| ingest.links.process(&c.id));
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
        .get(&push.caller.id)
        .map(|b| b.registration.mode)
        .ok_or_else(|| stop(ApiError::unauthorized()))?;

    // The schemas are compiled on a blocking thread: CPU work, and a dependency that could
    // panic on odd input must not take a worker down.
    // In the bridge's turn (`Links::check_turn`), which the blocking task holds until it ends.
    let command = matches!(mode, armageddon_core::store::Mode::Command(_));
    let checked = Arc::new(parsed);
    let checking = checked.clone();
    let links = ingest.links.clone();
    let caller = push.caller.id.clone();
    let daemon_port = Some(ingest.port);
    let checks = async move {
        let turn = links.check_turn(&caller).await;
        tokio::task::spawn_blocking(move || {
            let checked = hello::check_for_port(&checking, &mode, daemon_port);
            drop(turn);
            checked
        })
        .await
    };
    let schemas = match tokio::time::timeout_at(push.deadline, checks).await {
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
    let id = push.caller.id.clone();
    let board = ingest.status.clone();
    let clock = ingest.clock.clone();
    let links = ingest.links.clone();
    let executor = ingest.executor.clone();
    ingest
        .store(&push.caller, push.deadline, move |s, caller| {
            let now = clock.now();
            if command && !process.as_ref().is_some_and(|run| run.live()) {
                return Ok(Err(ApiError::unavailable("the bridge process changed")));
            }
            links.before_hello(&id, &checked);
            // Each scope's health kept again, a scope no longer declared ending its lapse:
            // carried in this job.
            executor.carry(s.set_hello(&id, &checked, now)?);
            if command && !process.as_ref().is_some_and(|run| run.live()) {
                links.hello_unpublished(&id);
                return Ok(Err(ApiError::unavailable("the bridge process changed")));
            }
            if let Err(e) = caller.publish(|| {
                board.set(
                    &id,
                    BridgeStatus {
                        state: checked.state,
                        message: checked.message.clone(),
                        until: None,
                        at: now,
                    },
                );
                links.publish_hello(&id, &checked, schemas, now, process);
            }) {
                links.hello_unpublished(&id);
                return Ok(Err(e));
            }
            board.changes().my_mrs(&id);
            // What waited for this hello goes now, carried in this job. A failure here doesn't
            // refuse the hello, which is stored: the next hello, or the next start, tries again.
            match s.bridge_hello(&id, now) {
                Ok(executed) => executor.carry(executed),
                Err(e) => tracing::error!(
                    bridge = id.as_str(),
                    error = %e,
                    "the executor's hello failed"
                ),
            }
            Ok(Ok(()))
        })
        .await
        .map_err(stop)?;
    Ok((
        HelloResponse {
            protocol: ProtocolVersion::CURRENT,
            daemon: DaemonInfo {
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            bridge_id: push.caller.id,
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
            let id = push.caller.id.clone();
            let clock = ingest.clock.clone();
            let changes = ingest.status.changes().clone();
            let executor = ingest.executor.clone();
            let result = ingest
                .after_hello(&push.caller, push.deadline, move |s, _| {
                    // What changed for workstreams and deferrals, carried in this job as the
                    // hello's and the outcomes' are: a watch that fires here returns a deferral.
                    let receipt = s.ingest_events_with_changes(&id, &parsed.events, clock.now())?;
                    executor.carry(receipt.executed);
                    // Even a duplicate refreshes the actor and severity
                    // (SPEC §10.2), and `fields` on a duplicate change event.
                    if receipt.through.is_some() || receipt.response.duplicates != 0 {
                        changes.recheck_reads();
                        changes.proposals();
                        if parsed.events.iter().any(|item| {
                            item.valid().is_some_and(|e| {
                                let kind = e.kind.as_str();
                                kind.starts_with("change.") || kind.starts_with("pipeline.")
                            })
                        }) {
                            changes.my_mrs(&id);
                        }
                    }
                    if let Some(seq) = receipt.through
                        && let Some(intake) =
                            changes.intake.get().and_then(std::sync::Weak::upgrade)
                    {
                        intake.stored(seq);
                    }
                    Ok(Ok(receipt.response))
                })
                .await;
            result.map(|r| (r, size)).map_err(|e| sized(e, size))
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
            let id = push.caller.id.clone();
            let clock = ingest.clock.clone();
            let changes = ingest.status.changes().clone();
            let executor = ingest.executor.clone();
            let result = ingest
                .after_hello(&push.caller, push.deadline, move |s, _| {
                    let mut receipt = s.ingest_scans(&id, &parsed.scans, clock.now())?;
                    // The lapses the reports opened or ended, carried in this job.
                    executor.carry(std::mem::take(&mut receipt.executed));
                    changes.scanned(&id, &receipt);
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
            result.map(|r| (r, size)).map_err(|e| sized(e, size))
        }
        .await,
    )
}

/// `POST /v1/outcomes` (SPEC §8.4). A request's outcome is checked against its kind's result
/// type or schema, on a blocking thread, then recorded in one store job: the first is stored,
/// the same one again is a duplicate, a different one is `conflict` (§13.3). An action's goes
/// to the executor's `outcome_pushed` in the same job, and its `Pushed` is that item's answer
/// (§8.4, and §12.5 for a second outcome): `Recorded` and `Duplicate` are accepted, `Conflict`
/// is rejected with `conflict`, `NotFound` with `not_found`, and `Invalid` with
/// `invalid_field` at its path.
pub async fn outcomes(State(ingest): State<Ingest>, request: Request) -> Response {
    answer(
        async {
            let push = ingest.push(request).await?;
            let size = push.bytes.len();
            let parsed: OutcomesPush =
                from_slice(&push.bytes).map_err(|e| sized(ApiError::body(&e), size))?;
            let id = push.caller.id.clone();

            // Each valid request outcome, and each action outcome, by its index in the batch.
            let mut requests = Vec::new();
            let mut actions = Vec::new();
            let mut rejected = Vec::new();
            for (index, item) in (0u32..).zip(parsed.outcomes) {
                if let Some(rejection) = Rejection::of(index, &item) {
                    rejected.push(rejection);
                    continue;
                }
                match item.valid() {
                    Some(Outcome::Request(outcome)) => match outcome.check().first() {
                        Some(problem) => rejected.push(Rejection {
                            index,
                            id: None,
                            error: ErrorDetail::new(ErrorCode::InvalidField, &problem.message)
                                .with_field(problem.path.clone()),
                        }),
                        None => requests.push((index, outcome.clone())),
                    },
                    Some(Outcome::Action(outcome)) => actions.push((index, outcome.clone())),
                    // `Rejection::of` has refused it.
                    None => {}
                }
            }

            let ids: Vec<RequestId> = requests.iter().map(|(_, o)| o.request_id.clone()).collect();
            let bridge = id.clone();
            let kinds = ingest
                .after_hello(&push.caller, push.deadline, move |s, _| {
                    let ids: Vec<&RequestId> = ids.iter().collect();
                    Ok(Ok(s.request_kinds(&bridge, &ids)?))
                })
                .await;
            let kinds = kinds.map_err(|e| sized(e, size))?;

            let schemas = ingest
                .links
                .known(&id)
                .map(|k| k.schemas.clone())
                .unwrap_or_default();
            // In the bridge's turn, held by the blocking task until its checks end: a push past
            // its deadline still frees the turn only when its work is done.
            let links = ingest.links.clone();
            let bridge = id.clone();
            let checking = async move {
                let turn = links.check_turn(&bridge).await;
                tokio::task::spawn_blocking(move || {
                    let checked = requests
                        .into_iter()
                        .map(|(index, outcome)| {
                            let check = kinds
                                .get(&outcome.request_id)
                                .map(|kind| check_result(kind, &outcome, &schemas));
                            (index, outcome, check)
                        })
                        .collect::<Vec<_>>();
                    drop(turn);
                    checked
                })
                .await
            };
            let checked = match tokio::time::timeout_at(push.deadline, checking).await {
                Ok(Ok(checked)) => checked,
                Ok(Err(_)) => {
                    return Err(sized(
                        ApiError::internal("a result couldn't be checked"),
                        size,
                    ));
                }
                Err(_) => {
                    return Err(sized(
                        ApiError::unavailable("the daemon didn't finish in time; send it again"),
                        size,
                    ));
                }
            };

            if !actions.is_empty() {
                pause::at(PausePoint::OutcomeReceived);
            }
            let clock = ingest.clock.clone();
            let bridge = id.clone();
            let executor = ingest.executor.clone();
            let changes = ingest.status.changes().clone();
            let (recorded, pushed) = ingest
                .after_hello(&push.caller, push.deadline, move |s, _| {
                    let now = clock.now();
                    let mut out = Vec::with_capacity(checked.len());
                    for (index, outcome, check) in checked {
                        let recorded = match check {
                            Some(check) => {
                                let (recorded, receipt) =
                                    s.record_outcome_with_changes(&bridge, &outcome, &check, now)?;
                                changes.requests(receipt);
                                recorded
                            }
                            None => Recorded::Unknown,
                        };
                        out.push((index, recorded));
                    }
                    // Each carried in this job: what core recorded is carried even if this
                    // push's deadline passes before the job ends.
                    let mut pushed = Vec::with_capacity(actions.len());
                    for (index, outcome) in actions {
                        let (answer, executed) = s.outcome_pushed(&bridge, outcome, now)?;
                        executor.carry(executed);
                        pushed.push((index, answer));
                    }
                    Ok(Ok((out, pushed)))
                })
                .await
                .map_err(|e| sized(e, size))?;

            let mut accepted = 0;
            for (index, recorded) in recorded {
                match recorded {
                    Recorded::Stored | Recorded::Duplicate => accepted += 1,
                    Recorded::Conflict => rejected.push(Rejection {
                        index,
                        id: None,
                        error: ErrorDetail::new(
                            ErrorCode::Conflict,
                            "a different outcome for this request is already stored; an \
                             outcome is final (SPEC §13.3)",
                        ),
                    }),
                    Recorded::Unknown => {
                        rejected.push(not_found(index, "no request is waiting for this outcome"));
                    }
                }
            }
            for (index, pushed) in pushed {
                match pushed {
                    Pushed::Recorded | Pushed::Duplicate => accepted += 1,
                    Pushed::Conflict => rejected.push(Rejection {
                        index,
                        id: None,
                        error: ErrorDetail::new(
                            ErrorCode::Conflict,
                            "a different outcome for this action is already recorded; only \
                             unknown may be followed, once, by succeeded or failed (SPEC §12.5)",
                        ),
                    }),
                    Pushed::NotFound => {
                        rejected.push(not_found(index, "no action of this bridge has this key"));
                    }
                    Pushed::Invalid { path, message } => rejected.push(Rejection {
                        index,
                        id: None,
                        error: ErrorDetail::new(ErrorCode::InvalidField, message).with_field(path),
                    }),
                }
            }
            rejected.sort_by_key(|r| r.index);
            Ok((PushResponse { accepted, rejected }, size))
        }
        .await,
    )
}

fn not_found(index: u32, message: &str) -> Rejection {
    Rejection {
        index,
        id: None,
        error: ErrorDetail::new(ErrorCode::NotFound, message),
    }
}

/// `POST /v1/status` (SPEC §8.5): 204.
pub async fn status(State(ingest): State<Ingest>, request: Request) -> Response {
    let result: Result<usize, Stop> = async {
        let push = ingest.push(request).await?;
        let size = push.bytes.len();
        let parsed: StatusPush =
            from_slice(&push.bytes).map_err(|e| sized(ApiError::body(&e), size))?;
        let id = push.caller.id.clone();
        let board = ingest.status.clone();
        let clock = ingest.clock.clone();
        let result = ingest
            .after_hello(&push.caller, push.deadline, move |_, caller| {
                let status = BridgeStatus {
                    state: parsed.state,
                    message: parsed.message,
                    until: parsed.until,
                    at: clock.now(),
                };
                Ok(caller.publish(|| board.set(&id, status)))
            })
            .await;
        result.map(|()| size).map_err(|e| sized(e, size))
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
            let (caller, deadline, _) = context?;
            let id = caller.id.clone();
            let result = ingest
                .after_hello(&caller, deadline, move |s, _| {
                    Ok(Ok(s.coverage_response(&id)?))
                })
                .await;
            Ok((result?, 0))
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
