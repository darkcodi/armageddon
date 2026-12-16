//! What can go wrong in one call to a bridge.
//!
//! No variant holds a request header, so the token can't reach an error's text: reqwest's own
//! errors carry the URL and the cause, never headers.

use std::time::Duration;

use armageddon_proto::error::{ErrorDetail, ItemError};

/// One call to a bridge that didn't give the expected answer.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum CallError {
    /// Nothing reached the bridge: the connection was refused or couldn't be made in time.
    #[error("couldn't connect to the bridge: {0}")]
    Connect(String),
    /// No complete answer within the call's time limit (SPEC §17.3).
    #[error("the bridge didn't answer within {} ms", after.as_millis())]
    Timeout { after: Duration },
    /// The connection broke after the request was sent, or while the answer was read.
    #[error("the connection to the bridge broke: {0}")]
    Network(String),
    /// `401`: the bridge refused the token (SPEC §4).
    #[error("the bridge refused the token (401){}", detail(.0.as_deref()))]
    Unauthorized(Option<Box<ErrorDetail>>),
    /// Any other status the call doesn't expect, a redirect among them. `error` is the body's
    /// error (SPEC §16.1) when it had one.
    #[error("the bridge answered {status}{}", detail(.error.as_deref()))]
    Status {
        status: u16,
        error: Option<Box<ErrorDetail>>,
        /// From a `Retry-After` header in seconds, when there was one.
        retry_after: Option<Duration>,
    },
    /// The answer is over its limit (SPEC §18); the rest of it wasn't read.
    #[error("the bridge's answer is over {limit} bytes")]
    TooLarge { limit: usize },
    /// The answer isn't the shape SPEC gives it.
    #[error("the bridge's {status} answer isn't valid: {}{}", error.message, at(error.field.as_deref()))]
    Malformed { status: u16, error: ItemError },
    /// The request's deadline passed before any call was made (SPEC §13.2).
    #[error("the request's deadline passed before it was sent")]
    Expired,
    /// The call couldn't be made at all: the client couldn't be built, or the body is over the
    /// limit of what the daemon sends (SPEC §18).
    #[error("{0}")]
    Build(String),
}

fn detail(error: Option<&ErrorDetail>) -> String {
    error.map_or_else(String::new, |e| format!(": {}: {}", e.code, e.message))
}

fn at(field: Option<&str>) -> String {
    field.map_or_else(String::new, |f| format!(" (at {f})"))
}

impl CallError {
    /// Whether trying again might work (SPEC §16.2): a connection that failed or broke, a
    /// timeout, and a status whose error says so, or by its status (`5xx`, `408`, `429`) when the
    /// body didn't.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Connect(_) | Self::Timeout { .. } | Self::Network(_) => true,
            Self::Status { status, error, .. } => match error {
                Some(error) => error.is_retryable(Some(*status)),
                None => *status >= 500 || *status == 408 || *status == 429,
            },
            Self::Unauthorized(_)
            | Self::TooLarge { .. }
            | Self::Malformed { .. }
            | Self::Expired
            | Self::Build(_) => false,
        }
    }

    /// Whether the request may have reached the bridge. Only a failed connection, or a call
    /// never made, is sure it didn't.
    pub fn might_have_reached(&self) -> bool {
        !matches!(self, Self::Connect(_) | Self::Expired | Self::Build(_))
    }

    /// How long the bridge asked to be left alone, from `Retry-After`.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// The HTTP status of the answer, when there was one.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Unauthorized(_) => Some(401),
            Self::Status { status, .. } | Self::Malformed { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub(crate) fn from_reqwest(error: &reqwest::Error, timeout: Duration) -> Self {
        if error.is_timeout() {
            return Self::Timeout { after: timeout };
        }
        // The error and its causes: "error sending request for url (…): connection refused".
        let mut text = error.to_string();
        let mut source = std::error::Error::source(error);
        while let Some(cause) = source {
            text.push_str(": ");
            text.push_str(&cause.to_string());
            source = cause.source();
        }
        if error.is_connect() {
            Self::Connect(text)
        } else {
            Self::Network(text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::ErrorCode;

    #[test]
    fn retryable_by_kind_and_by_code() {
        assert!(CallError::Connect("x".into()).is_retryable());
        assert!(
            CallError::Timeout {
                after: Duration::from_secs(10)
            }
            .is_retryable()
        );
        let status = |status, error: Option<ErrorDetail>| CallError::Status {
            status,
            error: error.map(Box::new),
            retry_after: None,
        };
        assert!(status(503, None).is_retryable());
        assert!(status(429, None).is_retryable());
        assert!(!status(400, None).is_retryable());
        assert!(!status(404, None).is_retryable());
        let conflict = ErrorDetail::new(ErrorCode::Conflict, "m");
        assert!(!status(409, Some(conflict)).is_retryable());
        let mut said_yes = ErrorDetail::new(ErrorCode::InvalidField, "m");
        said_yes.retryable = Some(true);
        assert!(status(422, Some(said_yes)).is_retryable());
        assert!(!CallError::Unauthorized(None).is_retryable());
        assert!(!CallError::TooLarge { limit: 1 }.is_retryable());
    }

    #[test]
    fn only_a_failed_connection_is_sure_nothing_arrived() {
        assert!(!CallError::Connect("x".into()).might_have_reached());
        assert!(CallError::Network("x".into()).might_have_reached());
        assert!(
            CallError::Timeout {
                after: Duration::ZERO
            }
            .might_have_reached()
        );
    }

    #[test]
    fn display_names_the_status_and_the_error() {
        let e = CallError::Status {
            status: 503,
            error: Some(Box::new(ErrorDetail::new(ErrorCode::Unavailable, "down"))),
            retry_after: None,
        };
        assert_eq!(e.to_string(), "the bridge answered 503: unavailable: down");
    }
}
