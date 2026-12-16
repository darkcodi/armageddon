//! What the wire said, as core's answer: the table in `armageddon_core::effects`' module docs,
//! one arm per row. Every `CallError` is matched by name, with no catch-all, so a new variant
//! can't fall into a row unseen.
//!
//! | On the wire | Post | Get |
//! | --- | --- | --- |
//! | No connection made, or no call made (`Connect`, `Build`, `Expired`) | `NotDelivered` | `NoAnswer` |
//! | Connected, then a reset or a timeout (`Network`, `Timeout`) | `NoAnswer` | `NoAnswer` |
//! | `200` or `202` with an `ActionReply` | `Reply` | `Reply` (`200`) |
//! | `404` `not_found` | — | `NotFound` |
//! | `409` | `Conflict` | `NoAnswer` |
//! | `401`, `422` and every other `4xx` but `408` and `429` (SPEC §16: not retryable) | `Refused` | `NoAnswer` |
//! | `408`, `429`, `5xx`, any other status, a body that isn't an answer, one over 1 MiB | `NoAnswer` | `NoAnswer` |
//!
//! A `409` or a refusal with no error body is still one, with a detail made from its status.

use armageddon_bridge::CallError;
use armageddon_core::effects::{GetAnswer, PostAnswer};
use armageddon_proto::{ActionReply, ErrorCode, ErrorDetail};

/// A `POST /v1/actions`' answer (SPEC §9.4).
pub fn post_answer(result: Result<ActionReply, CallError>) -> PostAnswer {
    let error = match result {
        Ok(reply) => return PostAnswer::Reply(reply),
        Err(error) => error,
    };
    let text = error.to_string();
    match error {
        CallError::Connect(_) | CallError::Build(_) | CallError::Expired => {
            PostAnswer::NotDelivered(text)
        }
        CallError::Timeout { .. }
        | CallError::Network(_)
        | CallError::TooLarge { .. }
        | CallError::Malformed { .. } => PostAnswer::NoAnswer(text),
        CallError::Unauthorized(detail) => {
            PostAnswer::Refused(detail.map(|d| *d).unwrap_or_else(|| {
                ErrorDetail::new(
                    ErrorCode::Unauthorized,
                    "the bridge refused the daemon's token",
                )
            }))
        }
        CallError::Status { status, error, .. } => match status {
            409 => PostAnswer::Conflict(error.map(|e| *e).unwrap_or_else(|| {
                ErrorDetail::new(ErrorCode::Conflict, "the bridge answered 409 with no error")
            })),
            408 | 429 => PostAnswer::NoAnswer(text),
            400..=499 => PostAnswer::Refused(error.map(|e| *e).unwrap_or_else(|| {
                let code = if status == 422 {
                    ErrorCode::InvalidPayload
                } else {
                    ErrorCode::Other(status.to_string())
                };
                ErrorDetail::new(code, format!("the bridge answered {status} with no error"))
            })),
            _ => PostAnswer::NoAnswer(text),
        },
    }
}

/// A `GET /v1/actions/{key}`'s answer (SPEC §9.5): `Ok(None)` is its `404` `not_found`.
pub fn get_answer(result: Result<Option<ActionReply>, CallError>) -> GetAnswer {
    match result {
        Ok(Some(reply)) => GetAnswer::Reply(reply),
        Ok(None) => GetAnswer::NotFound,
        Err(
            error @ (CallError::Connect(_)
            | CallError::Build(_)
            | CallError::Expired
            | CallError::Timeout { .. }
            | CallError::Network(_)
            | CallError::Unauthorized(_)
            | CallError::Status { .. }
            | CallError::TooLarge { .. }
            | CallError::Malformed { .. }),
        ) => GetAnswer::NoAnswer(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use armageddon_proto::ItemError;

    use super::*;

    fn status(status: u16, error: Option<ErrorDetail>) -> CallError {
        CallError::Status {
            status,
            error: error.map(Box::new),
            retry_after: None,
        }
    }

    fn detail(code: ErrorCode) -> ErrorDetail {
        ErrorDetail::new(code, "the bridge's words")
    }

    fn malformed() -> CallError {
        CallError::Malformed {
            status: 200,
            error: ItemError {
                code: ErrorCode::InvalidField,
                field: Some("status".into()),
                message: "not an answer".into(),
            },
        }
    }

    fn no_answer(answer: &PostAnswer) -> bool {
        matches!(answer, PostAnswer::NoAnswer(_))
    }

    #[test]
    fn a_post_that_never_connected_was_not_delivered() {
        for error in [
            CallError::Connect("connection refused".into()),
            CallError::Build("over 1 MiB".into()),
            CallError::Expired,
        ] {
            let answer = post_answer(Err(error.clone()));
            assert!(
                matches!(answer, PostAnswer::NotDelivered(_)),
                "{error:?}: {answer:?}"
            );
        }
    }

    #[test]
    fn a_post_cut_after_connecting_has_no_answer() {
        for error in [
            CallError::Timeout {
                after: Duration::from_secs(10),
            },
            CallError::Network("reset".into()),
            CallError::TooLarge { limit: 1 << 20 },
            malformed(),
            status(500, None),
            status(503, Some(detail(ErrorCode::Unavailable))),
            status(408, None),
            status(429, Some(detail(ErrorCode::RateLimited))),
            status(302, None),
            status(204, None),
        ] {
            let answer = post_answer(Err(error.clone()));
            assert!(no_answer(&answer), "{error:?}: {answer:?}");
        }
    }

    #[test]
    fn a_post_answered_is_its_reply() {
        assert_eq!(
            post_answer(Ok(ActionReply::Accepted)),
            PostAnswer::Reply(ActionReply::Accepted)
        );
        assert_eq!(
            post_answer(Ok(ActionReply::Pending)),
            PostAnswer::Reply(ActionReply::Pending)
        );
    }

    #[test]
    fn a_409_is_conflict_with_or_without_its_body() {
        assert_eq!(
            post_answer(Err(status(409, Some(detail(ErrorCode::Conflict))))),
            PostAnswer::Conflict(detail(ErrorCode::Conflict))
        );
        let PostAnswer::Conflict(made) = post_answer(Err(status(409, None))) else {
            panic!("not a conflict")
        };
        assert_eq!(made.code, ErrorCode::Conflict);
    }

    #[test]
    fn a_plain_4xx_is_refused_with_or_without_its_body() {
        assert_eq!(
            post_answer(Err(status(422, Some(detail(ErrorCode::UnknownKind))))),
            PostAnswer::Refused(detail(ErrorCode::UnknownKind))
        );
        let made = |s| match post_answer(Err(status(s, None))) {
            PostAnswer::Refused(d) => d,
            other => panic!("{s}: {other:?}"),
        };
        assert_eq!(made(422).code, ErrorCode::InvalidPayload);
        assert_eq!(made(400).code, ErrorCode::Other("400".into()));
        assert_eq!(made(418).code, ErrorCode::Other("418".into()));
        assert_eq!(made(404).code, ErrorCode::Other("404".into()));
        assert!(made(418).message.contains("418"));
        let PostAnswer::Refused(token) = post_answer(Err(CallError::Unauthorized(None))) else {
            panic!("401 not refused")
        };
        assert_eq!(token.code, ErrorCode::Unauthorized);
        assert_eq!(token.message, "the bridge refused the daemon's token");
        assert_eq!(
            post_answer(Err(CallError::Unauthorized(Some(Box::new(detail(
                ErrorCode::Unauthorized
            )))))),
            PostAnswer::Refused(detail(ErrorCode::Unauthorized))
        );
    }

    #[test]
    fn a_get_is_its_reply_not_found_or_no_answer() {
        assert_eq!(
            get_answer(Ok(Some(ActionReply::Pending))),
            GetAnswer::Reply(ActionReply::Pending)
        );
        assert_eq!(get_answer(Ok(None)), GetAnswer::NotFound);
        for error in [
            CallError::Connect("refused".into()),
            CallError::Build("x".into()),
            CallError::Expired,
            CallError::Timeout {
                after: Duration::from_secs(10),
            },
            CallError::Network("reset".into()),
            CallError::Unauthorized(None),
            status(409, None),
            status(422, None),
            status(404, Some(detail(ErrorCode::Internal))),
            status(500, None),
            CallError::TooLarge { limit: 1 },
            malformed(),
        ] {
            let answer = get_answer(Err(error.clone()));
            assert!(
                matches!(answer, GetAnswer::NoAnswer(_)),
                "{error:?}: {answer:?}"
            );
        }
    }
}
