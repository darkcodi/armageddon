//! The methods: each one's name, params, result and the capability it needs, written once in
//! [`methods!`], so the daemon's dispatcher and the app's client read the same table.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::activity::{ActivityPage, ListActivity};
use super::agents::asks::{AnswerPermission, AnswerQuestion, AskRow, GetWaitingAsk};
use super::agents::live::{HandBack, LiveHandover, LiveStarted, OpenLive};
use super::agents::settings::{AgentSettings, GetAgentSettings, PutAgentSettings};
use super::agents::transcript::{Entry, GetTranscript, SendMessage, TranscriptPage};
use super::agents::{
    AgentPage, AgentSession, CompactAgent, GetAgent, ListAgents, RetryAgent, SessionBrief,
    StopAgent,
};
use super::attention::{
    Attention, FinishFirstRun, FocusOn, GetAttention, SetAttention, StartFocus, StopFocus,
};
use super::autonomy::{AppliedAutonomy, ApplyAutonomy, Autonomy, GetAutonomy};
use super::bridges::{
    Bridge, BridgeList, EditConnection, GetBridge, GetBridgeLog, GetSettings, ListBridges, LogPage,
    PutSettings, RegenerateToken, RegisterBridge, RemoveBridge, RestartBridge, RevealToken,
    ScanNow, ScanStarted, SetBridgeEnabled, Settings, TestBridge, TestResult, TokenReveal,
    UpdateBridge,
};
use super::coverage::{CoverageReport, GetCoverage};
use super::dev::{DevPropose, Proposed};
use super::events::{
    EventListPage, EventRow, FoundEvent, GetEvent, ListEvents, RelinkEvent, SearchEvents,
    SearchResult,
};
use super::hello::{ClientHello, HelloResult};
use super::pins::{ListPins, Pin, PinList, PressPin, UnpinPin};
use super::playbooks::{
    CreatePlaybook, DeletePlaybook, GetPlaybook, ListPlaybooks, Playbook, PlaybookList,
    UpdatePlaybook,
};
use super::proposals::{
    AcceptSuggestion, AnswerUnknown, Approve, ApproveGroup, ApproveWorkstream, CancelCountdown,
    DeferProposal, DismissProposal, EditAndApprove, GetProposal, GroupApproved, ListProposals,
    Proposal, ProposalBrief, ProposalPage, RejectProposal, RestoreProposal, SaveDraft,
    SendFeedback,
};
use super::recent::{CheckAction, GetRecent, RecentItem, RecentPage};
use super::rules::{
    AddMemory, AddRule, EditMemory, EditRule, GetMemoryHistory, GetRuleHistory, ListRules, Memory,
    MemoryHistory, RemoveMemory, RemoveRule, Rule, RuleBook, RuleHistory, SetRuleEnabled,
    UndoMemory, UndoRule,
};
use super::search::{SearchHits, SearchQuery};
use super::status::{GetStatus, Status};
use super::tools::{
    GetToolSettings, GetWorkstreamTools, PutToolSettings, SetWorkstreamTools, ToolSettings,
    WorkstreamTools,
};
use super::topics::{Subscribe, Subscribed, Unsubscribe};
use super::wire::{ApiError, Request, params_as};
use super::workstreams::{
    AddCommitment, AddNote, AddWatch, ApproveWorkstreamProposal, Commitment, CreateWorkstream,
    DeleteCommitment, DeleteWorkstream, DiscardWorkstreamProposal, GetTimeline, GetWorkstream,
    ListWorkstreamProposals, ListWorkstreams, MarkShown, MergeWorkstreamProposal, MoveWorkstream,
    Note, SetWorkstreamFolders, SetWorkstreamState, TimelinePage, UpdateCommitment,
    UpdateWorkstream, Workstream, WorkstreamHead, WorkstreamList, WorkstreamProposalList,
};
use crate::settings::SettingsPutReply;

/// What a connection may do (plan §3.3). Granted once, at accept, by the peer check; hello
/// reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Everything you can see. Every client.
    Read,
    /// What sends nothing and changes no rule: scan now, test, restart, enable; defer, reject,
    /// dismiss, restore, feedback, cancel a countdown, drafts, notes, watches, commitments;
    /// workstream CRUD & proposals; relinking events; stop or compact an agent; end focus.
    Operate,
    /// What sends, grants write folder access, or sets what may send: approve, edit and approve,
    /// answer *Did it post?*, autonomy, rules, playbooks, bridges and their secrets, agent
    /// permissions/questions/messages/live/retry/settings, attention/focus/first_run.
    Decide,
}

impl Capability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Operate => "operate",
            Self::Decide => "decide",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A method's params type: it names the method, and what the method answers.
pub trait Call: Serialize + DeserializeOwned {
    const METHOD: Method;
    type Result: Serialize + DeserializeOwned;
}

/// The answer `{}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

macro_rules! methods {
    ($(
        $(#[$doc:meta])*
        $variant:ident = $name:literal, $capability:ident, $params:ty => $result:ty;
    )*) => {
        /// A method of the local API.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Method {
            $($(#[$doc])* $variant,)*
        }

        impl Method {
            /// Every method, in the order of the contract.
            pub const ALL: &'static [Method] = &[$(Method::$variant),*];

            /// Its name on the wire.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Method::$variant => $name,)*
                }
            }

            /// The capability a connection needs to call it. `hello` is `read`, and is the one
            /// method allowed before hello.
            pub const fn capability(self) -> Capability {
                match self {
                    $(Method::$variant => Capability::$capability,)*
                }
            }

            /// The method named `name`, if there is one.
            pub fn parse(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|m| m.as_str() == name)
            }
        }

        $(
            impl Call for $params {
                const METHOD: Method = Method::$variant;
                type Result = $result;
            }
        )*

        /// A request's params, read for the method it names: what the daemon dispatches on.
        #[derive(Clone, Debug, PartialEq)]
        pub enum Params {
            $($variant($params),)*
        }

        impl Params {
            /// Reads `request`'s params as its method's type. An unknown method is
            /// `unknown_method`; params that don't fit are `invalid_params` with their path.
            pub fn parse(request: &Request) -> Result<Self, ApiError> {
                let Some(method) = Method::parse(&request.method) else {
                    return Err(ApiError::unknown_method(&request.method));
                };
                let params = request.params.clone();
                Ok(match method {
                    $(Method::$variant => Params::$variant(params_as(params)?),)*
                })
            }

            /// The params as they go on the wire.
            pub fn to_value(&self) -> Result<serde_json::Value, serde_json::Error> {
                match self {
                    $(Params::$variant(params) => serde_json::to_value(params),)*
                }
            }

            pub fn method(&self) -> Method {
                match self {
                    $(Params::$variant(_) => Method::$variant,)*
                }
            }
        }
    };
}

methods! {
    /// Who the client is and which API version it speaks; the capabilities it was granted.
    Hello = "hello", Read, ClientHello => HelloResult;
    /// The daemon's version, start, folders and counts.
    Status = "status", Read, GetStatus => Status;
    BridgesList = "bridges.list", Read, ListBridges => BridgeList;
    BridgesGet = "bridges.get", Read, GetBridge => Bridge;
    BridgesRegister = "bridges.register", Decide, RegisterBridge => Bridge;
    /// Changes a bridge's name or how it runs, keeping its id and token.
    BridgesUpdate = "bridges.update", Decide, UpdateBridge => Bridge;
    /// Edits only the reviewed registration, with a required comparison token.
    BridgesEditConnection = "bridges.edit_connection", Decide, EditConnection => Empty;
    BridgesSetEnabled = "bridges.set_enabled", Operate, SetBridgeEnabled => Bridge;
    BridgesRegenerateToken = "bridges.regenerate_token", Decide, RegenerateToken => Empty;
    BridgesRemove = "bridges.remove", Decide, RemoveBridge => Empty;
    /// A URL-mode bridge's token, for reveal and copy.
    BridgesToken = "bridges.token", Decide, RevealToken => TokenReveal;
    /// SPEC §9.1's health call, now.
    BridgesTest = "bridges.test", Operate, TestBridge => TestResult;
    /// SPEC §13.4's `scan` request.
    BridgesScanNow = "bridges.scan_now", Operate, ScanNow => ScanStarted;
    BridgesRestart = "bridges.restart", Operate, RestartBridge => Empty;
    /// Older log lines; newer ones come on `bridge_log:<id>`.
    BridgesLog = "bridges.log", Read, GetBridgeLog => LogPage;
    BridgesSettingsGet = "bridges.settings_get", Read, GetSettings => Settings;
    BridgesSettingsPut = "bridges.settings_put", Decide, PutSettings => SettingsPutReply;
    Coverage = "coverage", Read, GetCoverage => CoverageReport;
    EventsList = "events.list", Read, ListEvents => EventListPage;
    EventsSearch = "events.search", Read, SearchEvents => SearchResult;
    EventsGet = "events.get", Read, GetEvent => FoundEvent;
    EventsRelink = "events.relink", Operate, RelinkEvent => EventRow;
    Subscribe = "subscribe", Read, Subscribe => Subscribed;
    Unsubscribe = "unsubscribe", Read, Unsubscribe => Empty;

    // Workstreams, commitments, and categorizer proposals.
    WorkstreamsList = "workstreams.list", Read, ListWorkstreams => WorkstreamList;
    WorkstreamsGet = "workstreams.get", Read, GetWorkstream => Workstream;
    WorkstreamsTimeline = "workstreams.timeline", Read, GetTimeline => TimelinePage;
    WorkstreamsNote = "workstreams.note", Operate, AddNote => Note;
    WorkstreamsWatch = "workstreams.watch", Operate, AddWatch => super::proposals::Watch;
    WorkstreamsMarkShown = "workstreams.mark_shown", Operate, MarkShown => Empty;
    WorkstreamsCreate = "workstreams.create", Operate, CreateWorkstream => WorkstreamHead;
    WorkstreamsUpdate = "workstreams.update", Operate, UpdateWorkstream => WorkstreamHead;
    WorkstreamsDelete = "workstreams.delete", Operate, DeleteWorkstream => Empty;
    WorkstreamsSetFolders = "workstreams.set_folders", Decide, SetWorkstreamFolders => WorkstreamHead;
    WorkstreamsToolsGet = "workstreams.tools_get", Read, GetWorkstreamTools => WorkstreamTools;
    WorkstreamsToolsSet = "workstreams.tools_set", Decide, SetWorkstreamTools => WorkstreamTools;
    WorkstreamsSetState = "workstreams.set_state", Operate, SetWorkstreamState => WorkstreamHead;
    /// Moves only the head the person saw: a changed one answers `conflict`.
    WorkstreamsMove = "workstreams.move", Operate, MoveWorkstream => WorkstreamHead;
    CommitmentsAdd = "commitments.add", Operate, AddCommitment => Commitment;
    CommitmentsUpdate = "commitments.update", Operate, UpdateCommitment => Commitment;
    CommitmentsDelete = "commitments.delete", Operate, DeleteCommitment => Empty;
    WorkstreamProposalsList = "workstream_proposals.list", Read, ListWorkstreamProposals => WorkstreamProposalList;
    WorkstreamProposalsApprove = "workstream_proposals.approve", Operate, ApproveWorkstreamProposal => WorkstreamHead;
    WorkstreamProposalsMerge = "workstream_proposals.merge", Operate, MergeWorkstreamProposal => WorkstreamHead;
    WorkstreamProposalsDiscard = "workstream_proposals.discard", Operate, DiscardWorkstreamProposal => Empty;

    // Proposals and autonomy.
    ProposalsGet = "proposals.get", Read, GetProposal => Proposal;
    ProposalsList = "proposals.list", Read, ListProposals => ProposalPage;
    ActivityList = "activity.list", Read, ListActivity => ActivityPage;
    AutonomyGet = "autonomy.get", Read, GetAutonomy => Autonomy;
    BridgesRecent = "bridges.recent", Read, GetRecent => RecentPage;
    ProposalsDefer = "proposals.defer", Operate, DeferProposal => ProposalBrief;
    ProposalsReject = "proposals.reject", Operate, RejectProposal => ProposalBrief;
    ProposalsDismiss = "proposals.dismiss", Operate, DismissProposal => ProposalBrief;
    ProposalsRestore = "proposals.restore", Operate, RestoreProposal => ProposalBrief;
    ProposalsFeedback = "proposals.feedback", Operate, SendFeedback => Empty;
    ProposalsCancelCountdown = "proposals.cancel_countdown", Operate, CancelCountdown => ProposalBrief;
    ProposalsSaveDraft = "proposals.save_draft", Operate, SaveDraft => ProposalBrief;
    /// Asks the bridge for an action's outcome now; never sends it again.
    BridgesCheckAction = "bridges.check_action", Operate, CheckAction => RecentItem;
    /// Served only by a daemon started with `--dev`; any other answers `unknown_method`.
    DevPropose = "dev.propose", Operate, DevPropose => Proposed;
    ProposalsApprove = "proposals.approve", Decide, Approve => ProposalBrief;
    ProposalsEditAndApprove = "proposals.edit_and_approve", Decide, EditAndApprove => ProposalBrief;
    ProposalsApproveGroup = "proposals.approve_group", Decide, ApproveGroup => GroupApproved;
    /// Requires the entire reviewed workstream. Never substitute `approve_group`.
    ProposalsApproveWorkstream = "proposals.approve_workstream", Decide, ApproveWorkstream => GroupApproved;
    ProposalsAnswerUnknown = "proposals.answer_unknown", Decide, AnswerUnknown => ProposalBrief;
    /// Runs a suggestion.
    SuggestionsAccept = "suggestions.accept", Decide, AcceptSuggestion => ProposalBrief;
    /// Change one level or remove an override at a specific revision.
    AutonomyApply = "autonomy.apply", Decide, ApplyAutonomy => AppliedAutonomy;

    // Agents: categorizer, workstream leads, and subagents.
    AgentsList = "agents.list", Read, ListAgents => AgentPage;
    AgentsGet = "agents.get", Read, GetAgent => AgentSession;
    AgentsWaiting = "agents.waiting", Read, GetWaitingAsk => AskRow;
    AgentsTranscript = "agents.transcript", Read, GetTranscript => TranscriptPage;
    AgentsSettingsGet = "agents.settings_get", Read, GetAgentSettings => AgentSettings;
    /// Only lessens what an agent does, as cancelling a countdown does.
    AgentsStop = "agents.stop", Operate, StopAgent => SessionBrief;
    AgentsCompact = "agents.compact", Operate, CompactAgent => SessionBrief;
    AgentsAnswerPermission = "agents.answer_permission", Decide, AnswerPermission => AskRow;
    AgentsAnswerQuestion = "agents.answer_question", Decide, AnswerQuestion => AskRow;
    AgentsMessage = "agents.message", Decide, SendMessage => Entry;
    AgentsOpenLive = "agents.open_live", Decide, OpenLive => LiveHandover;
    AgentsLiveStarted = "agents.live_started", Decide, LiveStarted => Empty;
    AgentsHandBack = "agents.hand_back", Decide, HandBack => SessionBrief;
    AgentsRetry = "agents.retry", Decide, RetryAgent => SessionBrief;
    AgentsSettingsPut = "agents.settings_put", Decide, PutAgentSettings => AgentSettings;
    ToolsSettingsGet = "tools.settings_get", Read, GetToolSettings => ToolSettings;
    ToolsSettingsPut = "tools.settings_put", Decide, PutToolSettings => ToolSettings;

    // Search & attention.
    Search = "search.query", Read, SearchQuery => SearchHits;
    AttentionGet = "attention.get", Read, GetAttention => Attention;
    FocusStop = "focus.stop", Operate, StopFocus => Empty;
    FocusStart = "focus.start", Decide, StartFocus => FocusOn;
    AttentionSet = "attention.set", Decide, SetAttention => Attention;
    FirstRunDone = "first_run.done", Decide, FinishFirstRun => Empty;

    // Pins.
    PinsList = "pins.list", Read, ListPins => PinList;
    PinsUnpin = "pins.unpin", Operate, UnpinPin => Empty;
    PinsPress = "pins.press", Decide, PressPin => Pin;

    // Rules and memory.
    RulesList = "rules.list", Read, ListRules => RuleBook;
    RulesHistory = "rules.history", Read, GetRuleHistory => RuleHistory;
    RulesAdd = "rules.add", Decide, AddRule => Rule;
    RulesEdit = "rules.edit", Decide, EditRule => Rule;
    RulesSetEnabled = "rules.set_enabled", Decide, SetRuleEnabled => Rule;
    RulesRemove = "rules.remove", Decide, RemoveRule => Rule;
    RulesUndo = "rules.undo", Decide, UndoRule => Rule;
    MemoriesHistory = "memories.history", Read, GetMemoryHistory => MemoryHistory;
    MemoriesAdd = "memories.add", Decide, AddMemory => Memory;
    MemoriesEdit = "memories.edit", Decide, EditMemory => Memory;
    MemoriesRemove = "memories.remove", Decide, RemoveMemory => Memory;
    MemoriesUndo = "memories.undo", Decide, UndoMemory => Memory;

    // Plain-English playbooks.
    PlaybooksList = "playbooks.list", Read, ListPlaybooks => PlaybookList;
    PlaybooksGet = "playbooks.get", Read, GetPlaybook => Playbook;
    PlaybooksCreate = "playbooks.create", Decide, CreatePlaybook => Playbook;
    PlaybooksUpdate = "playbooks.update", Decide, UpdatePlaybook => Playbook;
    PlaybooksDelete = "playbooks.delete", Decide, DeletePlaybook => Empty;
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
