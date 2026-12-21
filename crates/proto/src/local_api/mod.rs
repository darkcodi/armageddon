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
//! **Types.** Times are RFC 3339 [`Timestamp`](crate::Timestamp)s, ids are proto's checked ids,
//! and unknown fields are ignored, as in the bridge protocol. The examples both sides build
//! against are in `fixtures/local_api/`.

pub mod activity;
pub mod agents;
pub mod attention;
pub mod autonomy;
pub mod bounds;
pub mod bridges;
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
pub mod tools;
pub mod topics;
pub mod wire;
pub mod workstreams;

pub use activity::{ActivityFilter, ActivityItem, ActivityPage, Happened, ListActivity};
pub use agents::{
    AgentList, AgentSession, AgentsChange, CompactAgent, SessionBrief, SessionChange, SessionState,
};
pub use attention::{Attention, BreakThrough, ClockTime, FocusOn, Show};
pub use autonomy::{Autonomy, Level};
pub use bounds::gist;
pub use bridges::{
    ActionKindFacts, Bridge, BridgeLine, BridgeStatus, BridgeToken, BuiltinBridge, DaemonEvent,
    DaemonLine, Event, HelloFacts, HelloRefused, LogLevel, LogLine, Mode, NewMode,
    RequestKindFacts,
};
pub use coverage::{ScopeCoverage, ScopeHealth, ScopeSummary, Segment};
pub use events::{
    EventCatStatus, EventListPage, EventRow, EventStatusFilter, FoundEvent, ListEvents, RelinkEvent,
};
pub use hello::{ClientHello, ClientKind, DecideRefused, HelloResult};
pub use ids::{
    ActivityId, AskId, CommitmentId, Cursor, LiveId, MemoryId, ModelName, NoteId, PinId,
    PlaybookId, ProposalId, RuleId, SessionId, WatchId, WorkstreamId, WorkstreamProposalId,
};
pub use inbox::{
    AskedKind, Behind, HealthKind, Inbox, InboxChange, Lag, Notice, NoticeKind, Summary,
};
pub use method::{Call, Capability, Empty, Method, Params};
pub use playbooks::{
    CreatePlaybook, DeletePlaybook, GetPlaybook, ListPlaybooks, MAX_PLAYBOOK_PROMPT_CHARS,
    Playbook, PlaybookAutonomy, PlaybookBudget, PlaybookList, PlaybookPreset, UpdatePlaybook,
    builtin_presets,
};
pub use proposals::{
    ActionBrief, ActionDetail, AgentKind, Approval, Approver, Author, Cause, Context, Packet,
    PlaybookRef, PreconditionDisplay, Proposal, ProposalBrief, ProposalOrigin, ProposalState,
    Provenance, StateName, SubagentCapability, Suggestion, UnlinkEvent, What,
};
pub use recent::RecentItem;
pub use tools::{
    BuiltinToolSetting, ConfigurableTool, DiscoveredMcpServer, GetToolSettings, GetWorkstreamTools,
    McpServerSetting, McpTransport, PutToolSettings, SetWorkstreamTools, ToolMode, ToolPolicy,
    ToolPolicyOverride, ToolSettings, WorkstreamTools,
};
pub use topics::{
    BridgesChange, CoverageChange, HomeChange, PushData, Snapshot, Subscribed, Topic,
    WorkstreamsChange,
};
pub use wire::{
    ApiError, ApiErrorCode, CallFailure, ErrorDetails, Incoming, KeyringFailure, Lagged, LineError,
    LineSplitter, MAX_LINE, ProposalConflict, Push, RegenerationRecovery, Request, Response,
    ServerLine, encode_line, read_line, read_line_capped,
};
pub use workstreams::{
    ApproveWorkstreamProposal, DeleteCommitment, DeleteWorkstream, DiscardWorkstreamProposal,
    ListWorkstreamProposals, MergeWorkstreamProposal, SetWorkstreamFolders, UpdateCommitment,
    UpdateWorkstream, Workstream, WorkstreamHead, WorkstreamList, WorkstreamProposal,
    WorkstreamProposalList, WorkstreamState,
};

/// The version of this API. The app and the daemon ship together, so `hello` refuses any other.
pub const API_VERSION: u32 = 1;
