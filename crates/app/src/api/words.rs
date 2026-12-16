//! The app's words for what goes wrong in a call (plan §3.3: all wording is the app's). The daemon
//! sends codes; an error's `message` is for logs and `armctl`, and never shown. M3-bridges puts
//! these where they belong; here, none is missing.

use armageddon_proto::local_api::wire::{ApiErrorCode, CallFailure};

use super::client::CallError;

/// A failed call, in words.
pub fn call_error(error: &CallError) -> &'static str {
    match error {
        CallError::Api(e) => code(&e.code),
        CallError::Offline => "Armageddon isn't running",
        CallError::NotAllowed => "Armageddon was updated. Restart it to make this change",
        CallError::Busy => "Armageddon is busy. Try again",
        CallError::Disconnected => "Armageddon stopped before it answered",
        CallError::TooLarge => "That's too large to send",
        CallError::Timeout => "Armageddon didn't answer",
    }
}

/// An error code, in words.
pub fn code(code: &ApiErrorCode) -> &'static str {
    match code {
        ApiErrorCode::Forbidden => "Armageddon was updated. Restart it to make this change",
        ApiErrorCode::NotFound => "It isn't there any more",
        ApiErrorCode::InvalidParams => "Something in that isn't right",
        ApiErrorCode::Conflict => "It changed in the meantime. Look again, then try again",
        ApiErrorCode::Unavailable => "The bridge isn't answering",
        ApiErrorCode::Internal => "Something went wrong in Armageddon",
        ApiErrorCode::InvalidSettings => "Some settings need fixing",
        ApiErrorCode::HelloRequired
        | ApiErrorCode::UnsupportedVersion
        | ApiErrorCode::UnknownMethod => "Armageddon was updated. Restart it",
        ApiErrorCode::Other(_) => "Something went wrong",
    }
}

/// How the daemon's call to a bridge failed, in words.
pub fn bridge_call(failure: &CallFailure) -> String {
    match failure {
        CallFailure::Connect => "The bridge isn't running".into(),
        CallFailure::Timeout => "The bridge took too long to answer".into(),
        CallFailure::Network => "The connection to the bridge broke".into(),
        CallFailure::Unauthorized => "The bridge didn't accept Armageddon's token".into(),
        CallFailure::Status { status } => format!("The bridge answered {status}"),
        CallFailure::Malformed => "The bridge's answer didn't make sense".into(),
        CallFailure::TooLarge => "The bridge's answer was too large".into(),
    }
}

#[cfg(test)]
mod tests {
    use armageddon_proto::local_api::wire::ApiError;

    use super::*;

    #[test]
    fn every_code_has_words_and_none_is_the_daemons() {
        let mut codes: Vec<ApiErrorCode> = ApiErrorCode::KNOWN.to_vec();
        codes.push(ApiErrorCode::Other("new_code".into()));
        for c in codes {
            let error = ApiError::new(c.clone(), "the daemon's own message");
            let words = call_error(&CallError::Api(error));
            assert!(!words.is_empty(), "{c}");
            assert!(!words.contains("message"), "{c}");
            assert!(!words.contains(c.as_str()), "{c}: the code isn't words");
        }
        for e in [
            CallError::Offline,
            CallError::NotAllowed,
            CallError::Busy,
            CallError::Disconnected,
            CallError::TooLarge,
            CallError::Timeout,
        ] {
            assert!(!call_error(&e).is_empty(), "{e:?}");
        }
        for f in [
            CallFailure::Connect,
            CallFailure::Timeout,
            CallFailure::Network,
            CallFailure::Unauthorized,
            CallFailure::Status { status: 503 },
            CallFailure::Malformed,
            CallFailure::TooLarge,
        ] {
            assert!(!bridge_call(&f).is_empty(), "{f:?}");
        }
    }
}
