//! The daemon's client for one bridge: the calls of SPEC §9, with the timeouts of §17.3, the
//! retries of §17.2 and the answer limits of §18.
//!
//! It knows the bridge only by its [`LoopbackUrl`] and token. It speaks HTTP/1 over plain TCP
//! to loopback and nothing else: no TLS, no proxy (the environment's `HTTP_PROXY` included), no
//! redirects. It doesn't log; [`send_action`](BridgeClient::send_action) and
//! [`send_request`](BridgeClient::send_request) return a trace of their calls for the caller to
//! log.

mod action;
mod body;
mod error;
mod request;

use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use armageddon_proto::error::{ErrorBody, from_slice};
use armageddon_proto::limits::MAX_CALL_BODY_BYTES;
use armageddon_proto::{
    ActionReply, ActionRequest, CheckRequest, CheckResponse, ErrorCode, Health, IdempotencyKey,
    LoopbackUrl, ProtocolVersion, RequestCall, RequestId, RequestReply, SettingsGet, SettingsPut,
    SettingsPutReply,
};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use crate::pacer::{Pacer, TokioPacer};
pub use action::{
    ActionDelivery, ActionSent, Attempt, AttemptResult, Call, ROUND_STARTS, ROUNDS_WITHIN,
};
pub use error::CallError;
pub use request::{REQUEST_RETRY_WAITS, RequestDelivery, RequestSent, RequestStep};

pub use crate::PROTOCOL_HEADER;

/// What a token is replaced with wherever the client would show it.
const REDACTED: &str = "armb_[redacted]";

/// How large a bridge's answer may be (SPEC §18): 1 MiB, …
pub const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// … and 5 MiB for `POST /v1/requests`, whose final outcome carries a `result` of up to 4 MiB.
pub const MAX_REQUEST_ANSWER_BYTES: usize = 5 * 1024 * 1024;

/// Three failed health checks in a row make a bridge unreachable (SPEC §9.1).
pub const UNREACHABLE_AFTER: u32 = 3;

/// The time limits of SPEC §17.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// Connecting: 2 s.
    pub connect: Duration,
    /// A bridge answering any call: 10 s.
    pub call: Duration,
    /// `GET /v1/health`: 2 s.
    pub health: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(2),
            call: Duration::from_secs(10),
            health: Duration::from_secs(2),
        }
    }
}

/// The client for one bridge. Cheap to share behind an `Arc`; every call is independent, except
/// the health counter.
pub struct BridgeClient {
    base: LoopbackUrl,
    /// `Bearer <token>`, marked sensitive. The only copy of the token the client keeps.
    authorization: HeaderValue,
    /// `Armageddon-Protocol: 1.0` (SPEC §5), sent on every call.
    protocol: HeaderValue,
    http: reqwest::Client,
    timeouts: Timeouts,
    health_failures: AtomicU32,
}

impl fmt::Debug for BridgeClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeClient")
            .field("base", &self.base)
            .field("token", &REDACTED)
            .field("timeouts", &self.timeouts)
            .finish()
    }
}

/// An action, serialised once (SPEC §17.2): every POST of it sends exactly these bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct PreparedAction {
    key: IdempotencyKey,
    body: Vec<u8>,
}

impl PreparedAction {
    /// Serialises the action. Refused when it is over the 1 MiB a daemon call may carry (§18).
    pub fn new(action: &ActionRequest) -> Result<Self, CallError> {
        Ok(Self {
            key: action.idempotency_key.clone(),
            body: serialise(action)?,
        })
    }

    /// An action already serialised: the bytes the store kept when its key was reserved, sent
    /// as they are, never serialised again. Refused, like [`new`](Self::new), when they are
    /// over the 1 MiB a daemon call may carry (§18).
    pub fn stored(key: IdempotencyKey, body: Vec<u8>) -> Result<Self, CallError> {
        within_call_limit(body.len())?;
        Ok(Self { key, body })
    }

    pub fn key(&self) -> &IdempotencyKey {
        &self.key
    }

    /// The bytes every POST sends.
    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

impl fmt::Debug for PreparedAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedAction")
            .field("key", &self.key)
            .field("bytes", &self.body.len())
            .finish()
    }
}

/// A request, serialised once, re-sent as it is with its `request_id`.
#[derive(Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    id: RequestId,
    body: Vec<u8>,
}

impl PreparedRequest {
    pub fn new(call: &RequestCall) -> Result<Self, CallError> {
        Ok(Self {
            id: call.request_id.clone(),
            body: serialise(call)?,
        })
    }

    pub fn id(&self) -> &RequestId {
        &self.id
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

impl fmt::Debug for PreparedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedRequest")
            .field("id", &self.id)
            .field("bytes", &self.body.len())
            .finish()
    }
}

fn serialise<T: Serialize>(value: &T) -> Result<Vec<u8>, CallError> {
    let body = serde_json::to_vec(value).map_err(|e| CallError::Build(e.to_string()))?;
    within_call_limit(body.len())?;
    Ok(body)
}

fn within_call_limit(len: usize) -> Result<(), CallError> {
    if len > MAX_CALL_BODY_BYTES {
        return Err(CallError::Build(format!(
            "the body is {len} bytes, over the {MAX_CALL_BODY_BYTES} a call may carry (SPEC §18)"
        )));
    }
    Ok(())
}

/// One health check, and how many have failed in a row (SPEC §9.1).
#[derive(Debug)]
pub struct HealthCheck {
    pub result: Result<Health, CallError>,
    /// 0 after a success.
    pub consecutive_failures: u32,
    /// Three failures in a row.
    pub unreachable: bool,
}

/// A bridge's answer, read whole and within its limit.
#[derive(Debug)]
struct Answer {
    status: StatusCode,
    retry_after: Option<Duration>,
    body: Vec<u8>,
}

impl Answer {
    /// The body as `T`, or `Malformed`.
    fn parse<T: DeserializeOwned>(&self) -> Result<T, CallError> {
        from_slice(&self.body).map_err(|error| CallError::Malformed {
            status: self.status.as_u16(),
            error,
        })
    }

    /// SPEC §9.5's and §9.8's "never received": a `404` whose body is the error `not_found`
    /// (§16.1). A bare `404` may come from anything else on the port, and means nothing about the
    /// key.
    fn is_not_found(&self) -> bool {
        self.status == StatusCode::NOT_FOUND
            && from_slice::<ErrorBody>(&self.body)
                .is_ok_and(|body| body.error.code == ErrorCode::NotFound)
    }

    /// The answer as an error: its status, with the body's error when it has one.
    fn into_error(self) -> CallError {
        let error = from_slice::<ErrorBody>(&self.body)
            .ok()
            .map(|body| Box::new(body.error));
        if self.status == StatusCode::UNAUTHORIZED {
            return CallError::Unauthorized(error);
        }
        CallError::Status {
            status: self.status.as_u16(),
            error,
            retry_after: self.retry_after,
        }
    }
}

impl BridgeClient {
    /// A client with SPEC's time limits.
    pub fn new(base: LoopbackUrl, token: &str) -> Result<Self, CallError> {
        Self::with_timeouts(base, token, Timeouts::default())
    }

    pub fn with_timeouts(
        base: LoopbackUrl,
        token: &str,
        timeouts: Timeouts,
    ) -> Result<Self, CallError> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            // The error from http names no value.
            .map_err(|_| CallError::Build("the token can't be sent as a header".to_owned()))?;
        authorization.set_sensitive(true);
        let http = reqwest::Client::builder()
            .connect_timeout(timeouts.connect)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| CallError::Build(e.to_string()))?;
        let protocol = HeaderValue::from_str(&ProtocolVersion::CURRENT.to_string())
            .map_err(|e| CallError::Build(e.to_string()))?;
        Ok(Self {
            base,
            authorization,
            protocol,
            http,
            timeouts,
            health_failures: AtomicU32::new(0),
        })
    }

    pub fn base(&self) -> &LoopbackUrl {
        &self.base
    }

    pub fn timeouts(&self) -> Timeouts {
        self.timeouts
    }

    /// One call: sends it, and reads the answer within `limit` bytes and `timeout`, which covers
    /// everything from connecting to the answer's last byte.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        timeout: Duration,
        limit: usize,
    ) -> Result<Answer, CallError> {
        let mut request = self
            .http
            .request(method, self.base.endpoint(path))
            .header(AUTHORIZATION, self.authorization.clone())
            .header(PROTOCOL_HEADER, self.protocol.clone())
            .timeout(timeout);
        if let Some(body) = body {
            request = request
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_vec());
        }
        let response = request
            .send()
            .await
            .map_err(|e| CallError::from_reqwest(&e, timeout))?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let body = body::read_limited(response, limit, timeout).await?;
        Ok(Answer {
            status,
            retry_after,
            body,
        })
    }

    /// A call whose only good answer is `expected`, with a body of type `T`.
    async fn typed<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        timeout: Duration,
        expected: StatusCode,
    ) -> Result<T, CallError> {
        let answer = self
            .call(method, path, body, timeout, MAX_ANSWER_BYTES)
            .await?;
        if answer.status == expected {
            answer.parse()
        } else {
            Err(answer.into_error())
        }
    }

    /// `GET /v1/health` (SPEC §9.1), within 2 s. Every check counts toward `unreachable`: the
    /// 60-second loop and the user's Test alike.
    pub async fn health(&self) -> HealthCheck {
        let result = self
            .typed::<Health>(
                Method::GET,
                "/v1/health",
                None,
                self.timeouts.health,
                StatusCode::OK,
            )
            .await;
        let consecutive_failures = if result.is_ok() {
            self.health_failures.store(0, Ordering::SeqCst);
            0
        } else {
            self.health_failures
                .fetch_add(1, Ordering::SeqCst)
                .saturating_add(1)
        };
        HealthCheck {
            result,
            consecutive_failures,
            unreachable: consecutive_failures >= UNREACHABLE_AFTER,
        }
    }

    /// `GET /v1/settings` (SPEC §9.2). Never retried: a failure is shown to the user (§17.2).
    pub async fn settings(&self) -> Result<SettingsGet, CallError> {
        self.typed(
            Method::GET,
            "/v1/settings",
            None,
            self.timeouts.call,
            StatusCode::OK,
        )
        .await
    }

    /// `PUT /v1/settings` (SPEC §9.3). Never retried. A `409` is another revision; a `422` has
    /// its problems in `error.problems`.
    pub async fn put_settings(&self, put: &SettingsPut) -> Result<SettingsPutReply, CallError> {
        let body = serialise(put)?;
        self.typed(
            Method::PUT,
            "/v1/settings",
            Some(&body),
            self.timeouts.call,
            StatusCode::OK,
        )
        .await
    }

    /// `POST /v1/check` (SPEC §9.7): evaluates named preconditions without performing any outside
    /// write. Read-only, 10 s timeout, loopback-only.
    pub async fn check_preconditions(
        &self,
        req: &CheckRequest,
    ) -> Result<CheckResponse, CallError> {
        let body = serialise(req)?;
        self.typed(
            Method::POST,
            "/v1/check",
            Some(&body),
            self.timeouts.call,
            StatusCode::OK,
        )
        .await
    }

    /// One `POST /v1/actions`, as it is: `202` or `200` with a reply, else an error. The executor
    /// wants [`send_action`](Self::send_action), which recovers from an unclear answer without
    /// ever sending twice.
    pub async fn post_action(&self, action: &PreparedAction) -> Result<ActionReply, CallError> {
        let answer = self.post_action_answer(action).await?;
        match answer.status {
            StatusCode::OK | StatusCode::ACCEPTED => answer.parse(),
            _ => Err(answer.into_error()),
        }
    }

    async fn post_action_answer(&self, action: &PreparedAction) -> Result<Answer, CallError> {
        self.call(
            Method::POST,
            "/v1/actions",
            Some(action.body()),
            self.timeouts.call,
            MAX_ANSWER_BYTES,
        )
        .await
    }

    /// `GET /v1/actions/{key}` (SPEC §9.5). `Ok(None)` is `404` with the error `not_found`: the
    /// bridge never received it. Any other `404` is an error.
    pub async fn get_action(&self, key: &IdempotencyKey) -> Result<Option<ActionReply>, CallError> {
        let answer = self
            .call(
                Method::GET,
                &format!("/v1/actions/{key}"),
                None,
                self.timeouts.call,
                MAX_ANSWER_BYTES,
            )
            .await?;
        match answer.status {
            StatusCode::OK => answer.parse().map(Some),
            _ if answer.is_not_found() => Ok(None),
            _ => Err(answer.into_error()),
        }
    }

    /// One `POST /v1/requests`, as it is. The daemon wants
    /// [`send_request`](Self::send_request), which retries.
    pub async fn post_request(&self, request: &PreparedRequest) -> Result<RequestReply, CallError> {
        let answer = self
            .call(
                Method::POST,
                "/v1/requests",
                Some(request.body()),
                self.timeouts.call,
                MAX_REQUEST_ANSWER_BYTES,
            )
            .await?;
        match answer.status {
            StatusCode::OK | StatusCode::ACCEPTED => answer.parse(),
            _ => Err(answer.into_error()),
        }
    }

    /// `DELETE /v1/requests/{request_id}` (SPEC §9.8), one call: the bridge stops working on a
    /// request, and pushes its failed outcome. `Ok(true)` when it stopped or had finished;
    /// `Ok(false)` is `404` with the error `not_found`: it never received the request, or can't
    /// cancel one. Safe to call again.
    pub async fn cancel_request(&self, id: &RequestId) -> Result<bool, CallError> {
        let answer = self
            .call(
                Method::DELETE,
                &format!("/v1/requests/{id}"),
                None,
                self.timeouts.call,
                MAX_ANSWER_BYTES,
            )
            .await?;
        match answer.status {
            StatusCode::NO_CONTENT => Ok(true),
            _ if answer.is_not_found() => Ok(false),
            _ => Err(answer.into_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> LoopbackUrl {
        LoopbackUrl::try_from("http://127.0.0.1:9").unwrap()
    }

    #[test]
    fn the_time_limits_are_spec_17_3() {
        assert_eq!(
            Timeouts::default(),
            Timeouts {
                connect: Duration::from_secs(2),
                call: Duration::from_secs(10),
                health: Duration::from_secs(2),
            }
        );
    }

    #[test]
    fn the_token_never_prints() {
        let token = "armb_q8Hk2vSECRETSECRETSECRETSECRETSECRETSECR";
        let client = BridgeClient::new(base(), token).unwrap();
        let debug = format!("{client:?}");
        assert!(!debug.contains("SECRET"), "{debug}");
        assert!(debug.contains(REDACTED));
        assert!(client.authorization.is_sensitive());
        assert!(!format!("{:?}", client.authorization).contains("SECRET"));
    }

    #[test]
    fn a_token_that_isnt_a_header_is_refused_without_showing_it() {
        let error = BridgeClient::new(base(), "armb_bad\nSECRET").unwrap_err();
        assert!(!format!("{error} {error:?}").contains("SECRET"));
    }

    #[test]
    fn stored_bytes_are_sent_as_they_are_up_to_one_mib() {
        let key = IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap();
        // Not what serde would write: a space, and keys out of order.
        let body = br#"{"kind": "test.echo", "idempotency_key":"act_01JFAX3K6Q0W8M9V2B7N4C5D1E"}"#;
        let stored = PreparedAction::stored(key.clone(), body.to_vec()).unwrap();
        assert_eq!(stored.body(), body);
        assert_eq!(stored.key(), &key);
        let full = vec![b' '; MAX_CALL_BODY_BYTES];
        assert!(PreparedAction::stored(key.clone(), full).is_ok());
        let over = vec![b' '; MAX_CALL_BODY_BYTES + 1];
        assert!(matches!(
            PreparedAction::stored(key, over),
            Err(CallError::Build(_))
        ));
    }

    #[test]
    fn a_body_over_one_mib_is_never_sent() {
        let big = serde_json::json!({"text": "x".repeat(MAX_CALL_BODY_BYTES)});
        assert!(matches!(serialise(&big), Err(CallError::Build(_))));
    }
}
