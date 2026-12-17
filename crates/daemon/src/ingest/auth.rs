//! Who is pushing (SPEC §4), decided before anything reads the body: the bearer token, resolved
//! through the registry's map, which never waits. Also the one log line per request.

use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::time::Instant;

use super::Ingest;
use super::error::ApiError;

pub(super) use crate::registry::Caller;
use crate::registry::Retired;

impl Caller {
    pub(super) fn publish<T>(&self, f: impl FnOnce() -> T) -> Result<T, ApiError> {
        self.current(f).map_err(|why| match why {
            Retired::Revoked => ApiError::unauthorized(),
            Retired::Disabled => ApiError::disabled(),
            Retired::Moved => {
                ApiError::unavailable("the bridge's address changed; send a new hello")
            }
        })
    }

    pub(super) fn check(&self) -> Result<(), ApiError> {
        self.publish(|| ())
    }
}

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
    let Some(caller) =
        bearer(request.headers()).and_then(|token| ingest.registry.authenticate(token))
    else {
        return ApiError::unauthorized().into_response();
    };
    let mut response = match caller.check() {
        Err(e) => e.into_response(),
        Ok(()) => {
            request.extensions_mut().insert(caller.clone());
            next.run(request).await
        }
    };
    response.extensions_mut().insert(caller);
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
/// The path is logged percent-decoded and without control characters ([`shown_path`]), so
/// the log's writer sees a token in it whole and masks it (`crate::log`): as it came, a `%2D`
/// or a `%E2%80%8B` inside the token would end the mask there, and so would the `\0` or `\n`
/// a decoded `%00` or `%0A` becomes in a field, and let the rest through.
pub async fn log_request(request: Request, next: Next) -> Response {
    let arrived = Instant::now();
    let method = request.method().clone();
    let path = shown_path(request.uri().path());
    let response = next.run(request).await;
    let bridge = response
        .extensions()
        .get::<Caller>()
        .map(|c| c.id.as_str().to_owned());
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

/// A request's path percent-decoded, invalid UTF-8 as U+FFFD. A `%` not followed by two hex
/// digits stays as it is.
pub fn decoded_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&b) = bytes.get(at) {
        let hex = |i: usize| bytes.get(i).and_then(|&h| (h as char).to_digit(16));
        match (b, hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push(u8::try_from(high * 16 + low).unwrap_or(b'?'));
                at += 3;
            }
            _ => {
                out.push(b);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A path as the daemon shows it: [`decoded_path`], without every character a status message's
/// cleaning escapes, line breaks and tabs too. A path has no business holding one.
pub fn shown_path(path: &str) -> String {
    decoded_path(path)
        .chars()
        .filter(|&c| !armageddon_proto::text::is_escaped(c))
        .collect()
}

/// What a `not_found` says back of a path: [`shown_path`], every token masked. Only its sender
/// reads it, but it costs nothing.
pub fn echoed_path(path: &str) -> String {
    armageddon_core::token::mask_all(&shown_path(path)).into_owned()
}

fn duration_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}
