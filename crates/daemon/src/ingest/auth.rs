//! Who is pushing (SPEC §4), decided before anything reads the body: the bearer token, resolved
//! through the registry's map, which never waits. Also the one log line per request.

use std::time::Duration;

use armageddon_proto::BridgeId;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::time::Instant;

use super::Ingest;
use super::error::ApiError;

/// The bridge a request comes from, once its token is resolved.
#[derive(Clone, Debug)]
pub struct Caller(pub BridgeId);

/// How many bytes the body came to after decompression, for the log line.
#[derive(Clone, Copy, Debug)]
pub struct BodySize(pub usize);

/// Refuses a request without a known token (401), and a disabled bridge's (503, Retry-After
/// 60). A bridge being removed is already out of the token map, so it gets 401.
pub async fn authenticate(
    State(ingest): State<Ingest>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(id) = bearer(request.headers()).and_then(|token| ingest.registry.resolve(token))
    else {
        return ApiError::unauthorized().into_response();
    };
    match ingest.registry.get(&id) {
        None => return ApiError::unauthorized().into_response(),
        Some(bridge) if !bridge.registration.enabled => {
            let mut response = ApiError::disabled().into_response();
            response.extensions_mut().insert(Caller(id));
            return response;
        }
        Some(_) => {}
    }
    request.extensions_mut().insert(Caller(id.clone()));
    let mut response = next.run(request).await;
    response.extensions_mut().insert(Caller(id));
    response
}

/// The token of `Authorization: Bearer <token>`; the scheme's case doesn't matter.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.trim().split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|t| !t.is_empty())
}

/// One line per request: method, path, status, bridge and duration, and the body's size after
/// decompression. Never a header, a query or a body.
///
/// The path is logged as it came: the log's writer masks any token in it (`crate::log`).
pub async fn log_request(request: Request, next: Next) -> Response {
    let arrived = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let bridge = response
        .extensions()
        .get::<Caller>()
        .map(|c| c.0.as_str().to_owned());
    let body = response.extensions().get::<BodySize>().map(|b| b.0);
    let ms = duration_ms(arrived.elapsed());
    let status = response.status().as_u16();
    tracing::info!(
        %method,
        path,
        status,
        bridge = bridge.as_deref().unwrap_or("-"),
        ms,
        body_bytes = body.unwrap_or(0),
        "request"
    );
    response
}

fn duration_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}
