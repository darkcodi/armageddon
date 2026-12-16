//! The local API between the daemon and its clients, the app and `armctl` (plan §3.3). It is
//! private: it changes with the app and the daemon, which ship together, and has no schemas.
//!
//! - **Framing** ([`wire`]): newline-delimited JSON on the Unix socket, at most [`MAX_LINE`]
//!   bytes a line; a longer line closes the connection.
//! - **`hello` first** ([`hello`]): the client says what it is and which [`API_VERSION`] it
//!   speaks, and learns the capabilities its connection was granted. Any other request before
//!   it is `hello_required`; another version is `unsupported_version`.
//! - **Calls** ([`method`]): `{id, method, params}`, answered by `{id, result}` or
//!   `{id, error: {code, message, …}}`. Each [`Method`] has its params type, its result type
//!   and the [`Capability`] it needs, in one table.
//! - **Subscriptions** ([`topics`]): `subscribe` answers a snapshot and its `seq`; then pushes
//!   `{topic, seq, data}`, `seq` rising by one per push; a subscriber more than 1,024 pushes
//!   behind gets `lagged` and its subscription ends.
//!
//! **Wording.** No sentence of the daemon's crosses this API: only states, numbers, times,
//! names and ids, which the app words; the daemon's own log lines are events. The free text is
//! the bridges' own, passed on as it came (a state's `message`, scope and action labels, a
//! `422`'s problems, a bridge's log lines), and the OS's words for a failed spawn. An error's
//! `message` is for logs and `armctl`; the app words each `code` itself.
//!
//! **Types.** Times are RFC 3339 [`Timestamp`](crate::Timestamp)s, ids are proto's checked ids,
//! and unknown fields are ignored, as in the bridge protocol. The examples both sides build
//! against are in `fixtures/local_api/`.

pub mod bridges;
pub mod coverage;
pub mod events;
pub mod hello;
pub mod method;
pub mod paths;
pub mod status;
pub mod topics;
pub mod wire;

pub use bridges::{
    ActionKindFacts, Bridge, BridgeLine, BridgeStatus, BridgeToken, DaemonEvent, DaemonLine, Event,
    HelloFacts, LogLevel, LogLine, Mode, NewMode, RequestKindFacts,
};
pub use coverage::{ScopeCoverage, ScopeHealth, ScopeSummary, Segment};
pub use hello::{ClientHello, ClientKind, DecideRefused, HelloResult};
pub use method::{Call, Capability, Empty, Method, Params};
pub use topics::{BridgesChange, CoverageChange, PushData, Snapshot, Subscribed, Topic};
pub use wire::{
    ApiError, ApiErrorCode, CallFailure, ErrorDetails, Incoming, Lagged, LineError, LineSplitter,
    MAX_LINE, Push, Request, Response, ServerLine, encode_line, read_line, read_line_capped,
};

/// The version of this API. The app and the daemon ship together, so `hello` refuses any other.
pub const API_VERSION: u32 = 1;
