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
//! names and ids, which the app words; the daemon's own log lines are events. An error's
//! `message` is for logs and `armctl`; the app words each `code` itself. The free text that
//! does cross is someone else's, passed on as it came, and the app shows it as theirs, never as
//! its own words:
//!
//! - **the bridges' and the sources'**: a state's `message`, scope and action labels, a `422`'s
//!   problems, a bridge's log lines, events and objects, an outcome's error, a workstream's or a
//!   link's title taken from a ticket or an MR;
//! - **the OS's**: its words for a failed spawn;
//! - **the person's own**: notes, commitments, a reject's reason, feedback, an edited payload, a
//!   rule's name, a workstream's title;
//! - **agent text**, from an agent or a playbook: a proposal's [`Packet`] and payload, a
//!   suggestion's goal and a suggested rule's name, a chart's title, a pin's title and blocks
//!   ([`pins`]); and from a session
//!   ([`agents`]): its words, its summary, why it failed in its own words, its tool calls'
//!   input, the diffs it made, the calls it asks to make and the questions it asks. The app
//!   shows it as data, attributed to who prepared it, never in its own voice.
//!
//! **Types.** Times are RFC 3339 [`Timestamp`](crate::Timestamp)s, ids are proto's checked ids,
//! and unknown fields are ignored, as in the bridge protocol. The examples both sides build
//! against are in `fixtures/local_api/`.

pub mod activity;
pub mod agents;
pub mod attention;
pub mod autonomy;
pub mod bounds;
pub mod bridges;
pub mod briefings;
pub mod coverage;
pub mod dev;
pub mod events;
pub mod hello;
pub mod ids;
pub mod inbox;
pub mod method;
pub mod paths;
pub mod pins;
pub mod playbooks;
pub mod proposals;
pub mod recent;
pub mod rules;
pub mod search;
pub mod status;
pub mod topics;
pub mod triage;
pub mod wire;
pub mod workstreams;

pub use activity::{ActivityItem, Happened, Lag};
pub use agents::{
    AgentList, AgentSession, AgentsChange, SessionBrief, SessionChange, SessionState,
};
pub use attention::{Attention, BreakThrough, ClockTime, FocusOn, Show};
pub use autonomy::{Autonomy, Level};
pub use bounds::gist;
pub use bridges::{
    ActionKindFacts, Bridge, BridgeLine, BridgeStatus, BridgeToken, BuiltinBridge, DaemonEvent,
    DaemonLine, Event, HelloFacts, HelloRefused, LogLevel, LogLine, Mode, NewMode,
    RequestKindFacts,
};
pub use briefings::{Briefing, BriefingKind, BriefingsDue};
pub use coverage::{ScopeCoverage, ScopeHealth, ScopeSummary, Segment};
pub use hello::{ClientHello, ClientKind, DecideRefused, HelloResult};
pub use ids::{
    ActivityId, AskId, CoderMappingId, CommitmentId, Cursor, DeferralId, IncidentMappingId, LiveId,
    MemoryId, ModelName, NoteId, PinId, PlaybookId, ProposalId, ReviewMappingId, RuleId, SessionId,
    WatchId, WorkstreamId,
};
pub use inbox::{AskedKind, Behind, HealthKind, Inbox, InboxChange, Notice, NoticeKind, Summary};
pub use method::{Call, Capability, Empty, Method, Params};
pub use playbooks::{
    CreatePlaybook, DeletePlaybook, GetPlaybook, ListPlaybooks, Playbook, PlaybookBudget,
    PlaybookList, PlaybookPreset, UpdatePlaybook, builtin_presets,
};
pub use proposals::{
    ActionBrief, ActionDetail, AgentRole, Approval, Approver, Cause, Context,
    MAX_PROPOSAL_RECHECKS, Packet, PreconditionDisplay, Proposal, ProposalBrief, ProposalState,
    Provenance, StateName, Suggestion, What,
};
pub use recent::RecentItem;
pub use topics::{
    BridgesChange, CoverageChange, PushData, Snapshot, Subscribed, Topic, WorkstreamsChange,
};
pub use triage::{
    DismissTriageEvent, EventRef, EventTriage, EventTriageDetail, GetEventTriage, ListTriageEvents,
    NeedsYouEvent, ReplayComparison, ReplayContext, ReplaySelection, ReplayTriage,
    ReplayTriageResult, TriageEventList, TriageEventRow, TriageOutcome, WorkstreamDecision,
};
pub use wire::{
    ApiError, ApiErrorCode, CallFailure, ErrorDetails, Incoming, KeyringFailure, Lagged, LineError,
    LineSplitter, MAX_LINE, ProposalConflict, Push, RegenerationRecovery, Request, Response,
    ServerLine, encode_line, read_line, read_line_capped,
};
pub use workstreams::{Workstream, WorkstreamHead, WorkstreamList, WorkstreamState};

/// The version of this API. The app and the daemon ship together, so `hello` refuses any other.
pub const API_VERSION: u32 = 1;
