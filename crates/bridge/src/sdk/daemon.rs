//! The bridge's calls to the daemon (SPEC §8), each answer sorted into what to do next.

use std::time::Duration;

use armageddon_proto::error::{ErrorBody, from_slice};
use armageddon_proto::limits::{CONNECT_TIMEOUT, DAEMON_ANSWER_TIMEOUT};
use armageddon_proto::{ErrorCode, ErrorDetail, LoopbackUrl, ProtocolVersion};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER};

use super::env::Token;

/// The most of an answer the bridge reads: a push's answer lists at most 500 rejections.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// How long an idle connection is kept: less than the 10 s after which the daemon closes one, so
/// a push never races that close.
const POOL_IDLE: Duration = Duration::from_secs(5);
/// The longest `Retry-After` honoured.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);

/// What an answer means for the call.
#[derive(Debug)]
pub(crate) enum Answer {
    /// `2xx`: done. The body, or `None` when it was cut short or over 1 MiB.
    Done(Option<Vec<u8>>),
    /// `401`: the token was refused. Stop, and try again every 60 s (SPEC §17.1).
    Unauthorized,
    /// `409 hello_required`: hello first, then the same call again.
    HelloRequired,
    /// A `4xx` whose §16 body says trying again won't help: the call is dropped.
    Refused { status: u16, error: ErrorDetail },
    /// Anything else: a network error, a timeout, a `5xx`, a `429`, or a `4xx` without a §16
    /// body (some other server on that port must never make the bridge drop what it holds).
    Retry {
        why: String,
        after: Option<Duration>,
    },
}

#[derive(Debug)]
pub(crate) struct Daemon {
    http: reqwest::Client,
    base: LoopbackUrl,
    authorization: HeaderValue,
    protocol: HeaderValue,
}

impl Daemon {
    pub(crate) fn new(base: LoopbackUrl, token: &Token) -> Result<Self, String> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
            .map_err(|_| "the token can't be sent as a header".to_owned())?;
        authorization.set_sensitive(true);
        let protocol = HeaderValue::from_str(&ProtocolVersion::CURRENT.to_string())
            .map_err(|e| e.to_string())?;
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(DAEMON_ANSWER_TIMEOUT)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            .pool_idle_timeout(POOL_IDLE)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            base,
            authorization,
            protocol,
        })
    }

    /// `POST path` with a JSON body.
    pub(crate) async fn post(&self, path: &str, body: Vec<u8>) -> Answer {
        let request = self
            .http
            .post(self.base.endpoint(path))
            .header(AUTHORIZATION, self.authorization.clone())
            .header(crate::PROTOCOL_HEADER, self.protocol.clone())
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        self.send(request).await
    }

    /// `GET path` (SPEC §8.6), its answer sorted as a push's is.
    pub(crate) async fn get(&self, path: &str) -> Answer {
        let request = self
            .http
            .get(self.base.endpoint(path))
            .header(AUTHORIZATION, self.authorization.clone())
            .header(crate::PROTOCOL_HEADER, self.protocol.clone());
        self.send(request).await
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Answer {
        let mut response = match request.send().await {
            Ok(response) => response,
            Err(e) => {
                return Answer::Retry {
                    why: describe(&self.base, e),
                    after: None,
                };
            }
        };
        let status = response.status().as_u16();
        let after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|seconds| Duration::from_secs(seconds).min(MAX_RETRY_AFTER));
        let mut body = Vec::new();
        let mut complete = true;
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_ANSWER_BYTES => {
                    body.extend_from_slice(&chunk);
                }
                Ok(Some(_)) | Err(_) => {
                    complete = false;
                    break;
                }
                Ok(None) => break,
            }
        }
        if (200..300).contains(&status) {
            return Answer::Done(complete.then_some(body));
        }
        if status == 401 {
            return Answer::Unauthorized;
        }
        classify(status, complete.then_some(body.as_slice()), after)
    }
}

/// What a failed answer means, by its §16 body's code and that code's retry default.
fn classify(status: u16, body: Option<&[u8]>, after: Option<Duration>) -> Answer {
    let error = body
        .and_then(|b| from_slice::<ErrorBody>(b).ok())
        .map(|b| b.error);
    let Some(error) = error else {
        return Answer::Retry {
            why: format!("the daemon answered {status} without an error body"),
            after,
        };
    };
    if error.code == ErrorCode::HelloRequired {
        return Answer::HelloRequired;
    }
    if (400..500).contains(&status) && !error.is_retryable(Some(status)) {
        return Answer::Refused { status, error };
    }
    Answer::Retry {
        why: format!("the daemon answered {status} ({error})"),
        after,
    }
}

/// A network error in words, naming the daemon's URL (loopback, with no query) and nothing
/// secret: the token is a header, which reqwest never prints.
fn describe(base: &LoopbackUrl, error: reqwest::Error) -> String {
    if error.is_timeout() {
        format!("the daemon at {base} didn't answer in time")
    } else if error.is_connect() {
        format!("the daemon at {base} can't be reached")
    } else {
        format!(
            "the call to the daemon at {base} failed: {}",
            error.without_url()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(status: u16, body: &str) -> String {
        match classify(status, Some(body.as_bytes()), None) {
            Answer::Done(_) => "done",
            Answer::Unauthorized => "unauthorized",
            Answer::HelloRequired => "hello",
            Answer::Refused { .. } => "refused",
            Answer::Retry { .. } => "retry",
        }
        .to_owned()
    }

    fn error(code: &str) -> String {
        format!(r#"{{"error":{{"code":"{code}","message":"m"}}}}"#)
    }

    #[test]
    fn an_answer_is_sorted_by_its_code_and_never_dropped_without_one() {
        assert_eq!(kind(409, &error("hello_required")), "hello");
        assert_eq!(kind(409, &error("conflict")), "refused");
        assert_eq!(kind(413, &error("too_large")), "refused");
        assert_eq!(kind(429, &error("rate_limited")), "retry");
        assert_eq!(kind(503, &error("unavailable")), "retry");
        assert_eq!(kind(500, &error("internal")), "retry");
        // An unknown code goes by its status.
        assert_eq!(kind(418, &error("teapot")), "refused");
        assert_eq!(kind(429, &error("slow_down_new")), "retry");
        assert_eq!(kind(502, &error("bad_gateway_new")), "retry");
        // `retryable` overrides the code's default.
        assert_eq!(
            kind(
                422,
                r#"{"error":{"code":"invalid_field","message":"m","retryable":true}}"#
            ),
            "retry"
        );
        // A 4xx from something that isn't the daemon.
        assert_eq!(kind(404, "<html>Not Found</html>"), "retry");
        assert_eq!(kind(400, ""), "retry");
        assert_eq!(kind(422, r#"{"detail":"FastAPI"}"#), "retry");
    }
}
