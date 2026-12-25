//! Value types shared across the desktop and its embedded coordinator.
use armageddon_agents::mcp::catalogue::{Choice, GuidelineRole};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::BTreeMap};
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Registration {
    pub mode: BridgeMode,
    pub scan: Option<armageddon_proto::RequestId>,
    pub hello: Option<armageddon_proto::Hello>,
    pub reports: BTreeMap<String, armageddon_proto::scans::LastReport>,
    pub complete: BTreeMap<String, armageddon_proto::Timestamp>,
    /// The person saved settings since the bridge last signed in, so it may have no places left.
    pub edited: bool,
    #[serde(skip)]
    pub settings: Option<armageddon_proto::SettingsGet>,
    #[serde(skip)]
    pub online: bool,
    /// When the bridge begins the next scan of each place. A bridge that starts again has
    /// forgotten it, and scans at once.
    #[serde(skip)]
    pub next: BTreeMap<String, Time>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeMode {
    Builtin(Source),
    #[default]
    Command,
    Url,
}

pub type Id = u64; // 0 is reserved for the Hat or a new record.
pub type Time = i64; // Unix seconds, UTC
pub fn now() -> Time {
    chrono::Utc::now().timestamp()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    #[default]
    GitLab,
    Slack,
    Jira,
    Sentry,
    Splunk,
    // Historical events and routing corrections can outlive a retired bridge.
    #[serde(alias = "Custom")]
    Archived,
    Protocol,
}
impl Source {
    pub const BUILT_INS: [Self; 5] = [
        Self::GitLab,
        Self::Slack,
        Self::Jira,
        Self::Sentry,
        Self::Splunk,
    ];
    pub fn needs_token(self) -> bool {
        !matches!(self, Self::Slack | Self::Archived)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::GitLab => "GitLab",
            Self::Slack => "Slack",
            Self::Jira => "Jira",
            Self::Sentry => "Sentry",
            Self::Splunk => "Splunk",
            Self::Archived => "Archived",
            Self::Protocol => "Custom bridge",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Policy {
    Never,
    #[default]
    Ask,
    Countdown(u32),
    Always,
}

/// Earlier versions didn't note it. `recover` settles for the latest revision.
fn unknown() -> u64 {
    u64::MAX
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wire: Option<Box<Registration>>,
    pub id: Id,
    pub source: Source,
    pub name: String,
    pub address: String,
    pub username: String,    // Jira email, Splunk etc if needed
    pub scopes: Vec<String>, // project paths / channel IDs / name=SPL
    pub mentions: bool,
    pub dms: bool,
    pub interval: u32, // minutes
    pub enabled: bool,
    pub policies: BTreeMap<String, Policy>,
    pub account: String,
    pub last_scan: Time,
    pub status: String,
    pub revision: u64,
    /// The revision that came with its present address. What you approved before was meant
    /// for another place.
    #[serde(default = "unknown")]
    pub moved: u64,
    pub credential: String, // opaque keyring reference only
    pub watches: BTreeMap<String, crate::scans::Watch>,
    pub coverage: Vec<Coverage>,
    /// What it brings from before it was connected.
    pub history: crate::history::History,
    pub actions: Vec<String>,
    pub reads: Vec<String>,
}

impl Connection {
    /// Effective policy for an operation kind. Requests default to [`Policy::Always`];
    /// actions default to [`Policy::Ask`].
    pub fn policy(&self, kind: &str, read: bool) -> Policy {
        self.policies
            .get(kind)
            .copied()
            .unwrap_or(if read { Policy::Always } else { Policy::Ask })
    }

    // The registration mode is local, unlike a provider's self-reported name or system.
    pub fn builtin(&self) -> Option<Source> {
        match self.wire.as_ref().map(|w| w.mode) {
            Some(BridgeMode::Builtin(source)) => Some(source),
            None if Source::BUILT_INS.contains(&self.source) => Some(self.source),
            _ => None,
        }
    }

    pub fn condition(&self, at: Time) -> Condition {
        use crate::scans::Health;
        use armageddon_proto::BridgeState;
        let state = self
            .wire
            .as_ref()
            .and_then(|w| w.hello.as_ref())
            .map(|h| h.state);
        let watched = |health| {
            self.watches
                .iter()
                .any(|(scope, w)| self.watch_health(scope, w, at) == health)
        };
        let status = self.status.as_str();
        if !self.enabled {
            if status == OTHER_ACCOUNT {
                Condition::OtherAccount
            } else if self.wire.is_some() || status == "Paused" {
                Condition::Paused
            } else {
                Condition::Reconnect
            }
        } else if status == "Starting bridge…" {
            Condition::Starting
        } else if self.wire.as_ref().is_some_and(|w| !w.online) {
            Condition::Offline
        } else if state == Some(BridgeState::NeedsSettings) {
            Condition::NeedsSettings
        } else if state == Some(BridgeState::Error) {
            Condition::Offline
        } else if watched(Health::Broken) {
            Condition::Failed
        } else if watched(Health::Stale) {
            Condition::Behind
        } else if state == Some(BridgeState::Degraded) {
            Condition::Limited
        } else if status.starts_with("Catching up") {
            Condition::CatchingUp
        } else if status.starts_with("Complete")
            || self.wire.is_some() && matches!(status, "Ready" | "Settings saved" | SCAN_FAILED)
        {
            Condition::Connected
        } else if status == "Scanning…" {
            Condition::Scanning
        } else if status == "Ready" {
            Condition::Ready
        } else {
            Condition::Attention
        }
    }
}

/// The status of a bridge that signed in as somebody else, which stops it.
pub const OTHER_ACCOUNT: &str = "Account or system changed. Register a separate bridge.";
/// The status after a scan that you asked for and that took too long. The bridge goes on by itself.
pub const SCAN_FAILED: &str = "Scan failed";

/// How a bridge is doing. Its page and the sidebar both go by this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Paused,
    /// A connection from an earlier version, which the update paused.
    Reconnect,
    OtherAccount,
    Starting,
    Offline,
    /// Usually a refused token.
    NeedsSettings,
    Failed,
    Behind,
    /// Works, but slowed down by the service.
    Limited,
    CatchingUp,
    Scanning,
    Connected,
    Ready,
    Attention,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Coverage {
    pub window: Option<crate::scans::Window>,
    pub partial: bool,
    pub scope: String,
    pub at: Time,
    pub count: usize,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Delivery {
    pub key: String, // provider-unique delivery identifier, stable on replay
    pub scope: String,
    pub title: String,
    pub body: String,
    pub url: String,
    pub at: Time,
    pub urgent: bool,
    pub target: serde_json::Value, // opaque, provider-specific action context
}
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub account: String,
    pub deliveries: Vec<Delivery>,
    pub coverage: Vec<Coverage>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: Id,
    pub connection: Id,
    pub source: Source,
    pub data: Shared<Delivery>,
    pub received: Time,
    /// Workspace sequence of the last provider replacement of this key.
    #[serde(default)]
    pub changed: Id,
    /// When this event was last read with another commit, and with another status: the workspace
    /// sequence, and what it said before.
    #[serde(default)]
    pub moved: [Option<(Id, String)>; 2],
    /// The earlier comments of its thread that somebody has edited since, each with the workspace
    /// sequence of the last time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reworded: Vec<(Id, String)>,
    pub links: Vec<Id>,
    pub pending: bool,
    pub revision: u64,
    /// Manual removals are exclusions for this delivery, not global routing rules.
    #[serde(default)]
    pub removed_links: Vec<Id>,
    /// Only an import has brought this. It is old, however late it came.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
}
impl Event {
    /// Its time in lists of the newest: when it came, or when it happened if an import has
    /// brought it.
    pub fn arrived(&self) -> Time {
        if self.imported {
            self.data.at.min(self.received)
        } else {
            self.received
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: Id,
    pub name: String,
    pub archived: bool,
    /// The group that the sidebar shows it in. Empty for none. A group is there while one of
    /// its workstreams is active.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// Legacy repository selection, never a grant to edit the working tree.
    pub folder: String,
    #[serde(default)]
    pub folders: Vec<String>,
    #[serde(default)]
    pub overrides: BTreeMap<String, Policy>,
    #[serde(default)]
    pub pins: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub promises: Vec<serde_json::Value>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub lead_session: Option<LeadSession>,
    /// A session that got its last turn before this no longer has the notes as they are: the
    /// person has changed one, or Claude Code has compacted the session.
    #[serde(default)]
    pub notes_from: Id,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LeadSession {
    pub id: uuid::Uuid,
    /// Workspace snapshot supplied at the start of the last accepted turn.
    pub through: Id,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: Id,
    pub stream: Id,
    pub at: Time,
    pub author: String,
    pub text: String,
    pub events: Vec<Id>,
    pub proposal: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<Ask>,
}
/// The author of what an agent notes in its workstream, for later turns.
pub const NOTE: &str = "Note";
/// How many of the latest notes an agent gets at once.
pub const NOTES: usize = 50;
/// How long a note can be, for the agents and the person.
pub const NOTE_CHARS: usize = 4000;
/// What a question has besides its text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ask {
    /// The text lists them too, for the agents and the chat.
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub state: Asked,
}
/// Where a question stands. It stays open until it is answered itself or its Lead closes it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Asked {
    Open,
    /// Also every question that was stored without a state.
    #[default]
    Answered,
    Replaced,
    /// With the reason.
    Withdrawn(String),
    /// By the person, without an answer. The number tells a Lead's turns whether it is news.
    Dismissed(Id),
}
/// How the choices of a question read below it.
pub fn choice_list(choices: &[Choice]) -> String {
    let line = |c: &Choice| {
        let detail = c.detail.as_deref().unwrap_or_default();
        format!("\n• {} {detail}", c.title)
    };
    choices.iter().map(line).collect()
}
impl Message {
    pub fn choices(&self) -> &[Choice] {
        self.ask.as_ref().map_or(&[], |a| &a.choices)
    }
    /// What it asks, without the list of choices.
    pub fn question(&self) -> &str {
        let list = choice_list(self.choices());
        self.text.strip_suffix(&list).unwrap_or(&self.text)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Batch {
    pub id: Id,
    pub at: Time,
    pub decisions: Vec<Routing>,
    #[serde(default)]
    pub cached: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    pub event: Id,
    pub links: Vec<Id>,
    pub propose: String,
    /// The group of the new workstream that `propose` names. Empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    pub reason: String,
    pub proposal: Option<Id>,
    // Transient model key and snapshot version. Batches retain the resolved
    // proposal id and title even if a proposal is later changed or merged.
    #[serde(skip_serializing, default)]
    pub proposal_key: String,
    #[serde(skip)]
    pub event_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_group: Option<Id>,
    #[serde(skip)]
    pub learned: Option<Box<crate::splunk::Pattern>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingStream {
    pub key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    pub snippets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Id>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub total_events: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Correction {
    pub source: Source,
    pub title: String,
    pub removed: Vec<Id>,
    pub links: Vec<Id>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuidelineScope {
    pub lead: bool,
    pub subagents: bool,
    pub sorting_hat: bool,
}

impl Default for GuidelineScope {
    fn default() -> Self {
        Self::lead_and_subagents()
    }
}

impl GuidelineScope {
    pub const fn all() -> Self {
        Self {
            lead: true,
            subagents: true,
            sorting_hat: true,
        }
    }

    pub const fn lead_and_subagents() -> Self {
        Self {
            lead: true,
            subagents: true,
            sorting_hat: false,
        }
    }

    #[cfg(test)]
    pub const fn lead_only() -> Self {
        Self {
            lead: true,
            subagents: false,
            sorting_hat: false,
        }
    }

    #[cfg(test)]
    pub const fn subagents_only() -> Self {
        Self {
            lead: false,
            subagents: true,
            sorting_hat: false,
        }
    }

    pub const fn sorting_hat() -> Self {
        Self {
            lead: false,
            subagents: false,
            sorting_hat: true,
        }
    }

    pub const fn from_legacy_sorting(sorting: Option<bool>) -> Self {
        match sorting {
            None => Self::all(),
            Some(false) => Self::lead_and_subagents(),
            Some(true) => Self::sorting_hat(),
        }
    }

    pub fn of(roles: &[GuidelineRole]) -> Self {
        Self {
            lead: roles.contains(&GuidelineRole::Lead),
            subagents: roles.contains(&GuidelineRole::Subagents),
            sorting_hat: roles.contains(&GuidelineRole::SortingHat),
        }
    }

    pub fn roles(self) -> Vec<GuidelineRole> {
        let mut roles = Vec::with_capacity(3);
        if self.lead {
            roles.push(GuidelineRole::Lead);
        }
        if self.subagents {
            roles.push(GuidelineRole::Subagents);
        }
        if self.sorting_hat {
            roles.push(GuidelineRole::SortingHat);
        }
        roles
    }

    pub const fn is_empty(self) -> bool {
        !self.lead && !self.subagents && !self.sorting_hat
    }

    pub fn matches_role(self, role: &str) -> bool {
        match role {
            "Lead" => self.lead,
            "Subagent" => self.subagents,
            "Sort" | "Hat" | "Discover" => self.sorting_hat,
            _ => false,
        }
    }

    pub fn summary(self) -> String {
        if self.lead && self.subagents && self.sorting_hat {
            return "All".into();
        }
        let mut parts = Vec::with_capacity(3);
        if self.lead {
            parts.push("Lead");
        }
        if self.subagents {
            parts.push("Subagents");
        }
        if self.sorting_hat {
            parts.push("Sorting Hat");
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Guideline {
    pub scope: GuidelineScope,
    pub id: Id,
    pub name: String,
    pub text: String,
    pub revision: u64,
}

impl Guideline {
    pub fn display_name(&self) -> std::borrow::Cow<'_, str> {
        let name = self.name.trim();
        if !name.is_empty() {
            std::borrow::Cow::Borrowed(name)
        } else {
            std::borrow::Cow::Owned(format!("Guideline {}", self.id))
        }
    }
}

impl<'de> Deserialize<'de> for Guideline {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            scope: Option<GuidelineScope>,
            #[serde(default)]
            sorting: Option<bool>,
            id: Id,
            #[serde(default)]
            name: String,
            text: String,
            revision: u64,
        }
        let raw = Raw::deserialize(deserializer)?;
        let scope = raw
            .scope
            .unwrap_or_else(|| GuidelineScope::from_legacy_sorting(raw.sorting));
        Ok(Self {
            scope,
            id: raw.id,
            name: raw.name,
            text: raw.text,
            revision: raw.revision,
        })
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Action {
    pub event: Id,
    pub depends_on: Vec<Id>,
    /// Last workspace sequence visible when the Lead began drafting.
    #[serde(skip)]
    pub observed: Option<Id>,
    #[serde(skip)]
    pub aim: Aim,
    pub kind: String,
    pub body: String,
} // body = new text, assignee, reaction, status, etc. Target always derived from event or aim.

/// What Armageddon made of the item that an agent named. A model's own output never sets this.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Aim {
    pub item: Option<Item>,
    pub reply: Option<Reply>,
    /// The turn that proposes this. What its agent was told decides what the draft is for.
    pub turn: Option<Id>,
    /// The agent that waits for the answer to a lookup.
    pub requester: Option<Id>,
}

/// The commit of a merge request or the status of a ticket, as an agent was told it, or as a
/// lookup or a refusal has told the app.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Told {
    /// The connection and the item there.
    pub about: (Id, String),
    /// Which of the two, as in `Event::moved`.
    pub field: usize,
    pub value: String,
    /// The workspace sequence when this was so.
    pub at: Id,
    pub way: Way,
    /// The event that said it.
    pub event: Option<Id>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Way {
    /// It came along with an event about something else.
    #[default]
    Along,
    /// A push or a move, or a list of events that shows it.
    News,
    /// The agent has looked at the item or its changes.
    Look,
    /// A subagent has, and this Lead got its report.
    Report,
    /// A draft was refused because of it.
    Refusal,
}

/// The target of a lookup or draft that no stored event stands for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub connection: Id,
    /// Its Bridge Protocol reference. Empty when the kind has no target, as for a search.
    pub id: String,
    pub title: String,
    pub url: String,
}

/// Multiple inline cards can share the same patch, but never across bridge
/// configurations or commits.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReviewTarget {
    pub bridge: Id,
    pub base: u64,
    pub subject: String,
    pub head_sha: Option<String>,
}

impl ReviewTarget {
    pub fn matches_head(&self, sha: &str) -> bool {
        self.head_sha.as_deref().is_none_or(|head| head == sha)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewDiff {
    pub target: ReviewTarget,
    pub request: armageddon_proto::RequestId,
    pub state: DiffState,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiffState {
    Loading { until: Time },
    Ready(std::sync::Arc<armageddon_proto::requests::ChangeDiffResult>),
    HeadChanged,
    Unavailable,
}

/// The review comment that an answer goes under.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub id: String,
    /// The card's title, such as "Reply to Dana on Fix login".
    pub title: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Change {
    #[default]
    Create,
    Archive,
    /// Another name for this workstream. The Sorting Hat may suggest one for any of them.
    Rename(Id),
    /// Another group for this workstream, named in the body. The Sorting Hat may suggest one for
    /// any of them.
    Group(Id),
    Guideline(Id),
    Action(String),
    Read(String),
    Push,
    Tool(String),
    Permission(Id),
    AddFolder,
    Delegate,
    Promise,
    Unlink,
    Route(Vec<Id>),
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    #[default]
    Pending,
    Approved,
    Rejected,
    Superseded,
    Withdrawn,
    Countdown(Time),
    Sending,
    Sent,
    Failed,
    Unknown,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Proposal {
    pub requester: Option<Id>,
    pub id: Id,
    /// The arrival that invalidated the draft, separate from the original evidence.
    pub changed_by: Option<Id>,
    /// The outdated and withdrawn drafts that this was proposed in view of. They preserve the
    /// review requirement through a bridge or tool continuation, until the person decides.
    pub recheck: Vec<Id>,
    pub at: Time,
    pub stream: Id,
    /// The target, unless `item` is set, and then the evidence.
    pub events: Vec<Id>,
    pub item: Option<Item>,
    pub reply: Option<Reply>,
    /// The target wasn't in the workstream when this was drafted, so an action waits for approval.
    pub outside: bool,
    /// Which of the events weren't linked then.
    pub unlinked: Vec<Id>,
    /// What the answer to this lookup says, or what has outdated this draft.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<Told>,
    /// The message that brings the answer to the agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<Id>,
    /// When the person decided on this lookup, if they had to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided: Option<Time>,
    pub change: Change,
    pub target: String,
    pub body: String,
    pub original: String,
    pub payload: serde_json::Value,
    pub status: Status,
    /// This send failed, and the person hasn't dealt with it yet.
    pub undelivered: bool,
    /// The person explicitly approved this proposal, so Lead should be notified when dispatch ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user_approved: bool,
    pub note: String,
    pub revision: u64,
    pub base: u64,
}
impl Proposal {
    /// The event a bridge operation goes to.
    pub fn target_event(&self) -> Option<Id> {
        self.item.is_none().then(|| self.events.first().copied())?
    }

    /// Something that should have gone out but didn't. Lookups and tool runs are
    /// the agent's business.
    pub fn failed_send(&self) -> bool {
        self.status == Status::Failed && matches!(self.change, Change::Action(_) | Change::Push)
    }

    pub fn waiting(&self) -> bool {
        matches!(
            self.status,
            Status::Pending | Status::Countdown(_) | Status::Unknown
        ) || self.undelivered && self.failed_send()
    }

    /// The scope that a guideline was offered with, or that the person has chosen on its card.
    pub fn scope(&self) -> Option<GuidelineScope> {
        serde_json::from_value(self.payload["scope"].clone()).ok()
    }

    // These proposal kinds originate only from Lead turns. File consent,
    // patches and routing decisions have separate owners.
    pub fn lead_draft(&self, stream: Id) -> bool {
        stream != 0
            && self.stream == stream
            && matches!(self.status, Status::Pending | Status::Countdown(_))
            && match &self.change {
                Change::Action(_)
                | Change::Read(_)
                | Change::Archive
                | Change::Rename(_)
                | Change::Group(_)
                | Change::Guideline(_) => true,
                Change::Tool(k) => !matches!(k.as_str(), "Edit" | "Read"),
                _ => false,
            }
    }

    pub fn pending_stream_key(&self) -> Option<String> {
        (self.change == Change::Create && self.status == Status::Pending)
            .then(|| format!("pending_{}_{}", self.id, self.revision))
    }

    /// The group that a new workstream goes into. Empty for none.
    pub fn group(&self) -> &str {
        match self.change {
            Change::Create => self.payload["group"].as_str().unwrap_or_default(),
            _ => "",
        }
    }
}

/// The name of a group, or empty for none. Trimmed, on one line and at most 100 bytes.
pub fn group_name(text: &str) -> Result<String, String> {
    let group = text.trim();
    if group.len() > 100 {
        return Err("Keep a group name within 100 bytes.".into());
    }
    if group.chars().any(char::is_control) {
        return Err("Keep the group name on one line.".into());
    }
    Ok(group.into())
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: Id,
    #[serde(default)]
    pub parent: Option<Id>,
    #[serde(default)]
    pub log_wake: bool,
    #[serde(default)]
    pub recheck: Vec<Id>,
    pub stream: Id,
    pub role: String,
    /// The discovery that this turn works on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Id>,
    #[serde(default)]
    pub session: Option<LeadSession>,
    /// Model reported by the runtime for this turn. Launches use the role's settings.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub usage: Option<armageddon_agents::Usage>,
    #[serde(default)]
    pub reported: bool,
    /// The turns of subagents that this one tells the Lead about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<Id>,
    /// Only a direct desktop command may send the raw Claude slash command.
    #[serde(default)]
    pub compact: bool,
    #[serde(default)]
    pub question: Option<String>,
    /// What it had asked when you wrote to its Lead, who reads it in the report.
    #[serde(default)]
    pub asked: Option<String>,
    #[serde(default)]
    pub activity: Vec<String>,
    /// The message with the answer of a lookup, for the agent that asked.
    #[serde(default)]
    pub bridge_reply: Option<Id>,
    /// Those of its other lookups that were answered before this turn began.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_replies: Vec<Id>,
    /// What this turn has told its agent, from when it has begun.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<Told>,
    /// The message that it ended with: its answer, or how it failed.
    #[serde(default)]
    pub ended: Option<Id>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub capability: SubagentCapability,
    pub prompt: String,
    pub status: String,
    pub result: String,
    pub events: Vec<Id>,
    pub at: Time,
}
impl Task {
    /// The messages with all the answers that this turn is for.
    pub fn replies(&self) -> impl Iterator<Item = Id> {
        self.bridge_reply.iter().chain(&self.more_replies).copied()
    }
    /// How a failed turn is told away from its row, which says why by itself.
    pub fn failure(&self) -> String {
        format!("{} failed · {}", self.role, self.result)
    }
    /// Whether an agent is at it right now. Its status is "Running" only until the first tool
    /// call, and from then on what it last did, as in "Using Read".
    pub fn working(&self) -> bool {
        !matches!(
            self.status.as_str(),
            "Queued" | "Awaiting approval" | "Completed" | "Interrupted" | "Stopped" | "Failed"
        )
    }
}
/// A call to one of the person's own MCP servers, for the chat. Other tools have none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Call {
    pub id: Id,
    pub stream: Id,
    /// The turn that made it.
    pub task: Id,
    /// Claude Code's name for it, which only this turn knows.
    pub key: String,
    pub server: String,
    pub tool: String,
    /// How its input begins.
    pub input: String,
    /// The card on which the person decides about it, if they have to.
    pub permission: Option<Id>,
    /// Whether it worked, once it has ended.
    pub ok: Option<bool>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Completed,
    Failed,
    Rejected,
    /// Its turn is over, and it had no result by then.
    Stopped,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub tools: BTreeMap<String, Policy>,
    pub models: BTreeMap<String, String>,
    pub dark: bool,
    pub concurrency: usize,
    pub children: usize,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            tools: BTreeMap::new(),
            models: BTreeMap::new(),
            dark: false,
            concurrency: 6,
            children: 4,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelSettings {
    pub models: BTreeMap<String, String>,
    pub concurrency: usize,
    pub children: usize,
}

impl From<&Settings> for ModelSettings {
    fn from(s: &Settings) -> Self {
        Self {
            models: s.models.clone(),
            concurrency: s.concurrency,
            children: s.children,
        }
    }
}

// A new UI snapshot shares unchanged collections. In particular, typing a
// draft and receiving agent progress never recopy the event archive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Records<T>(std::sync::Arc<Vec<T>>);
impl<T> From<Vec<T>> for Records<T> {
    fn from(v: Vec<T>) -> Self {
        Self(v.into())
    }
}
impl<T> Records<T> {
    pub fn unchanged(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}
impl<T> std::ops::Deref for Records<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl<T: Clone> std::ops::DerefMut for Records<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        std::sync::Arc::make_mut(&mut self.0)
    }
}
impl<'a, T> IntoIterator for &'a Records<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<'a, T: Clone> IntoIterator for &'a mut Records<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// A part of a record that all copies of it share until one of them changes it. Every new state
/// has a copy of each event, and nearly all of an event is what its service says.
#[derive(Debug, Default)]
pub struct Shared<T>(std::sync::Arc<T>);
impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self(value.into())
    }
}
impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}
impl<T> std::ops::Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T: Clone> std::ops::DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        std::sync::Arc::make_mut(&mut self.0)
    }
}
impl<T: Serialize> Serialize for Shared<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Shared<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Into::into)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// In-memory fixtures only. A stored profile can never enable demo mode.
    #[serde(skip)]
    pub demo: bool,
    pub next: Id,
    /// Last event change admitted to (or skipped by) the durable sorting queue.
    pub intake_cursor: Option<Id>,
    /// Persistent Claude Code session for The Sorting Hat's chat (stream 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hat_session: Option<LeadSession>,
    #[serde(skip)]
    pub streams: Records<Workspace>,
    /// Groups of workstreams in the person's order. One that is empty for now keeps its place.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_order: Vec<String>,
    #[serde(skip)]
    pub events: Records<Event>,
    #[serde(skip)]
    pub messages: Records<Message>,
    pub drafts: BTreeMap<Id, String>,
    pub draft_events: BTreeMap<Id, Vec<Id>>,
    #[serde(skip)]
    pub connections: Records<Connection>,
    #[serde(skip)]
    pub batches: Records<Batch>,
    #[serde(skip)]
    pub proposals: Records<Proposal>,
    /// Display only. Never an agent lookup, approval prerequisite or stored record.
    #[serde(skip)]
    pub review_diffs: Vec<ReviewDiff>,
    #[serde(skip)]
    pub tasks: Records<Task>,
    #[serde(skip)]
    pub calls: Records<Call>,
    #[serde(skip)]
    pub guidelines: Records<Guideline>,
    #[serde(skip)]
    pub log_rules: Records<crate::splunk::Rule>,
    #[serde(skip)]
    pub log_wakes: Records<crate::splunk::Wake>,
    pub settings: Settings,
    /// The first steps of a new profile, until they are done.
    pub setup: crate::setup::Setup,
    /// Whether Claude Code can be used, for the pages that start an analysis.
    #[serde(skip)]
    pub readiness: crate::setup::Readiness,
    #[serde(skip)]
    pub reviews: Records<crate::discovery::Discovery>,
    #[serde(skip)]
    pub sort_at: Option<Time>,
    #[serde(skip)]
    pub sorting: bool,
    /// Bridges with a problem that has lasted. A retry or a restart isn't one.
    #[serde(skip)]
    pub troubled: std::collections::BTreeSet<Id>,
    #[serde(skip)]
    pub notice: String,
}
impl State {
    // Keep first-run permissions separate from serde defaults for saved profiles.
    pub fn new_profile() -> Self {
        let mut state = Self {
            setup: crate::setup::Setup::first(),
            ..Default::default()
        };
        for name in ["Read", "Edit", "Write", "Bash", "WebFetch", "WebSearch"] {
            state.settings.tools.insert(name.into(), Policy::Always);
        }
        state
    }

    pub fn stream(&self, id: Id) -> Option<&Workspace> {
        self.streams.iter().find(|s| s.id == id)
    }
    /// The groups of the active workstreams, each once, in the person's order. Those that have no
    /// place in it come last, in alphabetical order.
    pub fn groups(&self) -> Vec<&str> {
        let active = self.streams.iter().filter(|w| !w.archived);
        let mut groups: Vec<&str> = active.map(|w| w.group.as_str()).collect();
        groups.retain(|g| !g.is_empty());
        groups.sort_by_cached_key(|g| {
            let place = self.group_order.iter().position(|placed| placed == g);
            (place.unwrap_or(usize::MAX), g.to_lowercase(), *g)
        });
        groups.dedup();
        groups
    }
    pub fn event(&self, id: Id) -> Option<&Event> {
        let at = self.events.binary_search_by_key(&id, |e| e.id).ok()?;
        self.events.get(at)
    }
    /// They are stored by their numbers, so that a bulk command doesn't go through all of them for
    /// each one.
    pub fn event_mut(&mut self, id: Id) -> Option<&mut Event> {
        let at = self.events.binary_search_by_key(&id, |e| e.id).ok()?;
        self.events.get_mut(at)
    }
    /// All events, the newest first. Those of an import are where they belong by their own time.
    pub fn newest_events(&self) -> Vec<&Event> {
        let mut events: Vec<_> = self.events.iter().rev().collect();
        if events.iter().any(|e| e.imported) {
            events.sort_by_cached_key(|e| std::cmp::Reverse(e.arrived()));
        }
        events
    }
    pub fn connection(&self, id: Id) -> Option<&Connection> {
        self.connections.iter().find(|c| c.id == id)
    }
    pub fn proposal(&self, id: Id) -> Option<&Proposal> {
        self.proposals.iter().find(|p| p.id == id)
    }
    /// Who a proposed guideline is for. Its card shows this, and approving it saves this. Without a
    /// scope of its own, it is for the agents of the saved one, or for whoever offered it: what the
    /// Sorting Hat offers never reaches a Lead unless the person says so.
    pub fn proposed_scope(&self, p: &Proposal) -> GuidelineScope {
        let saved = || {
            self.guidelines
                .iter()
                .find(|g| p.change == Change::Guideline(g.id))
        };
        p.scope()
            .or_else(|| saved().map(|g| g.scope))
            .unwrap_or_else(|| match p.stream {
                0 => GuidelineScope::sorting_hat(),
                _ => GuidelineScope::lead_and_subagents(),
            })
    }
    pub fn discovery(&self, id: Id) -> Option<&crate::discovery::Discovery> {
        self.reviews.iter().find(|r| r.id == id)
    }
    /// The turns that cost something, each with what it cost by itself, in dollars. Claude Code
    /// reports the total of a session, which every turn that resumes it adds to.
    pub fn costs(&self) -> impl Iterator<Item = (&Task, f64)> {
        let mut sessions: BTreeMap<uuid::Uuid, Vec<f64>> = BTreeMap::new();
        self.tasks.iter().filter_map(move |t| {
            // After a crash it can report zero, which says nothing about the session.
            let total = t.cost.filter(|c| *c > 0.)?;
            let Some(session) = &t.session else {
                return Some((t, total));
            };
            // It saves the total only when it exits normally. Otherwise the next turn goes on
            // from an earlier one, or from nothing.
            let reported = sessions.entry(session.id).or_default();
            while reported.pop_if(|last| *last > total).is_some() {}
            let before = reported.last().copied().unwrap_or(0.);
            reported.push(total);
            Some((t, total - before))
        })
    }
    /// What a workstream has cost so far, in dollars. That of the Sorting Hat (0) includes all
    /// sorting and searches.
    pub fn spent(&self, stream: Id) -> f64 {
        let its = self.costs().filter(|(t, _)| t.stream == stream);
        its.fold(0., |sum, (_, cost)| sum + cost)
    }
    /// Whether a call waits for the person, whose card for it is above the composer.
    pub fn held(&self, c: &Call) -> bool {
        let card = c.permission.filter(|_| c.ok.is_none());
        card.and_then(|id| self.proposal(id))
            .is_some_and(Proposal::waiting)
    }
    pub fn outcome(&self, c: &Call) -> Outcome {
        let card = || self.proposal(c.permission?);
        match c.ok {
            Some(true) => Outcome::Completed,
            // The agent gets a refusal as an error.
            _ if card().is_some_and(|p| p.status == Status::Rejected) => Outcome::Rejected,
            Some(false) => Outcome::Failed,
            None if self.tasks.iter().any(|t| t.id == c.task && t.working()) => Outcome::Running,
            None => Outcome::Stopped,
        }
    }
    /// What the list of agents shows for a workstream. Each is known by its place in it, counted
    /// from the oldest, which stays the same when more come in.
    pub fn turns(&self, stream: Id) -> Vec<&Task> {
        let tasks = self.tasks.iter();
        tasks
            .filter(|t| t.stream == stream && t.review.is_none())
            .collect()
    }
    /// The message that a turn ended with: its answer, or how it failed.
    pub fn last_message(&self, t: &Task) -> Option<Id> {
        if t.ended.is_some() {
            return t.ended;
        }
        // Earlier builds saved the same message, but not which one it is.
        let failure;
        let (author, text) = match t.status.as_str() {
            "Failed" => {
                failure = t.failure();
                ("System", &failure)
            }
            "Completed" if !t.result.is_empty() => (t.role.as_str(), &t.result),
            _ => return None,
        };
        let after = self.messages.partition_point(|m| m.id <= t.id);
        let mut later = self.messages.iter().skip(after);
        later
            .find(|m| m.stream == t.stream && m.author == author && m.text == *text)
            .map(|m| m.id)
    }
    /// Where a turn stands in its chat. A failed one takes the place of the
    /// message about it, below everything that it did before.
    pub fn stands_at(&self, t: &Task) -> Id {
        if t.status != "Failed" {
            return t.id;
        }
        self.last_message(t).unwrap_or(t.id)
    }
    /// The bridge of a lookup or action.
    pub fn carrier(&self, p: &Proposal) -> Option<Id> {
        match &p.item {
            Some(item) => Some(item.connection),
            None => Some(self.event(p.target_event()?)?.connection),
        }
    }

    /// Everything that waits for the person. The count beside Proposals, the dots and
    /// "All caught up" all come from here.
    pub fn waiting(&self) -> Vec<Waiting<'_>> {
        let leads = self.messages.iter().rev().filter(|m| {
            m.ask.as_ref().is_some_and(|a| a.state == Asked::Open)
                && self.stream(m.stream).is_some_and(|w| !w.archived)
        });
        let children = self.tasks.iter().rev();
        let children = children.filter(|t| t.question.is_some() && self.can_follow_up(t));
        leads
            .map(Waiting::Question)
            .chain(children.map(Waiting::Subagent))
            .chain(
                self.proposals
                    .iter()
                    .filter(|p| p.waiting())
                    .map(Waiting::Decision),
            )
            .collect()
    }

    /// What agents have noted in a workstream, the first note first.
    pub fn notes(&self, stream: Id) -> impl DoubleEndedIterator<Item = &Message> {
        let messages = self.messages.iter();
        messages.filter(move |m| m.stream == stream && m.author == NOTE)
    }

    /// The questions of a workstream's Lead that wait for the person, the first one first.
    pub fn questions(&self, stream: Id) -> Vec<&Message> {
        let waiting = self.waiting().into_iter().rev();
        let asked = waiting.filter_map(|w| match w {
            Waiting::Question(m) if m.stream == stream => Some(m),
            _ => None,
        });
        asked.collect()
    }

    /// A subagent can only go on from the last turn of its session.
    pub fn can_follow_up(&self, t: &Task) -> bool {
        t.role == "Subagent"
            && matches!(
                t.status.as_str(),
                "Completed" | "Interrupted" | "Stopped" | "Failed"
            )
            && self.stream(t.stream).is_some_and(|w| !w.archived)
            && t.session.as_ref().is_some_and(|session| {
                !self.tasks.iter().any(|other| {
                    other.id > t.id && other.session.as_ref().is_some_and(|s| s.id == session.id)
                })
            })
    }

    /// Whether a failed send can still reach its destination from here.
    pub fn can_send_again(&self, p: &Proposal) -> bool {
        p.failed_send()
            && self.stream(p.stream).is_some_and(|w| !w.archived)
            && (p.change == Change::Push
                || self
                    .carrier(p)
                    .and_then(|id| self.connection(id))
                    // One that the update paused can only be replaced, not resumed.
                    .is_some_and(|c| c.wire.is_some() || c.enabled))
    }
}

const FROM_SUBAGENT: &str = "\nReply from the Agents view.";
/// How a subagent's question reads in its workstream's chat.
pub fn subagent_question(label: &str, question: &str) -> String {
    format!("{label} asks\n{question}{FROM_SUBAGENT}")
}

/// One thing that waits for the person.
#[derive(Clone, Copy, Debug)]
pub enum Waiting<'a> {
    /// A question from a Lead, answered in its chat.
    Question(&'a Message),
    /// A question from a subagent, answered by following up with it.
    Subagent(&'a Task),
    /// A draft to decide on, or a send that failed or isn't confirmed.
    Decision(&'a Proposal),
}
impl Waiting<'_> {
    pub fn stream(&self) -> Id {
        match self {
            Self::Question(m) => m.stream,
            Self::Subagent(t) => t.stream,
            Self::Decision(p) => p.stream,
        }
    }
}

/// How many events one bulk command can link or send back for sorting.
pub const BULK_EVENTS: usize = 1000;

pub enum Command {
    ReviewDiff {
        id: Id,
        revision: u64,
        explicit: bool,
    },
    ConnectBuiltin {
        source: Source,
        name: String,
        previous: Option<(Id, u64)>,
        settings: Box<armageddon_proto::SettingsPut>,
        history: crate::history::Lookback,
    },
    /// Import what is missing of a connection's past since then, or since the date it has.
    Import(Id, crate::history::Lookback),
    CancelImport(Id),
    /// Look for the person's work in these connections (all, if empty) since `from`.
    FindWork {
        sources: Vec<Id>,
        from: Time,
    },
    /// Look for what belongs to something they describe, maybe for one workstream.
    FindRelated {
        stream: Option<Id>,
        text: String,
    },
    /// Change the drafts of a discovery, as one edit that can be undone.
    EditReview {
        id: Id,
        revision: u64,
        changes: Vec<crate::discovery::Change>,
    },
    UndoReview {
        id: Id,
        revision: u64,
    },
    /// Ask the Sorting Hat for changes to the drafts.
    AskReview {
        id: Id,
        text: String,
    },
    /// Look at the events that arrived since the search began, too.
    WidenReview {
        id: Id,
        revision: u64,
        from: Time,
    },
    RetryReview(Id),
    StopReview(Id),
    CloseReview(Id),
    /// Save what is selected, all of it or nothing.
    ConfirmReview {
        id: Id,
        revision: u64,
    },
    Setup(crate::setup::Move),
    /// Look again whether Claude Code can be used.
    CheckAgent,
    BridgeSettings(Id, u64, Box<armageddon_proto::SettingsPut>),
    Create {
        name: String,
        first: String,
        /// Empty for none.
        group: String,
    },
    Archive(Id),
    Rename(Id, String),
    /// Moves a workstream to a group, or out of any with an empty name.
    Group(Id, String),
    /// Puts a group of workstreams right before another one, or last.
    MoveGroup(String, Option<String>),
    Grant(Id, String, bool),
    Override(Id, String, Option<Policy>),
    Files(Id, Vec<String>),
    Draft(Id, String, Vec<Id>),
    Send {
        stream: Id,
        text: String,
        events: Vec<Id>,
    },
    /// Answer one of a Lead's questions with one of its choices.
    Answer {
        stream: Id,
        question: Id,
        choice: usize,
    },
    /// Close a question of a Lead or a subagent without an answer.
    DismissQuestion {
        stream: Id,
        question: Id,
    },
    Link {
        revision: u64,
        event: Id,
        remove: Option<Id>,
        add: Option<Id>,
    },
    Resort {
        event: Id,
        revision: u64,
    },
    /// Replace the text of a note that an agent saved, or delete the note.
    Note(Id, Option<String>),
    /// Link each of these events, at these revisions, to one workstream, all or none of them.
    LinkAll {
        events: Vec<(Id, u64)>,
        stream: Id,
    },
    /// Unlink each of these events, at these revisions, from one workstream, all or none of them.
    UnlinkAll {
        events: Vec<(Id, u64)>,
        stream: Id,
    },
    /// Send each of these unlinked events, at these revisions, back to the Sorting Hat.
    ResortAll {
        events: Vec<(Id, u64)>,
    },
    Merge {
        id: Id,
        revision: u64,
        stream: Id,
    },
    Sort,
    Stop(Id),
    Retry(Id),
    Continue(Id, String), // task id
    Edit {
        id: Id,
        revision: u64,
        body: String,
    },
    /// An edit of a guideline that waits, with the agents that it is for.
    EditGuideline {
        id: Id,
        revision: u64,
        body: String,
        scope: GuidelineScope,
    },
    Decide {
        id: Id,
        revision: u64,
        approve: bool,
    }, // reject on countdown cancels. For unknown approve means verified sent
    Guideline {
        scope: GuidelineScope,
        id: Id,
        revision: u64,
        name: String,
        text: Option<String>,
    },
    Connect {
        connection: Box<Connection>,
        secret: String,
    }, // empty secret keeps existing
    Scan(Id),
    Enable(Id, bool),
    Disconnect(Id),
    Policy(Id, String, Policy),
    ConfigureTools(BTreeMap<String, Policy>),
    ConfigureModels(ModelSettings),
    SetDark(bool),
    Discover,
    ClearNotice,
}

/// What came of a lookup, for the agent that made it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    /// Which of its lookups this was.
    pub request: serde_json::Value,
    pub text: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentInput {
    #[serde(skip)]
    pub answers: Vec<Answer>,
    #[serde(skip)]
    pub sources: Records<Connection>,
    #[serde(skip)]
    pub observed: Id,
    /// That of the Sorting Hat's chat, or of the review that it works on.
    #[serde(skip)]
    pub hat_session: Option<LeadSession>,
    /// What only a turn for a review gets: its drafts, and what a search has found.
    #[serde(skip)]
    pub review: serde_json::Value,
    /// The connections that this review may ask. Empty for all.
    #[serde(skip)]
    pub chosen: Vec<Id>,
    /// Linked events that `events` leaves out.
    #[serde(skip)]
    pub older: usize,
    #[serde(skip)]
    pub proposals: Vec<Proposal>,
    /// All notes of its workstream.
    #[serde(skip)]
    pub notes: Vec<Message>,
    /// What its workstream still asks the person, for a Lead.
    #[serde(skip)]
    pub questions: Vec<serde_json::Value>,
    /// The questions that the person has dismissed since this Lead's last turn.
    #[serde(skip)]
    pub dismissed: Vec<serde_json::Value>,
    /// What this tells the agent about commits and statuses.
    #[serde(skip)]
    pub told: Vec<Told>,
    pub files: BTreeMap<String, String>,
    pub role: String, // "Sort", "Hat", "Discover", "Lead", or "Subagent"
    pub label: String,
    pub capability: SubagentCapability,
    pub prompt: String,
    pub stream: Id,
    pub streams: Vec<Workspace>,
    pub pending_streams: Vec<PendingStream>,
    pub corrections: Vec<Correction>,
    #[serde(skip)]
    pub linked: BTreeMap<Id, Vec<serde_json::Value>>, // its items by workstream
    #[serde(skip)]
    pub started: BTreeMap<Id, String>, // what the person asked for at its start
    #[serde(skip)]
    pub log_groups: Vec<crate::splunk::Group>,
    pub events: Vec<Event>,
    pub history: Vec<Message>,
    pub guidelines: Vec<Guideline>,
    pub settings: Settings,
    pub capabilities: BTreeMap<Id, Vec<String>>, // by event
    #[serde(skip)]
    pub declarations: BTreeMap<Id, serde_json::Value>, // by connection
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentOutput {
    // Set by the transport after validation. Never supplied by the model.
    #[serde(skip)]
    pub lead_session: Option<LeadSession>,
    #[serde(skip)]
    pub told: Vec<Told>,
    pub text: String,
    pub routing: Vec<Routing>,
    #[serde(skip)]
    pub edits: BTreeMap<String, String>,
    pub actions: Vec<Action>,
    pub withdrawals: Vec<Withdrawal>,
    pub reads: Vec<Action>,
    pub tasks: Vec<Delegation>,
    pub guidelines: Vec<String>,
    pub updates: Vec<Guideline>,
    pub archive: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegation {
    pub label: String,
    pub task: String,
    pub capability: SubagentCapability,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentCapability {
    #[default]
    ReadOnly,
    WriteFolders,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Withdrawal {
    pub id: Id,
    pub revision: u64,
    pub reason: String,
}

/// Human-readable display label for a tool name on the wire.
///
/// Strips the `mcp__armageddon__` prefix from Armageddon's built-in tools, formats dynamic
/// bridge tools (`bridge_read__*` / `bridge_propose__*`) cleanly, and renders external MCP
/// tools as `<server>: <tool>` so the server remains visible.
pub fn tool_label(name: &str) -> Cow<'_, str> {
    let Some(rest) = name.strip_prefix("mcp__") else {
        return Cow::Borrowed(name);
    };
    let Some((server, tool)) = rest.split_once("__") else {
        return Cow::Borrowed(name);
    };
    if tool.is_empty() {
        return Cow::Borrowed(name);
    }
    if server == armageddon_agents::model::MCP_SERVER {
        for (prefix, verb) in [
            (armageddon_agents::mcp::dynamic::BRIDGE_READ_PREFIX, "read"),
            (
                armageddon_agents::mcp::dynamic::BRIDGE_PROPOSE_PREFIX,
                "propose",
            ),
        ] {
            if let Some(dyn_rest) = tool.strip_prefix(prefix) {
                return match dyn_rest.split_once("__") {
                    Some((bridge, kind)) if !bridge.is_empty() && !kind.is_empty() => {
                        Cow::Owned(format!("{verb} {kind} ({bridge})"))
                    }
                    _ if !dyn_rest.is_empty() => Cow::Owned(format!("{verb} {dyn_rest}")),
                    _ => Cow::Borrowed(tool),
                };
            }
        }
        return Cow::Borrowed(tool);
    }
    Cow::Owned(format!("{server}: {tool}"))
}

/// Formats a task status or activity entry (`"Using <tool>"`), simplifying any raw MCP wire name.
pub fn format_activity_line(line: &str) -> Cow<'_, str> {
    if let Some(tool) = line.strip_prefix("Using ") {
        let clean = tool_label(tool);
        if clean != tool {
            return Cow::Owned(format!("Using {clean}"));
        }
    }
    Cow::Borrowed(line)
}

/// Formats a permission proposal target (`"<role or label> · <tool>"`), simplifying any raw MCP
/// wire name while preserving the leading role/label.
pub fn format_permission_target(target: &str) -> Cow<'_, str> {
    if let Some((prefix, tool)) = target.rsplit_once(" · ") {
        let clean = tool_label(tool);
        if clean != tool {
            return Cow::Owned(format!("{prefix} · {clean}"));
        }
    }
    Cow::Borrowed(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resumed_session_costs_only_what_each_turn_adds() {
        let turn = |id, stream, session: Option<u128>, cost| Task {
            id,
            stream,
            session: session.map(|n| LeadSession {
                id: uuid::Uuid::from_u128(n),
                through: 0,
            }),
            cost,
            ..Default::default()
        };
        let s = State {
            tasks: vec![
                turn(1, 5, Some(1), Some(1.)),
                turn(2, 5, Some(1), Some(1.5)),
                // Another session of the same workstream, between turns of the first.
                turn(3, 5, Some(2), Some(0.25)),
                // It crashed, and one was stopped.
                turn(4, 5, Some(1), Some(0.)),
                turn(5, 5, Some(1), None),
                turn(6, 5, Some(1), Some(4.)),
                // The total with the turn before was never saved: this goes on from 1.5.
                turn(7, 5, Some(1), Some(2.)),
                turn(8, 5, Some(1), Some(2.25)),
                // It began again.
                turn(9, 5, Some(1), Some(0.5)),
                // Sorting has no session. Each call is told by itself.
                turn(10, 0, None, Some(0.125)),
                turn(11, 0, None, Some(0.125)),
            ]
            .into(),
            ..Default::default()
        };
        let costs: Vec<_> = s.costs().map(|(t, cost)| (t.id, cost)).collect();
        assert_eq!(
            costs,
            [
                (1, 1.),
                (2, 0.5),
                (3, 0.25),
                (6, 2.5),
                (7, 0.5),
                (8, 0.25),
                (9, 0.5),
                (10, 0.125),
                (11, 0.125)
            ]
        );
        assert_eq!([s.spent(5), s.spent(0), s.spent(6)], [5.5, 0.25, 0.]);
    }

    #[test]
    fn tool_label_simplifies_mcp_wire_names() {
        assert_eq!(tool_label("Read"), "Read");
        assert_eq!(tool_label("Bash"), "Bash");
        assert_eq!(
            tool_label("mcp__armageddon__propose_action"),
            "propose_action"
        );
        assert_eq!(
            tool_label("mcp__armageddon__events_search"),
            "events_search"
        );
        assert_eq!(
            tool_label("mcp__armageddon__bridge_read__connection_1__thread"),
            "read thread (connection_1)"
        );
        assert_eq!(
            tool_label("mcp__armageddon__bridge_propose__connection_2__message_reply"),
            "propose message_reply (connection_2)"
        );
        assert_eq!(
            tool_label("mcp__linear__list_issues"),
            "linear: list_issues"
        );
        // Malformed wire names are preserved verbatim.
        assert_eq!(tool_label("mcp__only_one"), "mcp__only_one");
        assert_eq!(tool_label("mcp__armageddon__"), "mcp__armageddon__");
    }

    #[test]
    fn activity_and_permission_formatters_clean_persisted_mcp_names() {
        assert_eq!(
            format_activity_line("Using mcp__armageddon__propose_action"),
            "Using propose_action"
        );
        assert_eq!(
            format_activity_line(
                "Using mcp__armageddon__bridge_propose__connection_1__message_reply"
            ),
            "Using propose message_reply (connection_1)"
        );
        assert_eq!(format_activity_line("Using Read"), "Using Read");
        assert_eq!(format_activity_line("Completed"), "Completed");
        assert_eq!(
            format_permission_target("Lead · mcp__linear__list_issues"),
            "Lead · linear: list_issues"
        );
        assert_eq!(format_permission_target("Lead · Edit"), "Lead · Edit");
    }
}
