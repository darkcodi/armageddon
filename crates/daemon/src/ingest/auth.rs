//! Who is pushing (SPEC §4), decided before anything reads the body: the bearer token, resolved
//! through the registry's map, which never waits. Also the one log line per request.

use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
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

/// The longest request path kept in a log line, in characters.
const MAX_LOG_PATH_CHARS: usize = 128;

/// One line per request: method, path, status, bridge and duration, and the body's size after
/// decompression. Never a header, a query or a body.
///
/// The path is logged percent-decoded and without control characters ([`shown_path`]), with
/// tokens masked before truncating to [`MAX_LOG_PATH_CHARS`] so a token straddling the cut is
/// redacted whole and an attacker cannot flood the log with oversized paths. Unauthenticated
/// 401s log at `DEBUG` to avoid flooding `INFO` logs.
pub async fn log_request(request: Request, next: Next) -> Response {
    let arrived = Instant::now();
    let method = request.method().clone();
    let path = logged_path(request.uri().path());
    let response = next.run(request).await;
    let bridge = response
        .extensions()
        .get::<Caller>()
        .map(|c| c.id.as_str().to_owned());
    let body = response.extensions().get::<BodySize>().map(|b| b.0);
    let ms = duration_ms(arrived.elapsed());
    let status = response.status().as_u16();
    if status == StatusCode::UNAUTHORIZED.as_u16() && bridge.is_none() {
        tracing::debug!(
            %method,
            path,
            status,
            bridge = "-",
            ms,
            body_bytes = body.unwrap_or(0),
            "request"
        );
    } else {
        tracing::info!(
            %method,
            path,
            status,
            bridge = bridge.as_deref().unwrap_or("-"),
            ms,
            body_bytes = body.unwrap_or(0),
            "request"
        );
    }
    response
}

/// A path ready for the log: decoded and cleaned ([`shown_path`]), tokens masked before
/// bounding to [`MAX_LOG_PATH_CHARS`] characters so a token straddling the cut never leaks a
/// partial prefix.
pub(crate) fn logged_path(path: &str) -> String {
    let shown = shown_path(path);
    let masked = armageddon_core::token::mask_all(&shown);
    truncate_chars(&masked, MAX_LOG_PATH_CHARS)
}

fn truncate_chars(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_none() {
        return head;
    }
    let keep = max.saturating_sub(3);
    let mut out: String = head.chars().take(keep).collect();
    out.push_str("...");
    out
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use armageddon_core::token::Token;
    use axum::Router;
    use axum::body::Body;
    use axum::middleware::from_fn;
    use axum::routing::get;
    use tower::ServiceExt as _;

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn logged_path_masks_before_truncating_to_128_chars() {
        let token = Token::generate().unwrap();
        let secret = token.expose();
        let body = secret.strip_prefix("armb_").unwrap();
        // Raw token starts at char 110 and straddles char 128 (ends at 158); after masking
        // (`armb_[redacted]`, 15 chars) the whole marker fits before char 125 while `/tail`
        // pushes the masked path past 128 chars so truncation still engages.
        let path = format!("/v1/{}/{}/tail_padding", "a".repeat(105), secret);
        let logged = logged_path(&path);
        assert!(logged.chars().count() <= MAX_LOG_PATH_CHARS, "{logged}");
        assert!(logged.ends_with("..."), "{logged}");
        assert!(logged.contains("armb_[redacted]"), "{logged}");
        assert!(!logged.contains(body.get(..8).unwrap()), "{logged}");
    }

    #[tokio::test]
    async fn unauthenticated_401_logs_at_debug_not_info_and_truncates_path() {
        let app = || {
            Router::new()
                .route("/{*rest}", get(|| async { ApiError::unauthorized() }))
                .layer(from_fn(log_request))
        };
        let long_path = format!("/v1/{}", "x".repeat(300));
        let run = |level: tracing::Level| {
            let app = app();
            let path = long_path.clone();
            async move {
                let capture = Capture::default();
                let subscriber = tracing_subscriber::fmt()
                    .with_max_level(level)
                    .with_writer({
                        let capture = capture.clone();
                        move || capture.clone()
                    })
                    .with_ansi(false)
                    .finish();
                let guard = tracing::subscriber::set_default(subscriber);
                let resp = app
                    .oneshot(Request::get(&path).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                drop(guard);
                assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
                assert_eq!(resp.headers().get(header::CONNECTION).unwrap(), "close");
                String::from_utf8(capture.0.lock().unwrap().clone()).unwrap()
            }
        };

        let at_info = run(tracing::Level::INFO).await;
        assert!(
            !at_info.contains("request"),
            "401 should not log at INFO: {at_info}"
        );

        let at_debug = run(tracing::Level::DEBUG).await;
        assert!(at_debug.contains("DEBUG"), "{at_debug}");
        assert!(at_debug.contains("status=401"), "{at_debug}");
        assert!(at_debug.contains("...\""), "{at_debug}");
        assert!(!at_debug.contains(&"x".repeat(150)), "{at_debug}");
    }
}
