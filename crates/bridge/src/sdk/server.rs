//! The bridge's server (SPEC §9): loopback only, every call checked against the token before
//! anything else, bodies within 1 MiB (§18), and every error a §16 body.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use armageddon_proto::actions::{ActionReply, ActionRequest};
use armageddon_proto::check::CheckRequest;
use armageddon_proto::error::from_slice;
use armageddon_proto::limits::MAX_CALL_BODY_BYTES;
use armageddon_proto::requests::{RequestCall, RequestReply};
use armageddon_proto::vocab::StandardRequestKind;
use armageddon_proto::{
    ErrorBody, ErrorCode, ErrorDetail, Health, Problem, RequestId, SettingsPut, SettingsPutReply,
};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::StatusCode;
use axum::http::header::AUTHORIZATION;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde::Serialize;

use super::actions;
use super::auth::TokenCheck;
use super::bridge::{CheckOutcome, Ctx};
use super::guard::{Panicked, caught, guarded};
use super::keys::Accept;
use super::requests;
use super::settings::{PutError, Settings};
use super::shared::Shared;

/// The bridge's hooks the server calls, without its type.
pub(crate) trait Hooks: Send + Sync + 'static {
    fn validate(&self, settings: &Settings) -> Vec<armageddon_proto::Problem>;
    fn restart_required(&self, old: &Settings, new: &Settings) -> bool;
    fn check_payload(&self, action: &ActionRequest) -> Vec<armageddon_proto::Problem>;
    fn check_params(&self, call: &RequestCall) -> Vec<armageddon_proto::Problem>;
    fn check_preconditions(
        &self,
        req: CheckRequest,
        ctx: Ctx,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + '_>>;
}

impl<B: super::Bridge> Hooks for B {
    fn validate(&self, settings: &Settings) -> Vec<armageddon_proto::Problem> {
        super::Bridge::validate(self, settings)
    }

    fn restart_required(&self, old: &Settings, new: &Settings) -> bool {
        super::Bridge::restart_required(self, old, new)
    }

    fn check_payload(&self, action: &ActionRequest) -> Vec<armageddon_proto::Problem> {
        super::Bridge::check_payload(self, action)
    }

    fn check_params(&self, call: &RequestCall) -> Vec<armageddon_proto::Problem> {
        super::Bridge::check_params(self, call)
    }

    fn check_preconditions(
        &self,
        req: CheckRequest,
        ctx: Ctx,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + '_>> {
        Box::pin(async move { super::Bridge::check_preconditions(self, &req, &ctx).await })
    }
}

struct App {
    shared: Arc<Shared>,
    hooks: Arc<dyn Hooks>,
    token: TokenCheck,
    /// The double-execute fault's runs of each `test.echo` key.
    echoes: std::sync::Mutex<std::collections::HashMap<armageddon_proto::IdempotencyKey, u32>>,
}

pub(crate) fn router(shared: Arc<Shared>, hooks: Arc<dyn Hooks>, token: TokenCheck) -> Router {
    let app = Arc::new(App {
        shared,
        hooks,
        token,
        echoes: std::sync::Mutex::default(),
    });
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/settings", get(settings_get).put(settings_put))
        .route("/v1/actions", post(action_post))
        .route("/v1/actions/{key}", get(action_get))
        .route("/v1/requests", post(request_post))
        .route("/v1/requests/{request_id}", delete(request_delete))
        .route("/v1/check", post(check_post))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_CALL_BODY_BYTES))
        .layer(middleware::from_fn_with_state(app.clone(), authorize))
        .with_state(app)
}

pub(crate) fn error(status: StatusCode, code: ErrorCode, message: impl Into<String>) -> Response {
    detail(status, ErrorDetail::new(code, message))
}

fn detail(status: StatusCode, detail: ErrorDetail) -> Response {
    json(status, &ErrorBody::from(detail))
}

fn json(status: StatusCode, body: &impl Serialize) -> Response {
    match serde_json::to_vec(body) {
        Ok(bytes) => (
            status,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Every call, before anything else: the token, or `401`.
async fn authorize(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let header = request.headers().get(AUTHORIZATION).map(|v| v.as_bytes());
    if !app.token.accepts_header(header) {
        return error(
            StatusCode::UNAUTHORIZED,
            ErrorCode::Unauthorized,
            "a call needs this bridge's token",
        );
    }
    next.run(request).await
}

/// The body, or the answer to a body that can't be read: `413` over 1 MiB.
fn body(body: Result<Bytes, BytesRejection>) -> Result<Bytes, Response> {
    body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            error(
                StatusCode::PAYLOAD_TOO_LARGE,
                ErrorCode::TooLarge,
                format!("a body is at most {MAX_CALL_BODY_BYTES} bytes"),
            )
        } else {
            error(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidJson,
                "the body can't be read",
            )
        }
    })
}

async fn health(State(app): State<Arc<App>>) -> Response {
    let status = app.shared.effective_status();
    json(
        StatusCode::OK,
        &Health {
            state: status.state,
            message: status.message,
            version: Some(app.shared.described.info.version.clone()),
        },
    )
}

async fn settings_get(State(app): State<Arc<App>>) -> Response {
    let shared = app.shared.clone();
    let read = move || {
        let mut got = shared.settings.get()?;
        if shared.described.faults.leak_secret {
            for (name, secret) in &shared.settings.current()?.secrets {
                if let Ok(name) = armageddon_proto::ids::Name::try_from(name.as_str()) {
                    got.values
                        .insert(name, serde_json::Value::from(secret.expose()));
                }
            }
        }
        Ok::<_, std::io::Error>(got)
    };
    match tokio::task::spawn_blocking(read).await {
        Ok(Ok(settings)) => json(StatusCode::OK, &settings),
        Ok(Err(e)) => {
            app.shared
                .log
                .error(format!("the settings can't be read: {e}"));
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "the settings can't be read",
            )
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "the settings can't be read",
        ),
    }
}

async fn settings_put(
    State(app): State<Arc<App>>,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let bytes = match body(bytes) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    // The error names the field at fault, never its value's text beyond what serde quotes: it
    // goes back to the daemon, which sent it, and is never logged.
    let put: SettingsPut = match from_slice(&bytes) {
        Ok(put) => put,
        Err(e) => return detail(StatusCode::BAD_REQUEST, e.to_detail()),
    };
    let shared = app.shared.clone();
    let hooks = app.hooks.clone();
    let stored = tokio::task::spawn_blocking(move || {
        // A `validate` that panics stores nothing: one problem stands in for its answer.
        let mut panicked = false;
        let stored = shared.settings.put(put, |settings| {
            caught(|| hooks.validate(settings)).unwrap_or_else(|Panicked| {
                panicked = true;
                vec![Problem::new("", "validate panicked")]
            })
        });
        if panicked {
            shared
                .log
                .error("settings: validate panicked; the settings are refused");
            return Err(None);
        }
        // Stored: a `restart_required` that panics asks for the restart, the safe side.
        stored.map_err(Some).map(|(old, new)| {
            let restart_required =
                caught(|| hooks.restart_required(&old, &new)).unwrap_or_else(|Panicked| {
                    shared.log.error(
                        "settings: restart_required panicked; the settings are stored and a \
                         restart is asked for",
                    );
                    true
                });
            (new.revision().clone(), restart_required)
        })
    })
    .await;
    let stored = match stored {
        Ok(Err(None)) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "the bridge failed while checking these settings",
            );
        }
        Ok(Ok(stored)) => Ok(Ok(stored)),
        Ok(Err(Some(e))) => Ok(Err(e)),
        Err(e) => Err(e),
    };
    match stored {
        Ok(Ok((revision, restart_required))) => {
            app.shared.request_configure();
            json(
                StatusCode::OK,
                &SettingsPutReply {
                    revision,
                    restart_required,
                },
            )
        }
        Ok(Err(PutError::Conflict { current })) => error(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            format!("the settings are at revision {current}"),
        ),
        Ok(Err(PutError::Invalid(problems))) => detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorDetail::new(
                ErrorCode::InvalidSettings,
                format!(
                    "{} problem{}",
                    problems.len(),
                    if problems.len() == 1 { "" } else { "s" }
                ),
            )
            .with_problems(problems),
        ),
        Ok(Err(PutError::Io(e))) => {
            app.shared
                .log
                .error(format!("the settings can't be saved: {e}"));
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "the settings can't be saved",
            )
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "the settings can't be saved",
        ),
    }
}

/// `POST /v1/actions` (SPEC §9.4).
async fn action_post(
    State(app): State<Arc<App>>,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let bytes = match body(bytes) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let action: ActionRequest = match from_slice(&bytes) {
        Ok(action) => action,
        Err(e) => return detail(StatusCode::BAD_REQUEST, e.to_detail()),
    };
    let hash = match action.payload_hash() {
        Ok(hash) => hash.to_string(),
        Err(e) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::InvalidPayload,
                format!("the body can't be put in canonical form: {e}"),
            );
        }
    };
    let now = app.shared.clock.now();
    let Ok(refusal) = actions::check(&app.shared, app.hooks.as_ref(), &action, now) else {
        app.shared.log.error(format!(
            "actions: check_payload panicked on {}; the action is refused",
            action.idempotency_key
        ));
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "the bridge failed while checking this action",
        );
    };
    let keys = app.shared.keys.clone();
    let echo = (action.kind == armageddon_proto::vocab::StandardActionKind::TestEcho)
        .then(|| action.idempotency_key.clone());
    let accepted =
        tokio::task::spawn_blocking(move || keys.accept(action, hash, refusal, now)).await;
    match accepted {
        Ok(Ok(Accept::Taken)) => json(StatusCode::ACCEPTED, &ActionReply::Accepted),
        Ok(Ok(Accept::Seen(_))) if app.shared.described.faults.double_execute && echo.is_some() => {
            match echo {
                Some(key) => echo_again(&app, key).await,
                None => error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    "no key",
                ),
            }
        }
        Ok(Ok(Accept::Seen(reply))) => json(StatusCode::OK, &reply),
        Ok(Ok(Accept::Refused(outcome))) => detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            outcome
                .error
                .unwrap_or_else(|| ErrorDetail::new(ErrorCode::InvalidPayload, "refused")),
        ),
        Ok(Ok(Accept::Conflict)) => error(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "this key was seen with a different kind, payload or preconditions",
        ),
        Ok(Err(e)) => {
            app.shared
                .log
                .error(format!("actions: an action can't be recorded: {e}"));
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "the action can't be recorded",
            )
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "the action can't be recorded",
        ),
    }
}

/// The double-execute fault: a `test.echo` whose key came again runs again, `echo-<n>` for its
/// n-th run, and is answered as a new action.
async fn echo_again(app: &App, key: armageddon_proto::IdempotencyKey) -> Response {
    let runs = {
        let mut runs = app
            .echoes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = runs.entry(key.clone()).or_insert(1);
        *n += 1;
        *n
    };
    let mut outcome = super::keys::outcome(
        &key,
        armageddon_proto::ActionStatus::Succeeded,
        app.shared.clock.now(),
        None,
    );
    outcome.receipt = armageddon_proto::OpaqueId::try_from(format!("echo-{runs}"))
        .ok()
        .map(|id| armageddon_proto::Receipt {
            external_id: Some(id),
            ..armageddon_proto::Receipt::default()
        });
    let body = serde_json::to_vec(&armageddon_proto::Outcome::Action(outcome));
    if let Ok(body) = body {
        let item = super::outbox::NewItem {
            kind: super::outbox::Kind::Outcome,
            scan: None,
            body,
        };
        if let Err(e) = app.shared.push(vec![item]).await {
            app.shared
                .log
                .warn(format!("actions: an echo's outcome: {e}"));
        }
    }
    json(StatusCode::ACCEPTED, &ActionReply::Accepted)
}

/// `GET /v1/actions/{idempotency_key}` (SPEC §9.5).
async fn action_get(State(app): State<Arc<App>>, Path(key): Path<String>) -> Response {
    let keys = app.shared.keys.clone();
    let reply = tokio::task::spawn_blocking(move || {
        armageddon_proto::IdempotencyKey::try_from(key.as_str())
            .ok()
            .and_then(|key| keys.get(&key))
    })
    .await
    .ok()
    .flatten();
    match reply {
        Some(reply) => json(StatusCode::OK, &reply),
        None => error(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "this key was never received",
        ),
    }
}

async fn request_post(
    State(app): State<Arc<App>>,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let bytes = match body(bytes) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let call: RequestCall = match from_slice(&bytes) {
        Ok(call) => call,
        Err(e) => return detail(StatusCode::BAD_REQUEST, e.to_detail()),
    };
    let now = app.shared.clock.now();
    let Ok(refusal) = requests::check(&app.shared, app.hooks.as_ref(), &call, now) else {
        app.shared.log.error(format!(
            "requests: check_params panicked on {}; the request is refused",
            call.request_id
        ));
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "the bridge failed while checking this request",
        );
    };
    let store = app.shared.requests.clone();
    let most = app.shared.described.max_in_flight;
    let busy = if call.kind == StandardRequestKind::History {
        "a past window is being scanned: ask again once it is done".to_owned()
    } else {
        format!("{most} requests are running: ask again shortly")
    };
    let accepted =
        tokio::task::spawn_blocking(move || store.accept(call, refusal, most, now)).await;
    match accepted {
        Ok(Ok(requests::Accept::Taken)) => json(StatusCode::ACCEPTED, &RequestReply::Accepted),
        Ok(Ok(requests::Accept::Seen(reply))) => json(StatusCode::OK, &reply),
        Ok(Ok(requests::Accept::Refused(refusal))) => {
            detail(StatusCode::UNPROCESSABLE_ENTITY, refusal)
        }
        Ok(Ok(requests::Accept::Busy)) => {
            let mut response = error(StatusCode::TOO_MANY_REQUESTS, ErrorCode::RateLimited, busy);
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from(requests::RETRY_AFTER.as_secs()),
            );
            response
        }
        Ok(Err(e)) => {
            app.shared
                .log
                .error(format!("requests: a request can't be recorded: {e}"));
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "the request can't be recorded",
            )
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "the request can't be recorded",
        ),
    }
}

/// `DELETE /v1/requests/{request_id}` (SPEC §9.8).
async fn request_delete(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let store = app.shared.requests.clone();
    let now = app.shared.clock.now();
    let cancelled = tokio::task::spawn_blocking(move || {
        RequestId::try_from(id.as_str()).map_or(Ok(false), |id| store.cancel(&id, now))
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::other(e)));
    match cancelled {
        Ok(true) => {
            app.shared.wake.notify_one();
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => error(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "this request was never received",
        ),
        Err(e) => {
            app.shared
                .log
                .error(format!("requests: a request can't be cancelled: {e}"));
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "the request can't be cancelled",
            )
        }
    }
}

async fn check_post(State(app): State<Arc<App>>, bytes: Result<Bytes, BytesRejection>) -> Response {
    let bytes = match body(bytes) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let req: CheckRequest = match from_slice(&bytes) {
        Ok(req) => req,
        Err(e) => return detail(StatusCode::BAD_REQUEST, e.to_detail()),
    };
    let ctx = Ctx::new(app.shared.clone());
    match guarded(app.hooks.check_preconditions(req, ctx)).await {
        Ok(CheckOutcome::Reply(reply)) => json(StatusCode::OK, &reply),
        Ok(CheckOutcome::Error {
            code,
            message,
            retry_after_seconds,
        }) => {
            let status = match code {
                ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::UpstreamError => StatusCode::BAD_GATEWAY,
                ErrorCode::NotFound => StatusCode::NOT_FOUND,
                ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
                ErrorCode::Conflict => StatusCode::CONFLICT,
                ErrorCode::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
                ErrorCode::InvalidJson | ErrorCode::InvalidField => StatusCode::BAD_REQUEST,
                ErrorCode::InvalidPayload
                | ErrorCode::InvalidParams
                | ErrorCode::InvalidSettings
                | ErrorCode::InvalidHello
                | ErrorCode::UnsupportedPrecondition
                | ErrorCode::PreconditionFailed
                | ErrorCode::UnknownKind
                | ErrorCode::Expired => StatusCode::UNPROCESSABLE_ENTITY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            let mut response = error(status, code, message);
            if let Some(secs) = retry_after_seconds {
                response
                    .headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, secs.into());
            }
            response
        }
        Err(Panicked) => {
            app.shared.log.error("check: check_preconditions panicked");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "the bridge failed while checking preconditions",
            )
        }
    }
}

async fn not_found() -> Response {
    error(
        StatusCode::NOT_FOUND,
        ErrorCode::NotFound,
        "no such endpoint",
    )
}

async fn method_not_allowed() -> Response {
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorCode::NotFound,
        "this endpoint doesn't take that method",
    )
}
