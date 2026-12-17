//! The framing and the envelopes (plan §3.3).
//!
//! One JSON object per line, ended by `\n`, at most [`MAX_LINE`] bytes before it. A longer line,
//! or a line that isn't an envelope, closes the connection: there is no id to answer it with.
//!
//! - client → daemon: [`Request`] `{"id": 7, "method": "bridges.get", "params": {...}}`
//! - daemon → client: [`Response`] `{"id": 7, "result": ...}` or `{"id": 7, "error": {...}}`;
//!   after `subscribe`, [`Push`] `{"topic": "bridges", "seq": 42, "data": ...}`; and a subscriber
//!   that fell too far behind, [`Lagged`] `{"topic": "lagged", "data": {"topic", "missed"}}`.
//!
//! [`ServerLine`] reads any daemon line in one pass, for the app's reader thread.

use std::fmt;
use std::io::{self, BufRead};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{ItemError, Problem, from_value};
use crate::ids::Revision;
use crate::serde_util::or_default;

use super::ids::ProposalId;
use super::method::{Call, Capability, Method};
use super::proposals::StateName;
use super::topics::Topic;

/// The longest line either side accepts, not counting its `\n`. A longer one closes the
/// connection.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

/// The topic of a [`Lagged`] line. It is not a topic anyone subscribes to.
pub const LAGGED: &str = "lagged";

/// A call. `method` stays a string on the wire, so that an unknown one is still answered, with
/// `unknown_method` and its id. Omitted `params` mean `{}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl Request {
    /// The request for `params`, whose type names the method.
    pub fn new<C: Call>(id: u64, params: &C) -> Result<Self, serde_json::Error> {
        Ok(Self {
            id,
            method: C::METHOD.as_str().to_owned(),
            params: serde_json::to_value(params)?,
        })
    }
}

/// The answer to one [`Request`].
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub id: u64,
    pub outcome: Result<Value, ApiError>,
}

impl Response {
    /// The answer `result`, for the request `id`.
    pub fn ok<T: Serialize>(id: u64, result: &T) -> Result<Self, serde_json::Error> {
        Ok(Self {
            id,
            outcome: Ok(serde_json::to_value(result)?),
        })
    }

    pub fn error(id: u64, error: ApiError) -> Self {
        Self {
            id,
            outcome: Err(error),
        }
    }

    /// The result as the type `C` answers with. A result that isn't one is `internal`.
    pub fn result<C: Call>(self) -> Result<C::Result, ApiError> {
        let value = self.outcome?;
        from_value(value).map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()))
    }
}

#[derive(Serialize, Deserialize)]
struct ResponseWire {
    id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<ApiError>,
}

impl Serialize for Response {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (result, error) = match &self.outcome {
            Ok(value) => (Some(value.clone()), None),
            Err(error) => (None, Some(error.clone())),
        };
        ResponseWire {
            id: self.id,
            result,
            error,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Response {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = ResponseWire::deserialize(deserializer)?;
        Ok(Self {
            id: wire.id,
            outcome: match wire.error {
                Some(error) => Err(error),
                None => Ok(wire.result.unwrap_or(Value::Null)),
            },
        })
    }
}

/// A push on a topic the client subscribed to. `seq` rises by one per push on the topic; the
/// `subscribe` reply's snapshot reflects the `seq` just before the next push.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Push {
    pub topic: Topic,
    pub seq: u64,
    pub data: Value,
}

/// The client fell more than 1,024 pushes behind on `topic`, or the topic's set changed in a
/// way its pushes can't say (`activity`: a workstream archived or unarchived). It missed
/// `missed` pushes, and that subscription has ended. It subscribes again and takes a fresh
/// snapshot. The line has no `seq`: it is not a push on a topic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lagged {
    pub topic: Topic,
    pub missed: u64,
}

#[derive(Serialize, Deserialize)]
struct LaggedData {
    topic: Topic,
    missed: u64,
}

impl Serialize for Lagged {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Line<'a> {
            topic: &'static str,
            data: &'a LaggedData,
        }
        Line {
            topic: LAGGED,
            data: &LaggedData {
                topic: self.topic.clone(),
                missed: self.missed,
            },
        }
        .serialize(serializer)
    }
}

/// Any line the daemon sends, read in one pass: a reply has `id`, a push has `topic`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct ServerLine {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<ApiError>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub seq: Option<u64>,
    #[serde(default)]
    pub data: Option<Value>,
}

/// What a daemon line is.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    Reply(Response),
    Push(Push),
    Lagged(Lagged),
}

impl ServerLine {
    /// Reads one line, without its `\n`.
    pub fn parse(line: &[u8]) -> Result<Incoming, ItemError> {
        crate::error::from_slice::<Self>(line)?.into_incoming()
    }

    /// What the line is. A line that is neither a reply, a push nor a lagged notice is an error,
    /// and closes the connection.
    pub fn into_incoming(self) -> Result<Incoming, ItemError> {
        if let Some(id) = self.id {
            return Ok(Incoming::Reply(Response {
                id,
                outcome: match self.error {
                    Some(error) => Err(error),
                    None => Ok(self.result.unwrap_or(Value::Null)),
                },
            }));
        }
        let Some(topic) = self.topic else {
            return Err(bad_line(None, "a line with neither `id` nor `topic`"));
        };
        let data = self.data.unwrap_or(Value::Null);
        if topic == LAGGED {
            let lagged: LaggedData = from_value(data).map_err(|e| ItemError {
                field: Some(match e.field {
                    Some(field) => format!("data.{field}"),
                    None => "data".to_owned(),
                }),
                ..e
            })?;
            return Ok(Incoming::Lagged(Lagged {
                topic: lagged.topic,
                missed: lagged.missed,
            }));
        }
        let topic = topic
            .parse::<Topic>()
            .map_err(|e| bad_line(Some("topic"), &e.to_string()))?;
        let Some(seq) = self.seq else {
            return Err(bad_line(Some("seq"), "a push without `seq`"));
        };
        Ok(Incoming::Push(Push { topic, seq, data }))
    }
}

fn bad_line(field: Option<&str>, message: &str) -> ItemError {
    ItemError {
        code: crate::error::ErrorCode::InvalidPayload,
        field: field.map(str::to_owned),
        message: message.to_owned(),
    }
}

/// An error answer. `message` is for logs and for armctl; the app never shows it, and words
/// each `code` itself (plan §3.3: all wording is the app's). The [`ErrorDetails`] sit beside
/// them on the wire, each set only for the codes its doc names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ApiError {
    pub code: ApiErrorCode,
    pub message: String,
    #[serde(flatten)]
    pub details: Box<ErrorDetails>,
}

/// What some codes carry besides the message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetails {
    /// `forbidden`: the capability the method needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<Capability>,
    /// `invalid_params`: the field at fault, e.g. `mode.args[1]`; `None` for the params as a
    /// whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `conflict` on settings: the bridge's current revision, when the daemon knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Revision>,
    /// `invalid_settings`: the bridge's problems (SPEC §16.1), as the bridge gave them.
    /// `invalid_params` from a params type's `check()`: each problem at its path in `params`.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub problems: Vec<Problem>,
    /// `unsupported_version`: the API version the daemon speaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<u32>,
    /// `unavailable` after a call to the bridge failed: how it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<CallFailure>,
    /// `unavailable` because of the keyring: what it did. The methods that read, write or
    /// delete a bridge's keyring item may answer it: `bridges.register`, `bridges.update`,
    /// `bridges.edit_connection`, `bridges.regenerate_token`, `bridges.token`, `bridges.remove`,
    /// `bridges.set_enabled` and `bridges.restart`. Read it with [`ApiError::keyring_failure`],
    /// which ignores it under any other code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring: Option<KeyringFailure>,
    /// Only on `unavailable` from `bridges.regenerate_token` when a command's secret
    /// environment values couldn't be preserved. See [`ApiError::regeneration_recovery`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regeneration_recovery: Option<RegenerationRecovery>,
    /// A proposal can no longer use its original bridge. Read with
    /// [`ApiError::bridge_change`] to check the error code too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_change: Option<BridgeChange>,
    /// `conflict` on proposals: each one that isn't as the call expected, with its current
    /// revision and state. A group's approval lists every one that differs.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub conflicts: Vec<ProposalConflict>,
}

/// A proposal as it stands, for a `conflict`: the app reloads it and shows it again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalConflict {
    pub id: ProposalId,
    /// The current revision; `None` for a suggestion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
    /// `sending` when a cancel lost the race with its countdown, `sent` or `failed` when the
    /// daemon learned an unknown's outcome before your answer.
    pub state: StateName,
}

impl ApiError {
    /// Restore reports a conflict. An approval while the bridge is being
    /// removed is unavailable. Other errors do not establish either fact.
    pub fn bridge_change(&self) -> Option<&BridgeChange> {
        match (&self.code, self.details.bridge_change.as_ref()) {
            (ApiErrorCode::Conflict, why) => why,
            (ApiErrorCode::Unavailable, why @ Some(BridgeChange::Removing)) => why,
            _ => None,
        }
    }

    pub fn new(code: ApiErrorCode, message: impl Into<String>) -> Self {
        Self::with(code, message, ErrorDetails::default())
    }

    pub fn with(code: ApiErrorCode, message: impl Into<String>, details: ErrorDetails) -> Self {
        Self {
            code,
            message: message.into(),
            details: Box::new(details),
        }
    }

    /// The connection lacks `needed`.
    pub fn forbidden(method: Method, needed: Capability) -> Self {
        Self::with(
            ApiErrorCode::Forbidden,
            format!("{method} needs the capability {needed}"),
            ErrorDetails {
                capability: Some(needed),
                ..ErrorDetails::default()
            },
        )
    }

    /// Params that don't parse or break a rule, at `path`.
    pub fn invalid_params(path: Option<String>, message: impl Into<String>) -> Self {
        Self::with(
            ApiErrorCode::InvalidParams,
            message,
            ErrorDetails {
                path,
                ..ErrorDetails::default()
            },
        )
    }

    /// A request before an accepted hello.
    pub fn hello_required() -> Self {
        Self::new(ApiErrorCode::HelloRequired, "send hello first")
    }

    /// A hello for another API version.
    pub fn unsupported_version(theirs: u32) -> Self {
        Self::with(
            ApiErrorCode::UnsupportedVersion,
            format!(
                "the client speaks API version {theirs}, the daemon {}",
                super::API_VERSION
            ),
            ErrorDetails {
                api_version: Some(super::API_VERSION),
                ..ErrorDetails::default()
            },
        )
    }

    pub fn unknown_method(method: &str) -> Self {
        Self::new(ApiErrorCode::UnknownMethod, format!("no method `{method}`"))
    }

    /// The keyring couldn't be used: `unavailable`, with what it did.
    pub fn keyring(failure: KeyringFailure, message: impl Into<String>) -> Self {
        Self::with(
            ApiErrorCode::Unavailable,
            message,
            ErrorDetails {
                keyring: Some(failure),
                ..ErrorDetails::default()
            },
        )
    }

    /// What the keyring did, when it is why the call is `unavailable`. Under any other code a
    /// `keyring` is ignored: no daemon sends one there.
    pub fn keyring_failure(&self) -> Option<&KeyringFailure> {
        match self.code {
            ApiErrorCode::Unavailable => self.details.keyring.as_ref(),
            _ => None,
        }
    }

    /// How to recover from a refused token regeneration. Ignore this under any other code.
    pub fn regeneration_recovery(&self) -> Option<&RegenerationRecovery> {
        match self.code {
            ApiErrorCode::Unavailable => self.details.regeneration_recovery.as_ref(),
            _ => None,
        }
    }
}

/// A change to the source of an action. Contains no diagnostic text or account details.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeChange {
    Removed,
    Removing,
    SenderChanged,
    UpgradeReview,
    #[serde(untagged)]
    Other(String),
}

/// What a command bridge needs before its token can be regenerated. The app words
/// these without reading the message or identifying any secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegenerationRecovery {
    /// The item is readable. Re-enter missing secret values with `bridges.update`.
    ReenterSecrets,
    /// Restore the missing or corrupt item. Removing and adding the bridge again
    /// deletes its settings and state.
    RestoreItem,
    /// Advice from a newer daemon.
    #[serde(untagged)]
    Other(String),
}

/// What the keyring did, for an `unavailable` it caused: the app words each, and never reads
/// the message. A value this build doesn't know is kept as it came.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeyringFailure {
    /// No keyring to reach: no session bus, no Secret Service on it, no default store.
    Absent,
    /// It didn't answer in time: waiting on an unlock prompt, or hung.
    NoAnswer,
    /// It answered no: locked, an unlock prompt dismissed, access denied, or an item it won't
    /// take.
    Refused,
    /// The item couldn't be decoded. Regeneration can replace it only if the bridge
    /// needs no secret environment values and the keyring accepts the write.
    Unreadable,
    /// A command variable marked secret has no value in the readable item.
    /// Edit the connection to replace or remove the variable.
    Incomplete,
    /// It failed another way.
    Failed,
    Other(String),
}

impl KeyringFailure {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Absent => "absent",
            Self::NoAnswer => "no_answer",
            Self::Refused => "refused",
            Self::Unreadable => "unreadable",
            Self::Incomplete => "incomplete",
            Self::Failed => "failed",
            Self::Other(value) => value,
        }
    }

    /// Every value but `Other`.
    pub const KNOWN: [Self; 6] = [
        Self::Absent,
        Self::NoAnswer,
        Self::Refused,
        Self::Unreadable,
        Self::Failed,
        Self::Incomplete,
    ];
}

impl fmt::Display for KeyringFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for KeyringFailure {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for KeyringFailure {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::KNOWN
            .into_iter()
            .find(|known| known.as_str() == value)
            .unwrap_or(Self::Other(value)))
    }
}

impl From<ItemError> for ApiError {
    /// A params problem, with its path.
    fn from(error: ItemError) -> Self {
        Self::invalid_params(error.field, error.message)
    }
}

/// An error's code. An unknown one is kept as it came.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ApiErrorCode {
    /// The connection lacks the method's capability; `capability` names it.
    Forbidden,
    /// No such bridge, scope or live event.
    NotFound,
    /// The params don't parse or break a rule; `path` says where.
    InvalidParams,
    /// A settings revision moved on (`revision` is the current one), a bridge id is taken, or a
    /// proposal isn't at the revision or in a state the call needs (`conflicts`),
    /// or a cited event has changed.
    Conflict,
    /// The bridge can't be called now (no hello yet, stopped, blocked), a call to it failed
    /// (`failure` says how), the keyring couldn't be used (`keyring` says what it did),
    /// or regeneration couldn't preserve secrets (`regeneration_recovery` says what to do).
    Unavailable,
    /// The daemon's own fault.
    Internal,
    /// The bridge refused the settings with `422`; `problems` are its own.
    InvalidSettings,
    /// A request other than hello before an accepted hello.
    HelloRequired,
    /// The client speaks another API version; `api_version` is the daemon's. The app says
    /// "restart Armageddon".
    UnsupportedVersion,
    UnknownMethod,
    Other(String),
}

impl ApiErrorCode {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::InvalidParams => "invalid_params",
            Self::Conflict => "conflict",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
            Self::InvalidSettings => "invalid_settings",
            Self::HelloRequired => "hello_required",
            Self::UnsupportedVersion => "unsupported_version",
            Self::UnknownMethod => "unknown_method",
            Self::Other(code) => code,
        }
    }

    /// Every code but `Other`.
    pub const KNOWN: [Self; 10] = [
        Self::Forbidden,
        Self::NotFound,
        Self::InvalidParams,
        Self::Conflict,
        Self::Unavailable,
        Self::Internal,
        Self::InvalidSettings,
        Self::HelloRequired,
        Self::UnsupportedVersion,
        Self::UnknownMethod,
    ];
}

impl fmt::Display for ApiErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ApiErrorCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ApiErrorCode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let code = String::deserialize(deserializer)?;
        Ok(Self::KNOWN
            .into_iter()
            .find(|known| known.as_str() == code)
            .unwrap_or(Self::Other(code)))
    }
}

/// How a call from the daemon to a bridge failed, by name: the bridge client's kinds of error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallFailure {
    /// The connection was refused or couldn't be made: the call never reached it.
    Connect,
    Timeout,
    /// The connection broke mid-call.
    Network,
    /// `401`: the bridge refused the daemon's token.
    Unauthorized,
    /// Another status the call didn't expect.
    Status {
        status: u16,
    },
    /// An answer that isn't what SPEC says.
    Malformed,
    /// An answer over SPEC §18's limit.
    TooLarge,
}

impl CallFailure {
    /// Why a bridge is not answering, in the app and on an armctl line
    /// (DESIGN, Bridge states).
    pub fn words(self) -> String {
        match self {
            Self::Connect => "nothing answers on its port".into(),
            Self::Timeout => "it didn't answer in time".into(),
            Self::Network => "the connection broke".into(),
            Self::Unauthorized => "it refused the token".into(),
            Self::Status { status } => format!("it answered {status}"),
            Self::Malformed => "its answer wasn't valid".into(),
            Self::TooLarge => "its answer was too large".into(),
        }
    }
}

/// Why a line couldn't be read.
#[derive(Debug, thiserror::Error)]
pub enum LineError {
    /// Longer than the cap: the connection closes.
    #[error("a line over {} bytes", MAX_LINE)]
    TooLong,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Reads one line into `buf`, without its `\n`, from a blocking reader: the app's reader
/// thread. `Ok(false)` is a clean end of stream; an end in the middle of a line is an error.
/// `buf` never grows past `cap` bytes: a longer line is [`LineError::TooLong`] as soon as it
/// passes the cap, without reading the rest.
pub fn read_line_capped<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    cap: usize,
) -> Result<bool, LineError> {
    buf.clear();
    loop {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(LineError::Io(e)),
        };
        if chunk.is_empty() {
            return if buf.is_empty() {
                Ok(false)
            } else {
                Err(LineError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the stream ended in the middle of a line",
                )))
            };
        }
        let (taken, newline) = match chunk.iter().position(|&b| b == b'\n') {
            Some(at) => (at, true),
            None => (chunk.len(), false),
        };
        if buf.len().saturating_add(taken) > cap {
            return Err(LineError::TooLong);
        }
        buf.extend_from_slice(chunk.get(..taken).unwrap_or_default());
        reader.consume(taken + usize::from(newline));
        if newline {
            return Ok(true);
        }
    }
}

/// [`read_line_capped`] at [`MAX_LINE`].
pub fn read_line<R: BufRead>(reader: &mut R, buf: &mut Vec<u8>) -> Result<bool, LineError> {
    read_line_capped(reader, buf, MAX_LINE)
}

/// Splits a byte stream into lines with no I/O of its own, for the daemon's async loop:
///
/// ```text
/// loop {
///     while let Some(line) = lines.next_line()? { handle(line) }
///     let n = socket.read(&mut scratch[..lines.spare().min(scratch.len())]).await?;
///     if n == 0 { break }
///     lines.extend(&scratch[..n]);
/// }
/// ```
///
/// Reading at most [`spare`](Self::spare) bytes each time keeps what it holds within the cap
/// and one byte.
#[derive(Debug)]
pub struct LineSplitter {
    buf: Vec<u8>,
    /// Where the next line starts.
    start: usize,
    /// How far from `start` is known to hold no `\n`.
    scanned: usize,
    cap: usize,
}

impl Default for LineSplitter {
    fn default() -> Self {
        Self::with_cap(MAX_LINE)
    }
}

impl LineSplitter {
    pub fn with_cap(cap: usize) -> Self {
        Self {
            buf: Vec::new(),
            start: 0,
            scanned: 0,
            cap,
        }
    }

    /// How many bytes may be read next: enough to finish a line of exactly the cap, and one
    /// more to find out that it is longer. Always at least 1.
    pub fn spare(&self) -> usize {
        let pending = self.buf.len() - self.start;
        (self.cap + 1).saturating_sub(pending).max(1)
    }

    pub fn extend(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole line, without its `\n`; `None` until one has come.
    pub fn next_line(&mut self) -> Result<Option<Vec<u8>>, LineError> {
        let pending = self.buf.get(self.start..).unwrap_or_default();
        let searched = pending.get(self.scanned..).unwrap_or_default();
        match searched.iter().position(|&b| b == b'\n') {
            Some(at) => {
                let len = self.scanned + at;
                if len > self.cap {
                    return Err(LineError::TooLong);
                }
                let line = pending.get(..len).unwrap_or_default().to_vec();
                self.start += len + 1;
                self.scanned = 0;
                Ok(Some(line))
            }
            None => {
                if pending.len() > self.cap {
                    return Err(LineError::TooLong);
                }
                // Keep only the partial line, so the buffer doesn't grow with each line.
                self.buf.drain(..self.start);
                self.start = 0;
                self.scanned = self.buf.len();
                Ok(None)
            }
        }
    }

    /// Bytes held that aren't a whole line yet.
    pub fn pending(&self) -> usize {
        self.buf.len() - self.start
    }
}

/// Why a value couldn't become a line.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    /// It would pass [`MAX_LINE`], which the other side must refuse.
    #[error("a line of {len} bytes, over the {} allowed", MAX_LINE)]
    TooLong { len: usize },
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// `value` as one line, with its `\n`. Refuses what the other side would refuse.
pub fn encode_line<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, EncodeError> {
    encode_line_capped(value, MAX_LINE)
}

/// [`encode_line`] with another cap, for tests.
pub fn encode_line_capped<T: Serialize + ?Sized>(
    value: &T,
    cap: usize,
) -> Result<Vec<u8>, EncodeError> {
    let mut line = serde_json::to_vec(value)?;
    if line.len() > cap {
        return Err(EncodeError::TooLong { len: line.len() });
    }
    line.push(b'\n');
    Ok(line)
}

/// `params` as the method's params type: `null` reads as `{}`.
pub(super) fn params_as<T: DeserializeOwned>(params: Value) -> Result<T, ApiError> {
    let params = match params {
        Value::Null => Value::Object(Map::new()),
        other => other,
    };
    from_value(params).map_err(ApiError::from)
}
