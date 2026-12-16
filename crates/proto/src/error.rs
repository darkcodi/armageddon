//! Errors (SPEC §16): the error body, its codes with their HTTP statuses and retry defaults, and
//! [`ItemError`], what reading one item or one body found wrong.

use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::limits::is_too_large_message;
use crate::serde_util::{allow_null, is_default, or_default};

/// An error code (SPEC §16.2). New codes may appear within v1; one this crate doesn't know is
/// kept as it came, in [`ErrorCode::Other`], and treated by its HTTP status.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    InvalidJson,
    Unauthorized,
    NotFound,
    Conflict,
    HelloRequired,
    TooLarge,
    InvalidHello,
    InvalidField,
    InvalidSettings,
    InvalidPayload,
    InvalidParams,
    UnknownKind,
    UnsupportedPrecondition,
    PreconditionFailed,
    Expired,
    RateLimited,
    Unavailable,
    UpstreamError,
    Internal,
    /// A code from a newer v1, exactly as it came.
    Other(String),
}

/// Whether a code's errors are worth retrying, when the error doesn't say (SPEC §16.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RetryDefault {
    No,
    Yes,
    /// `hello_required`: yes, once a hello has been accepted.
    AfterHello,
    /// `upstream_error`: the error says, in `retryable`.
    PerCase,
}

impl ErrorCode {
    /// Every code SPEC §16.2 names.
    pub const KNOWN: [ErrorCode; 19] = [
        Self::InvalidJson,
        Self::Unauthorized,
        Self::NotFound,
        Self::Conflict,
        Self::HelloRequired,
        Self::TooLarge,
        Self::InvalidHello,
        Self::InvalidField,
        Self::InvalidSettings,
        Self::InvalidPayload,
        Self::InvalidParams,
        Self::UnknownKind,
        Self::UnsupportedPrecondition,
        Self::PreconditionFailed,
        Self::Expired,
        Self::RateLimited,
        Self::Unavailable,
        Self::UpstreamError,
        Self::Internal,
    ];

    pub fn as_str(&self) -> &str {
        match self {
            Self::InvalidJson => "invalid_json",
            Self::Unauthorized => "unauthorized",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::HelloRequired => "hello_required",
            Self::TooLarge => "too_large",
            Self::InvalidHello => "invalid_hello",
            Self::InvalidField => "invalid_field",
            Self::InvalidSettings => "invalid_settings",
            Self::InvalidPayload => "invalid_payload",
            Self::InvalidParams => "invalid_params",
            Self::UnknownKind => "unknown_kind",
            Self::UnsupportedPrecondition => "unsupported_precondition",
            Self::PreconditionFailed => "precondition_failed",
            Self::Expired => "expired",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::UpstreamError => "upstream_error",
            Self::Internal => "internal",
            Self::Other(code) => code,
        }
    }

    /// Reads a code. Never fails: an unknown code is [`ErrorCode::Other`].
    pub fn parse(code: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|known| known.as_str() == code)
            .unwrap_or_else(|| Self::Other(code.to_owned()))
    }

    /// The HTTP status a response with this code has. `None` for codes that only appear in
    /// outcomes and batch results (`precondition_failed`, `upstream_error`) and for unknown codes.
    /// `expired` is `422` as a response and also appears in outcomes.
    pub fn http_status(&self) -> Option<u16> {
        Some(match self {
            Self::InvalidJson => 400,
            Self::Unauthorized => 401,
            Self::NotFound => 404,
            Self::Conflict | Self::HelloRequired => 409,
            Self::TooLarge => 413,
            Self::InvalidHello
            | Self::InvalidField
            | Self::InvalidSettings
            | Self::InvalidPayload
            | Self::InvalidParams
            | Self::UnknownKind
            | Self::UnsupportedPrecondition
            | Self::Expired => 422,
            Self::RateLimited => 429,
            Self::Unavailable => 503,
            Self::Internal => 500,
            Self::PreconditionFailed | Self::UpstreamError | Self::Other(_) => return None,
        })
    }

    /// The code's retry default (SPEC §16.2). `None` for an unknown code, which goes by its HTTP
    /// status ([`ErrorDetail::is_retryable`]).
    pub fn retry_default(&self) -> Option<RetryDefault> {
        Some(match self {
            Self::HelloRequired => RetryDefault::AfterHello,
            Self::RateLimited | Self::Unavailable | Self::Internal => RetryDefault::Yes,
            Self::UpstreamError => RetryDefault::PerCase,
            Self::Other(_) => return None,
            _ => RetryDefault::No,
        })
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ErrorCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::parse(&Cow::<str>::deserialize(deserializer)?))
    }
}

impl JsonSchema for ErrorCode {
    fn schema_name() -> Cow<'static, str> {
        "ErrorCode".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let known: Vec<&str> = Self::KNOWN.iter().map(ErrorCode::as_str).collect();
        crate::serde_util::schema(json!({
            "type": "string",
            "description": "An error code (SPEC §16.2). New codes may appear within v1.",
            "examples": known
        }))
    }
}

/// One problem of a `422`, at a path such as `scopes[1].id` (SPEC §16.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Problem {
    pub path: String,
    pub message: String,
}

impl Problem {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// The error of an error body, of a rejected item in a batch, of a scan report and of an
/// outcome (SPEC §16.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorDetail {
    pub code: ErrorCode,
    pub message: String,
    /// The field at fault, where there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Whether trying again might work. Absent, the code's default holds (SPEC §16.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    /// What a failed precondition found, as data (SPEC §12.4): a status, a head SHA, a reply's
    /// time. The remote's text: cleaned and cut to 100 characters as it is read, and absent when
    /// nothing is left. Only `precondition_failed` gives it a meaning.
    // A `Box<str>`, so an error stays within the 128 bytes `Result`s carry it in.
    #[serde(
        default,
        deserialize_with = "crate::text::cleaned_label_boxed",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(length(max = 100))]
    pub found: Option<Box<str>>,
    /// Every problem a `422` found.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub problems: Vec<Problem>,
}

impl ErrorDetail {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            field: None,
            retryable: None,
            found: None,
            problems: Vec::new(),
        }
    }

    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = Some(retryable);
        self
    }

    /// What a failed precondition found (SPEC §12.4), cleaned and cut as it would be read.
    pub fn with_found(mut self, found: &str) -> Self {
        let found = crate::text::cleaned(found, crate::limits::MAX_LABEL_CHARS);
        self.found = (!found.is_empty()).then(|| found.into_boxed_str());
        self
    }

    pub fn with_problems(mut self, problems: Vec<Problem>) -> Self {
        self.problems = problems;
        self
    }

    /// Whether trying again might work: `retryable` when it is given, else the code's default,
    /// else, for an unknown code, its HTTP status (`5xx` and `429` are retryable, the rest not).
    ///
    /// `hello_required` counts as retryable: the caller sends hello first. `upstream_error`
    /// without `retryable` doesn't.
    pub fn is_retryable(&self, http_status: Option<u16>) -> bool {
        if let Some(retryable) = self.retryable {
            return retryable;
        }
        match self.code.retry_default() {
            Some(RetryDefault::Yes | RetryDefault::AfterHello) => true,
            Some(RetryDefault::No | RetryDefault::PerCase) => false,
            None => http_status.is_some_and(|s| s == 429 || (500..600).contains(&s)),
        }
    }
}

impl fmt::Display for ErrorDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        if let Some(field) = &self.field {
            write!(f, " (at {field})")?;
        }
        Ok(())
    }
}

/// The body of every `4xx` and `5xx` response, in both directions (SPEC §16.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

impl From<ErrorDetail> for ErrorBody {
    fn from(error: ErrorDetail) -> Self {
        Self { error }
    }
}

/// What reading one value found wrong: `invalid_json` when the text isn't JSON, `too_large` when
/// a §18 limit failed, and `invalid_field` otherwise, with the path of the field at fault.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ItemError {
    pub code: ErrorCode,
    /// The path of the field at fault, e.g. `occurred_at` or `scopes[1].id`. `None` for the
    /// value as a whole.
    pub field: Option<String>,
    pub message: String,
}

impl ItemError {
    /// The error as it goes on the wire.
    pub fn to_detail(&self) -> ErrorDetail {
        ErrorDetail {
            code: self.code.clone(),
            message: self.message.clone(),
            field: self.field.clone(),
            retryable: None,
            found: None,
            problems: Vec::new(),
        }
    }

    /// The error as one problem of a `422`.
    pub fn to_problem(&self) -> Problem {
        Problem::new(self.field.as_deref().unwrap_or("."), self.message.clone())
    }

    fn from_path_error(error: serde_path_to_error::Error<serde_json::Error>) -> Self {
        let mut field = error.path().to_string();
        let message = error.inner().to_string();
        // serde names a missing field in its message and stops at the object that lacks it.
        if let Some(missing) = message
            .strip_prefix("missing field `")
            .and_then(|rest| rest.split_once('`'))
            .map(|(name, _)| name)
        {
            field = if field == "." {
                missing.to_owned()
            } else {
                format!("{field}.{missing}")
            };
        }
        let code = if is_too_large_message(&message) {
            ErrorCode::TooLarge
        } else {
            ErrorCode::InvalidField
        };
        Self {
            code,
            field: (field != ".").then_some(field),
            message,
        }
    }
}

/// Reads a `T` from a JSON value, with the path of any field at fault.
pub fn from_value<T: DeserializeOwned>(value: Value) -> Result<T, ItemError> {
    serde_path_to_error::deserialize(value).map_err(ItemError::from_path_error)
}

/// Reads a `T` from a body: `invalid_json` when it isn't JSON, else as [`from_value`].
pub fn from_slice<T: DeserializeOwned>(body: &[u8]) -> Result<T, ItemError> {
    let value: Value = serde_json::from_slice(body).map_err(|e| ItemError {
        code: ErrorCode::InvalidJson,
        field: None,
        message: e.to_string(),
    })?;
    from_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC §16.2, row by row: code, HTTP status, retry default.
    #[test]
    fn the_codes_table() {
        use RetryDefault::*;
        let table: [(&str, Option<u16>, RetryDefault); 19] = [
            ("invalid_json", Some(400), No),
            ("unauthorized", Some(401), No),
            ("not_found", Some(404), No),
            ("conflict", Some(409), No),
            ("hello_required", Some(409), AfterHello),
            ("too_large", Some(413), No),
            ("invalid_hello", Some(422), No),
            ("invalid_field", Some(422), No),
            ("invalid_settings", Some(422), No),
            ("invalid_payload", Some(422), No),
            ("invalid_params", Some(422), No),
            ("unknown_kind", Some(422), No),
            ("unsupported_precondition", Some(422), No),
            ("precondition_failed", None, No),
            ("expired", Some(422), No),
            ("rate_limited", Some(429), Yes),
            ("unavailable", Some(503), Yes),
            ("upstream_error", None, PerCase),
            ("internal", Some(500), Yes),
        ];
        for (text, status, retry) in table {
            let code = ErrorCode::parse(text);
            assert!(!matches!(code, ErrorCode::Other(_)), "{text}");
            assert_eq!(code.as_str(), text);
            assert_eq!(code.http_status(), status, "{text}");
            assert_eq!(code.retry_default(), Some(retry), "{text}");
            let expected = matches!(retry, Yes | AfterHello);
            assert_eq!(
                ErrorDetail::new(code, "m").is_retryable(status),
                expected,
                "{text}"
            );
        }
        assert_eq!(table.len(), ErrorCode::KNOWN.len());
    }

    #[test]
    fn an_explicit_retryable_wins() {
        let upstream = ErrorDetail::new(ErrorCode::UpstreamError, "Slack said 500");
        assert!(!upstream.is_retryable(None));
        assert!(upstream.clone().with_retryable(true).is_retryable(None));
        assert!(
            !ErrorDetail::new(ErrorCode::Internal, "m")
                .with_retryable(false)
                .is_retryable(Some(500))
        );
    }

    #[test]
    fn unknown_codes_go_by_their_status_and_keep_their_text() {
        let code: ErrorCode = serde_json::from_str("\"quota_exceeded\"").unwrap();
        assert_eq!(code, ErrorCode::Other("quota_exceeded".to_owned()));
        assert_eq!(serde_json::to_string(&code).unwrap(), "\"quota_exceeded\"");
        assert_eq!(code.retry_default(), None);
        let detail = ErrorDetail::new(code, "m");
        for (status, retryable) in [
            (429, true),
            (500, true),
            (503, true),
            (599, true),
            (400, false),
            (404, false),
            (422, false),
        ] {
            assert_eq!(detail.is_retryable(Some(status)), retryable, "{status}");
        }
        assert!(!detail.is_retryable(None));
    }

    #[test]
    fn problems_sit_inside_the_error() {
        let body: ErrorBody = serde_json::from_value(json!({
            "error": {"code": "invalid_hello", "message": "2 problems",
                      "problems": [{"path": "scopes[1].id", "message": "duplicate"}]}
        }))
        .unwrap();
        assert_eq!(
            body.error.problems,
            vec![Problem::new("scopes[1].id", "duplicate")]
        );
        let none: ErrorDetail =
            serde_json::from_value(json!({"code": "internal", "message": "m", "problems": null}))
                .unwrap();
        assert!(none.problems.is_empty());
        assert_eq!(
            serde_json::to_value(&none).unwrap(),
            json!({"code": "internal", "message": "m"})
        );
    }

    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Probe {
        at: crate::Timestamp,
        list: Vec<Inner>,
    }

    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Inner {
        id: crate::Ref,
        text: Option<crate::Text>,
    }

    #[test]
    fn item_errors_name_the_field_and_tell_too_large() {
        let bad_time = from_value::<Probe>(json!({"at": "yesterday", "list": []})).unwrap_err();
        assert_eq!(
            (bad_time.code.clone(), bad_time.field.as_deref()),
            (ErrorCode::InvalidField, Some("at"))
        );

        let bad_ref = from_value::<Probe>(
            json!({"at": "2026-12-15T10:00:00Z", "list": [{"id": "a:b:c"}, {"id": "nope"}]}),
        )
        .unwrap_err();
        assert_eq!(bad_ref.field.as_deref(), Some("list[1].id"));

        let missing =
            from_value::<Probe>(json!({"at": "2026-12-15T10:00:00Z", "list": [{}]})).unwrap_err();
        assert_eq!(missing.field.as_deref(), Some("list[0].id"));
        let missing_top = from_value::<Probe>(json!({"list": []})).unwrap_err();
        assert_eq!(missing_top.field.as_deref(), Some("at"));

        let big = "a".repeat(crate::limits::MAX_TEXT_BYTES + 1);
        let too_large = from_value::<Probe>(
            json!({"at": "2026-12-15T10:00:00Z", "list": [{"id": "a:b:c", "text": big}]}),
        )
        .unwrap_err();
        assert_eq!(
            (too_large.code.clone(), too_large.field.as_deref()),
            (ErrorCode::TooLarge, Some("list[0].text"))
        );

        let not_json = from_slice::<Probe>(b"{").unwrap_err();
        assert_eq!(
            (not_json.code, not_json.field),
            (ErrorCode::InvalidJson, None)
        );
    }

    /// What a failed precondition found is the remote's text: cleaned and cut as a label as it
    /// is read, absent when nothing is left, and written only when there is one (SPEC §12.4).
    #[test]
    fn what_a_precondition_found_is_cleaned_and_cut_as_it_is_read() {
        let read = |found: Value| {
            from_value::<ErrorDetail>(json!({
                "code": "precondition_failed", "message": "m",
                "field": "preconditions.ticket_status", "found": found
            }))
            .unwrap()
            .found
        };
        assert_eq!(read(json!("In Progress")).as_deref(), Some("In Progress"));
        let long = format!("In \u{202e}Progress {}", "x".repeat(140));
        let cut = read(json!(long)).unwrap();
        assert_eq!(cut.chars().count(), 100);
        assert!(
            cut.starts_with("In Progress xx") && cut.ends_with("x…"),
            "{cut}"
        );
        assert_eq!(read(json!("\u{202e}\u{200b}\n")), None);
        assert_eq!(read(Value::Null), None);

        let made = ErrorDetail::new(ErrorCode::PreconditionFailed, "m").with_found(&long);
        assert_eq!(made.found.as_deref(), Some(&*cut));
        assert_eq!(
            ErrorDetail::new(ErrorCode::PreconditionFailed, "m")
                .with_found("\u{202e}")
                .found,
            None
        );
        let plain = serde_json::to_value(ErrorDetail::new(ErrorCode::Internal, "m")).unwrap();
        assert_eq!(plain, json!({"code": "internal", "message": "m"}));
    }
}
