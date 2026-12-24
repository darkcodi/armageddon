//! The limits of SPEC §18, the timeouts of §17.3 and the defaults the protocol names, and
//! [`InvalidValue`], the error every checked type returns when it is built.
//!
//! An item over a per-item limit is rejected alone with `too_large`, anything else malformed with
//! `invalid_field` (SPEC §16.2, §18). Checked types report through serde's string errors, so a
//! value over a limit carries a marker that only this module writes and reads
//! (`is_too_large_message`).

use std::fmt;
use std::time::Duration;

/// A push body, after decompression (bridge → daemon).
pub const MAX_PUSH_BODY_BYTES: usize = 8 * 1024 * 1024;
/// A body the daemon sends to a bridge.
pub const MAX_CALL_BODY_BYTES: usize = 1024 * 1024;
/// Events in one `POST /v1/events`.
pub const MAX_EVENTS_PER_BATCH: usize = 500;
/// Scan reports in one `POST /v1/scans`.
pub const MAX_SCANS_PER_BATCH: usize = 100;
/// Outcomes in one `POST /v1/outcomes`.
pub const MAX_OUTCOMES_PER_BATCH: usize = 100;
/// An event's `text`.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Entries in an event's `context`.
pub const MAX_CONTEXT_ITEMS: usize = 20;
/// The `text` of one `context` entry.
pub const MAX_CONTEXT_TEXT_BYTES: usize = 8 * 1024;
/// An event's `refs`.
pub const MAX_REFS: usize = 50;
/// Keys in an event's `fields`.
pub const MAX_FIELDS: usize = 50;
/// A string value in `fields`, or one string of a list.
pub const MAX_FIELD_STRING_BYTES: usize = 4 * 1024;
/// Items in a list value in `fields`.
pub const MAX_FIELD_LIST_ITEMS: usize = 100;
/// An event's `attachments`.
pub const MAX_ATTACHMENTS: usize = 20;
/// An event's `raw`, measured as compact JSON.
pub const MAX_RAW_BYTES: usize = 256 * 1024;
/// Ids and refs.
pub const MAX_ID_BYTES: usize = 512;
/// Scopes one bridge declares.
pub const MAX_SCOPES: usize = 200;
/// Action kinds, request kinds and event kinds one bridge declares, each.
pub const MAX_KINDS: usize = 100;
/// Preconditions one action kind declares.
pub const MAX_PRECONDITIONS: usize = 20;
/// A hello's short texts the app shows: labels, names and the bridge's version (SPEC §8.1).
pub const MAX_LABEL_CHARS: usize = 100;
/// A `message` in hello, status and health (SPEC §8.1, §8.5, §9.1).
pub const MAX_MESSAGE_CHARS: usize = 300;
/// A hello's schemas together, as compact JSON: settings, payload, params and result schemas.
/// Compiling one takes up to about 175 times its size in memory (SPEC §8.1).
pub const MAX_HELLO_SCHEMA_BYTES: usize = 256 * 1024;
/// A request's `result`, measured as compact JSON.
pub const MAX_RESULT_BYTES: usize = 4 * 1024 * 1024;
/// The `text` of an action, in characters (SPEC §15.2).
pub const MAX_ACTION_TEXT_CHARS: usize = 40_000;
/// How long a bridge remembers an idempotency key, at least (SPEC §9.5).
pub const ACTION_KEY_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long a bridge should remember a request id (SPEC §9.6).
pub const REQUEST_ID_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// A kind (SPEC §15), in bytes.
pub const MAX_KIND_BYTES: usize = 128;
/// A settings `revision`, in characters (SPEC §6.3).
pub const MAX_REVISION_CHARS: usize = 128;

/// The daemon's default port on `127.0.0.1` (SPEC §3).
pub const DEFAULT_DAEMON_PORT: u16 = 47821;
/// Daemon calls a bridge accepts at once when its hello doesn't say (SPEC §8.1).
pub const DEFAULT_MAX_IN_FLIGHT: u32 = 4;

/// The longest window of a `history` request, in seconds, when a hello doesn't say (SPEC §8.1).
pub const DEFAULT_HISTORY_SECONDS: u32 = 24 * 60 * 60;

/// Connecting, either way (SPEC §17.3).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// A bridge answering any daemon call.
pub const BRIDGE_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// `GET /v1/health`.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
/// The daemon answering a push.
pub const DAEMON_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// The first delay between push retries (SPEC §17.1).
pub const PUSH_BACKOFF_FIRST: Duration = Duration::from_secs(1);
/// The longest delay between push retries.
pub const PUSH_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Jitter on push retry delays, in percent either way.
pub const PUSH_BACKOFF_JITTER_PERCENT: u32 = 20;

/// Starts the message of a value over a §18 limit. Private: only [`InvalidValue::too_large`]
/// writes it and only [`is_too_large_message`] reads it. It reads as plain words too, so a message
/// that reaches a person unchanged still makes sense.
const TOO_LARGE_MARKER: &str = "too large: ";

/// A value that can't be built: malformed, or over a limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidValue {
    message: String,
}

impl InvalidValue {
    /// A value that breaks its grammar or its rules: `invalid_field`.
    pub(crate) fn invalid(what: &str, reason: impl fmt::Display) -> Self {
        Self {
            message: format!("not a valid {what}: {reason}"),
        }
    }

    /// A value over a §18 limit: `too_large`.
    pub(crate) fn too_large(what: &str, size: usize, limit: usize, unit: &str) -> Self {
        Self {
            message: format!("{TOO_LARGE_MARKER}{what} is {size} {unit}; the limit is {limit}"),
        }
    }

    /// Whether this value is over a limit, rather than malformed.
    pub fn is_too_large(&self) -> bool {
        is_too_large_message(&self.message)
    }
}

impl fmt::Display for InvalidValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for InvalidValue {}

/// Whether a deserialisation error message came from [`InvalidValue::too_large`].
pub(crate) fn is_too_large_message(message: &str) -> bool {
    message.starts_with(TOO_LARGE_MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_tells_too_large_from_invalid() {
        let big = InvalidValue::too_large("text", 70_000, MAX_TEXT_BYTES, "bytes");
        assert!(big.is_too_large());
        assert_eq!(
            big.to_string(),
            "too large: text is 70000 bytes; the limit is 65536"
        );
        let bad = InvalidValue::invalid("ref", "it has no key");
        assert!(!bad.is_too_large());
        assert!(!is_too_large_message(
            "a message about something too large: no"
        ));
    }
}
