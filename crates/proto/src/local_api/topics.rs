//! Subscriptions (plan §3.3): `subscribe` answers a snapshot and the `seq` it reflects; then
//! the daemon pushes each change, `seq` rising by one per push on the topic.
//!
//! | Topic | Snapshot | Push |
//! | --- | --- | --- |
//! | `bridges` | every [`Bridge`] | [`BridgesChange`]: a bridge changed, or was removed |
//! | `coverage` | every scope's [`ScopeSummary`] | [`CoverageChange`]: a scope's summary changed (stale by time alone included), or a bridge was removed |
//! | `bridge_log:<id>` | the newest [`LOG_PAGE`](super::bridges::LOG_PAGE) lines, as a [`LogPage`] | each new [`LogLine`] |
//! | `inbox` | the [`Inbox`]: rows, the needs-you count, counts, what is behind, what is watched | [`InboxChange`]: a row came or changed, a row left in its final state, or the summary changed |
//! | `workstreams` | every [`WorkstreamHead`] not done or archived, as a [`WorkstreamList`] | [`WorkstreamsChange`]: a workstream changed (its decisions, state, title, line or agent), left the list, or the done count changed |
//! | `activity` | the newest [`PAGE`](super::proposals::PAGE) items, as an [`ActivityPage`] | an [`ActivityItem`], new or whose state changed: replace the one with its id, or add it |
//! | `notifications` | `[]`: notices are moments | a [`Notice`] per toast or system banner |
//! | `agents` | an [`AgentList`]: the sessions not ended, and the newest ended page | [`AgentsChange`]: a session came or changed, or was removed |
//! | `agent:<id>` | an [`AgentSession`]: its head and newest entries | [`SessionChange`]: its head changed, or an entry came or changed |
//! | `briefings` | [`BriefingsDue`]: the briefing due, if one is | [`BriefingsDue`], whole: one came due, was seen, or the settings changed it |
//! | `pins` | every [`Pin`](super::pins::Pin), as a [`PinList`] | [`PinsChange`]: a pin came or changed, whole, or was removed |
//!
//! Every snapshot and push is brought within its bounds by its type's `fit` first
//! ([`bounds`](super::bounds)). A workstream's page asks `workstreams.get` again when a push for it comes on `workstreams`, as
//! a card asks `proposals.get` again when its row is pushed and it needs more than the row.
//!
//! Timelines aren't pushed: a page that shows one asks `coverage` again for its range when a
//! push for that bridge comes. A removed bridge's log topic simply stops; its removal comes on
//! `bridges`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::error::{ItemError, from_value};
use crate::ids::BridgeId;
use crate::limits::InvalidValue;

use super::activity::{ActivityItem, ActivityPage};
use super::agents::{AgentList, AgentSession, AgentsChange, SessionChange};
use super::bridges::{Bridge, LogLine, LogPage};
use super::briefings::BriefingsDue;
use super::coverage::ScopeSummary;
use super::ids::{SessionId, WorkstreamId};
use super::inbox::{Inbox, InboxChange, Notice};
use super::pins::{PinList, PinsChange};
use super::wire::{LAGGED, Push};
use super::workstreams::{DoneCount, WorkstreamHead, WorkstreamList};

/// What a client can subscribe to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Topic {
    Bridges,
    Coverage,
    /// `bridge_log:<id>`: one command-mode bridge's log.
    BridgeLog(BridgeId),
    Inbox,
    Workstreams,
    Activity,
    Notifications,
    Agents,
    /// `agent:<id>`: one session's head and transcript.
    Agent(SessionId),
    Briefings,
    Pins,
}

const BRIDGE_LOG: &str = "bridge_log:";
const AGENT: &str = "agent:";

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bridges => f.write_str("bridges"),
            Self::Coverage => f.write_str("coverage"),
            Self::BridgeLog(id) => write!(f, "{BRIDGE_LOG}{id}"),
            Self::Inbox => f.write_str("inbox"),
            Self::Workstreams => f.write_str("workstreams"),
            Self::Activity => f.write_str("activity"),
            Self::Notifications => f.write_str("notifications"),
            Self::Agents => f.write_str("agents"),
            Self::Agent(id) => write!(f, "{AGENT}{id}"),
            Self::Briefings => f.write_str("briefings"),
            Self::Pins => f.write_str("pins"),
        }
    }
}

impl FromStr for Topic {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        match text {
            "bridges" => Ok(Self::Bridges),
            "coverage" => Ok(Self::Coverage),
            "inbox" => Ok(Self::Inbox),
            "workstreams" => Ok(Self::Workstreams),
            "activity" => Ok(Self::Activity),
            "notifications" => Ok(Self::Notifications),
            "agents" => Ok(Self::Agents),
            "briefings" => Ok(Self::Briefings),
            "pins" => Ok(Self::Pins),
            _ => {
                if let Some(id) = text.strip_prefix(BRIDGE_LOG) {
                    id.parse().map(Self::BridgeLog)
                } else if let Some(id) = text.strip_prefix(AGENT) {
                    id.parse().map(Self::Agent)
                } else if text == LAGGED {
                    Err(InvalidValue::invalid(
                        "topic",
                        format_args!("`{LAGGED}` is no topic to subscribe to"),
                    ))
                } else {
                    Err(InvalidValue::invalid(
                        "topic",
                        format_args!("no topic `{text}`"),
                    ))
                }
            }
        }
    }
}

impl Serialize for Topic {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Topic {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// `subscribe`'s params. Subscribing again to a topic replaces the subscription, with a fresh
/// snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscribe {
    pub topic: Topic,
}

/// `unsubscribe`'s params; it answers `{}`, also for a topic not subscribed to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsubscribe {
    pub topic: Topic,
}

/// `subscribe`'s answer: the snapshot reflects `seq`, so the next push is `seq + 1`. A topic
/// that has never pushed is at 0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Subscribed {
    pub topic: Topic,
    pub seq: u64,
    /// Read it with [`Subscribed::snapshot`].
    pub snapshot: Value,
}

impl Subscribed {
    pub fn new(seq: u64, snapshot: &Snapshot) -> Result<Self, serde_json::Error> {
        let (topic, value) = match snapshot {
            Snapshot::Bridges(bridges) => (Topic::Bridges, serde_json::to_value(bridges)?),
            Snapshot::Coverage(scopes) => (Topic::Coverage, serde_json::to_value(scopes)?),
            Snapshot::BridgeLog(id, page) => {
                (Topic::BridgeLog(id.clone()), serde_json::to_value(page)?)
            }
            Snapshot::Inbox(inbox) => (Topic::Inbox, serde_json::to_value(inbox)?),
            Snapshot::Workstreams(heads) => (Topic::Workstreams, serde_json::to_value(heads)?),
            Snapshot::Activity(page) => (Topic::Activity, serde_json::to_value(page)?),
            Snapshot::Notifications(notices) => {
                (Topic::Notifications, serde_json::to_value(notices)?)
            }
            Snapshot::Agents(list) => (Topic::Agents, serde_json::to_value(list)?),
            Snapshot::Agent(id, session) => {
                (Topic::Agent(id.clone()), serde_json::to_value(session)?)
            }
            Snapshot::Briefings(due) => (Topic::Briefings, serde_json::to_value(due)?),
            Snapshot::Pins(list) => (Topic::Pins, serde_json::to_value(list)?),
        };
        Ok(Self {
            topic,
            seq,
            snapshot: value,
        })
    }

    /// The snapshot, as the topic's type.
    pub fn snapshot(&self) -> Result<Snapshot, ItemError> {
        let value = self.snapshot.clone();
        Ok(match &self.topic {
            Topic::Bridges => Snapshot::Bridges(from_value(value)?),
            Topic::Coverage => Snapshot::Coverage(from_value(value)?),
            Topic::BridgeLog(id) => Snapshot::BridgeLog(id.clone(), from_value(value)?),
            Topic::Inbox => Snapshot::Inbox(Box::new(from_value(value)?)),
            Topic::Workstreams => Snapshot::Workstreams(from_value(value)?),
            Topic::Activity => Snapshot::Activity(from_value(value)?),
            Topic::Notifications => Snapshot::Notifications(from_value(value)?),
            Topic::Agents => Snapshot::Agents(Box::new(from_value(value)?)),
            Topic::Agent(id) => Snapshot::Agent(id.clone(), Box::new(from_value(value)?)),
            Topic::Briefings => Snapshot::Briefings(from_value(value)?),
            Topic::Pins => Snapshot::Pins(Box::new(from_value(value)?)),
        })
    }
}

/// A topic's snapshot.
#[derive(Clone, Debug, PartialEq)]
pub enum Snapshot {
    Bridges(Vec<Bridge>),
    Coverage(Vec<ScopeSummary>),
    BridgeLog(BridgeId, LogPage),
    Inbox(Box<Inbox>),
    Workstreams(WorkstreamList),
    Activity(ActivityPage),
    /// Always empty: see the module doc.
    Notifications(Vec<Notice>),
    Agents(Box<AgentList>),
    Agent(SessionId, Box<AgentSession>),
    Briefings(BriefingsDue),
    Pins(Box<PinList>),
}

/// A push's `data` on `bridges`: `{"change": "changed", "bridge": {...}}` or
/// `{"change": "removed", "id": "gitlab"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum BridgesChange {
    /// Anything of it changed: state, hello, enabled, coverage counts, revision,
    /// restart_required. The whole bridge, to replace the one held.
    Changed {
        bridge: Box<Bridge>,
    },
    Removed {
        id: BridgeId,
    },
}

/// A push's `data` on `coverage`: `{"change": "changed", "scope": {...}}` or
/// `{"change": "bridge_removed", "bridge": "gitlab"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum CoverageChange {
    Changed {
        scope: ScopeSummary,
    },
    /// Every scope of that bridge is gone.
    BridgeRemoved {
        bridge: BridgeId,
    },
}

/// A push's `data` on `workstreams`: `{"change": "changed", "workstream": {...}}` or
/// `{"change": "removed", "id": "ws_…"}` (done, archived), or `{"change": "done", "done": {...}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum WorkstreamsChange {
    Changed {
        workstream: WorkstreamHead,
    },
    Removed {
        id: WorkstreamId,
    },
    /// The board's "done this week": when it changes, and when a week begins.
    Done {
        done: DoneCount,
    },
}

/// A push's `data`, as its topic's type.
#[derive(Clone, Debug, PartialEq)]
pub enum PushData {
    Bridges(BridgesChange),
    Coverage(CoverageChange),
    BridgeLog(BridgeId, LogLine),
    Inbox(InboxChange),
    Workstreams(WorkstreamsChange),
    Activity(Box<ActivityItem>),
    Notifications(Box<Notice>),
    Agents(AgentsChange),
    Agent(SessionId, SessionChange),
    Briefings(BriefingsDue),
    Pins(PinsChange),
}

impl Push {
    /// The push of `data` as number `seq` on its topic.
    pub fn new(seq: u64, data: &PushData) -> Result<Self, serde_json::Error> {
        let (topic, value) = match data {
            PushData::Bridges(change) => (Topic::Bridges, serde_json::to_value(change)?),
            PushData::Coverage(change) => (Topic::Coverage, serde_json::to_value(change)?),
            PushData::BridgeLog(id, line) => {
                (Topic::BridgeLog(id.clone()), serde_json::to_value(line)?)
            }
            PushData::Inbox(change) => (Topic::Inbox, serde_json::to_value(change)?),
            PushData::Workstreams(change) => (Topic::Workstreams, serde_json::to_value(change)?),
            PushData::Activity(item) => (Topic::Activity, serde_json::to_value(item)?),
            PushData::Notifications(notice) => {
                (Topic::Notifications, serde_json::to_value(notice)?)
            }
            PushData::Agents(change) => (Topic::Agents, serde_json::to_value(change)?),
            PushData::Agent(id, change) => {
                (Topic::Agent(id.clone()), serde_json::to_value(change)?)
            }
            PushData::Briefings(due) => (Topic::Briefings, serde_json::to_value(due)?),
            PushData::Pins(change) => (Topic::Pins, serde_json::to_value(change)?),
        };
        Ok(Self {
            topic,
            seq,
            data: value,
        })
    }

    /// The data, as the topic's type.
    pub fn decode(&self) -> Result<PushData, ItemError> {
        let value = self.data.clone();
        Ok(match &self.topic {
            Topic::Bridges => PushData::Bridges(from_value(value)?),
            Topic::Coverage => PushData::Coverage(from_value(value)?),
            Topic::BridgeLog(id) => PushData::BridgeLog(id.clone(), from_value(value)?),
            Topic::Inbox => PushData::Inbox(from_value(value)?),
            Topic::Workstreams => PushData::Workstreams(from_value(value)?),
            Topic::Activity => PushData::Activity(Box::new(from_value(value)?)),
            Topic::Notifications => PushData::Notifications(Box::new(from_value(value)?)),
            Topic::Agents => PushData::Agents(from_value(value)?),
            Topic::Agent(id) => PushData::Agent(id.clone(), from_value(value)?),
            Topic::Briefings => PushData::Briefings(from_value(value)?),
            Topic::Pins => PushData::Pins(from_value(value)?),
        })
    }
}
