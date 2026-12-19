//! Per-event triage audit and "needs you" events surfaced in Inbox without a playbook.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::ids::{BridgeId, EventId, Ref};
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;

use super::agents::SessionBrief;
use super::events::FoundEvent;
use super::ids::{SessionId, WorkstreamId};
use super::proposals::done;

/// The most needs-you events the Inbox snapshot carries; past it, the oldest are counted in
/// [`Inbox::events_more`](super::inbox::Inbox::events_more).
pub const MAX_INBOX_EVENTS: usize = 200;
/// How many triage audit rows `triage.list` gives unless asked for another number.
pub const DEFAULT_TRIAGE_LIST_LIMIT: u32 = 100;
/// The most triage audit rows `triage.list` gives.
pub const MAX_TRIAGE_LIST_LIMIT: u32 = 500;
/// The most events one `triage.replay` call may replay.
pub const MAX_REPLAY_EVENTS: u32 = 50;

const fn default_true() -> bool {
    true
}

/// How triage handled an event. `{"kind": "decided"}`, `{"kind": "skipped", "reason": "..."}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriageOutcome {
    Skipped { reason: String },
    Decided,
    Fallback { reason: String },
}

/// Whether triage linked the event to an existing workstream, created one, or left it unlinked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkstreamDecision {
    #[default]
    None,
    Linked {
        workstream: WorkstreamId,
    },
    Created {
        workstream: WorkstreamId,
    },
}

/// One recorded triage decision for an event revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTriage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_seq: Option<u64>,
    pub at: Timestamp,
    pub bridge: BridgeId,
    pub event_id: EventId,
    pub event_revision: u32,
    pub outcome: TriageOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook: Option<String>,
    #[serde(default)]
    pub workstream: WorkstreamDecision,
    #[serde(default, skip_serializing_if = "is_default")]
    pub needs_you: bool,
    pub reason: String,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub runs: Vec<SessionId>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_at: Option<Timestamp>,
}

/// An event surfaced directly in the Inbox because triage marked it `needs_you` without a
/// playbook proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouEvent {
    pub bridge: BridgeId,
    pub event_id: EventId,
    pub event_revision: u32,
    pub occurred_at: Timestamp,
    pub triaged_at: Timestamp,
    pub subject: Ref,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamId>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook: Option<String>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub runs: Vec<SessionId>,
}

/// `events.triage`: per-event triage audit history and associated sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetEventTriage {
    pub bridge: BridgeId,
    pub id: EventId,
}

/// `events.triage`'s answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventTriageDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<FoundEvent>,
    #[serde(default, deserialize_with = "or_default")]
    pub decisions: Vec<EventTriage>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub runs: Vec<SessionBrief>,
}

/// `triage.list`: filtered list of triaged events, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTriageEvents {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeId>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub needs_you_only: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub include_dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl ListTriageEvents {
    /// The number of rows to return: `limit` clamped to 1..=[`MAX_TRIAGE_LIST_LIMIT`], defaulting
    /// to [`DEFAULT_TRIAGE_LIST_LIMIT`].
    pub fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(DEFAULT_TRIAGE_LIST_LIMIT)
            .clamp(1, MAX_TRIAGE_LIST_LIMIT)
    }
}

/// One row of `triage.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageEventRow {
    pub decision: EventTriage,
    pub event_title: String,
    pub event_summary: String,
    pub occurred_at: Timestamp,
    pub subject: Ref,
}

/// `triage.list`'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageEventList {
    #[serde(default, deserialize_with = "or_default")]
    pub items: Vec<TriageEventRow>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub more: bool,
}

/// `triage.dismiss_event`: dismiss a triaged needs-you event from the Inbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DismissTriageEvent {
    pub bridge: BridgeId,
    pub id: EventId,
}

/// One stored event reference for `triage.replay`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRef {
    pub bridge: BridgeId,
    pub id: EventId,
}

/// Which events `triage.replay` replays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplaySelection {
    Events {
        events: Vec<EventRef>,
    },
    Range {
        from: Timestamp,
        to: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge: Option<BridgeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
}

impl ReplaySelection {
    /// Clamped event limit for `Range` selections (1..=[`MAX_REPLAY_EVENTS`]), defaulting to
    /// [`MAX_REPLAY_EVENTS`]. For `Events`, returns the selection length capped at
    /// [`MAX_REPLAY_EVENTS`].
    pub fn limit(&self) -> u32 {
        match self {
            Self::Events { events } => u32::try_from(events.len())
                .unwrap_or(MAX_REPLAY_EVENTS)
                .min(MAX_REPLAY_EVENTS),
            Self::Range { limit, .. } => limit
                .unwrap_or(MAX_REPLAY_EVENTS)
                .clamp(1, MAX_REPLAY_EVENTS),
        }
    }
}

/// Which world-state context `triage.replay` uses when re-evaluating events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayContext {
    /// Reconstruct rules, playbooks, and workstreams as they were when the event arrived.
    #[default]
    AtThatTime,
    /// Evaluate against the current rules, playbooks, and workstreams.
    Now,
}

/// `triage.replay`: re-run triage over selected stored events (dry-run by default).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayTriage {
    pub selection: ReplaySelection,
    #[serde(default)]
    pub context: ReplayContext,
    #[serde(default = "default_true")]
    pub dry_run: bool,
}

impl ReplayTriage {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        match &self.selection {
            ReplaySelection::Events { events } => {
                if events.is_empty() || events.len() > MAX_REPLAY_EVENTS as usize {
                    problems.push(Problem::new(
                        "selection.events",
                        format!("1 to {MAX_REPLAY_EVENTS} events"),
                    ));
                }
            }
            ReplaySelection::Range { from, to, .. } => {
                if from >= to {
                    problems.push(Problem::new("selection.to", "must be after from"));
                }
            }
        }
        done(problems)
    }

    /// Clamped limit for range selections (1..=[`MAX_REPLAY_EVENTS`]).
    pub fn limit(&self) -> u32 {
        self.selection.limit()
    }
}

/// Before-and-after comparison for one replayed event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayComparison {
    pub bridge: BridgeId,
    pub event_id: EventId,
    pub event_title: String,
    pub occurred_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<EventTriage>,
    pub new: EventTriage,
    #[serde(default, skip_serializing_if = "is_default")]
    pub changed: bool,
}

/// `triage.replay`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayTriageResult {
    #[serde(default, deserialize_with = "or_default")]
    pub items: Vec<ReplayComparison>,
    pub dry_run: bool,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub executed_runs: Vec<SessionId>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub cost_micros: u64,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::local_api::inbox::{Inbox, InboxChange, Summary};
    use crate::local_api::method::{Call, Capability, Empty, Method, Params};
    use crate::local_api::wire::Request;

    const T1: &str = "2026-12-15T11:20:00Z";
    const T2: &str = "2026-12-15T11:24:00Z";
    const WS: &str = "ws_01JFW000000000000000CHK231";
    const SES: &str = "ses_01JFN000000000000000CODER2";

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let json = serde_json::to_value(value).unwrap();
        let back: T = serde_json::from_value(json).unwrap();
        assert_eq!(&back, value);
        back
    }

    fn sample_decision() -> EventTriage {
        EventTriage {
            record_seq: Some(42),
            at: T2.parse().unwrap(),
            bridge: "slack".parse().unwrap(),
            event_id: "slack:msg:C0123:1".parse().unwrap(),
            event_revision: 1,
            outcome: TriageOutcome::Decided,
            playbook: Some("reply".into()),
            workstream: WorkstreamDecision::Linked {
                workstream: WS.parse().unwrap(),
            },
            needs_you: true,
            reason: "Dana asked directly".into(),
            runs: vec![SES.parse().unwrap()],
            dismissed: false,
            dismissed_at: None,
        }
    }

    fn sample_needs_you() -> NeedsYouEvent {
        NeedsYouEvent {
            bridge: "slack".parse().unwrap(),
            event_id: "slack:msg:C0123:1".parse().unwrap(),
            event_revision: 1,
            occurred_at: T1.parse().unwrap(),
            triaged_at: T2.parse().unwrap(),
            subject: "slack:msg:C0123:1".parse().unwrap(),
            title: "Direct question from Dana".into(),
            summary: "@zzz can you check PAY-42?".into(),
            workstream: Some(WS.parse().unwrap()),
            reason: "No playbook matches; needs direct attention".into(),
            playbook: None,
            runs: vec![SES.parse().unwrap()],
        }
    }

    #[test]
    fn outcome_and_workstream_decision_round_trip() {
        for outcome in [
            TriageOutcome::Skipped {
                reason: "muted channel".into(),
            },
            TriageOutcome::Decided,
            TriageOutcome::Fallback {
                reason: "model timeout".into(),
            },
        ] {
            let wire = serde_json::to_value(&outcome).unwrap();
            assert!(wire.get("kind").is_some());
            round_trip(&outcome);
        }

        assert_eq!(WorkstreamDecision::default(), WorkstreamDecision::None);
        for ws in [
            WorkstreamDecision::None,
            WorkstreamDecision::Linked {
                workstream: WS.parse().unwrap(),
            },
            WorkstreamDecision::Created {
                workstream: WS.parse().unwrap(),
            },
        ] {
            let wire = serde_json::to_value(&ws).unwrap();
            assert!(wire.get("kind").is_some());
            round_trip(&ws);
        }
    }

    #[test]
    fn event_triage_and_needs_you_round_trip_with_defaults() {
        round_trip(&sample_decision());

        let minimal: EventTriage = serde_json::from_value(json!({
            "at": T2,
            "bridge": "slack",
            "event_id": "slack:msg:C0123:2",
            "event_revision": 1,
            "outcome": {"kind": "skipped", "reason": "noise"},
            "reason": "automated bot message"
        }))
        .unwrap();
        assert_eq!(minimal.record_seq, None);
        assert_eq!(minimal.playbook, None);
        assert_eq!(minimal.workstream, WorkstreamDecision::None);
        assert!(!minimal.needs_you);
        assert!(minimal.runs.is_empty());
        assert!(!minimal.dismissed);
        assert_eq!(minimal.dismissed_at, None);
        round_trip(&minimal);

        // `runs: null` deserializes to empty via `or_default`.
        let null_runs: EventTriage = serde_json::from_value(json!({
            "at": T2,
            "bridge": "slack",
            "event_id": "slack:msg:C0123:3",
            "event_revision": 1,
            "outcome": {"kind": "decided"},
            "reason": "checked",
            "runs": null
        }))
        .unwrap();
        assert!(null_runs.runs.is_empty());

        let mut dismissed = sample_decision();
        dismissed.dismissed = true;
        dismissed.dismissed_at = Some(T2.parse().unwrap());
        round_trip(&dismissed);

        round_trip(&sample_needs_you());
    }

    #[test]
    fn list_triage_events_limit_clamps_and_defaults() {
        let default_req: ListTriageEvents = serde_json::from_value(json!({})).unwrap();
        assert_eq!(default_req, ListTriageEvents::default());
        assert_eq!(default_req.limit(), DEFAULT_TRIAGE_LIST_LIMIT);

        let zero = ListTriageEvents {
            limit: Some(0),
            ..ListTriageEvents::default()
        };
        assert_eq!(zero.limit(), 1);

        let mid = ListTriageEvents {
            limit: Some(42),
            ..ListTriageEvents::default()
        };
        assert_eq!(mid.limit(), 42);

        let over = ListTriageEvents {
            limit: Some(MAX_TRIAGE_LIST_LIMIT + 100),
            ..ListTriageEvents::default()
        };
        assert_eq!(over.limit(), MAX_TRIAGE_LIST_LIMIT);

        let full = ListTriageEvents {
            bridge: Some("slack".parse().unwrap()),
            needs_you_only: true,
            include_dismissed: true,
            from: Some(T1.parse().unwrap()),
            to: Some(T2.parse().unwrap()),
            limit: Some(25),
        };
        round_trip(&full);
    }

    #[test]
    fn detail_row_list_and_dismiss_round_trip() {
        let detail = EventTriageDetail {
            event: None,
            decisions: vec![sample_decision()],
            runs: Vec::new(),
        };
        round_trip(&detail);

        let row = TriageEventRow {
            decision: sample_decision(),
            event_title: "Direct question from Dana".into(),
            event_summary: "@zzz can you check PAY-42?".into(),
            occurred_at: T1.parse().unwrap(),
            subject: "slack:msg:C0123:1".parse().unwrap(),
        };
        let list = TriageEventList {
            items: vec![row],
            more: true,
        };
        round_trip(&list);

        let dismiss = DismissTriageEvent {
            bridge: "slack".parse().unwrap(),
            id: "slack:msg:C0123:1".parse().unwrap(),
        };
        round_trip(&dismiss);
    }

    #[test]
    fn inbox_events_and_inbox_change_event_variants_round_trip() {
        let mut inbox = Inbox::new(Vec::new(), 0, Summary::default());
        assert!(inbox.events.is_empty());
        assert_eq!(inbox.events_more, 0);
        let empty_wire = serde_json::to_value(&inbox).unwrap();
        assert!(empty_wire.get("events").is_none());
        assert!(empty_wire.get("events_more").is_none());

        inbox.events.push(sample_needs_you());
        inbox.events_more = 3;
        round_trip(&inbox);

        let added = InboxChange::Event {
            event: Box::new(sample_needs_you()),
        };
        let added_wire = serde_json::to_value(&added).unwrap();
        assert_eq!(added_wire["change"], "event");
        round_trip(&added);

        let removed = InboxChange::EventRemoved {
            event: Box::new(sample_needs_you()),
        };
        let removed_wire = serde_json::to_value(&removed).unwrap();
        assert_eq!(removed_wire["change"], "event_removed");
        round_trip(&removed);
    }

    #[test]
    fn triage_methods_are_registered_with_expected_capabilities_and_params() {
        assert_eq!(GetEventTriage::METHOD, Method::EventsTriage);
        assert_eq!(ListTriageEvents::METHOD, Method::TriageList);
        assert_eq!(DismissTriageEvent::METHOD, Method::TriageDismissEvent);

        assert_eq!(Method::parse("events.triage"), Some(Method::EventsTriage));
        assert_eq!(Method::parse("triage.list"), Some(Method::TriageList));
        assert_eq!(
            Method::parse("triage.dismiss_event"),
            Some(Method::TriageDismissEvent)
        );

        assert_eq!(Method::EventsTriage.capability(), Capability::Read);
        assert_eq!(Method::TriageList.capability(), Capability::Read);
        assert_eq!(Method::TriageDismissEvent.capability(), Capability::Operate);

        let req_get = Request {
            id: 1,
            method: "events.triage".into(),
            params: json!({"bridge": "slack", "id": "slack:msg:C0123:1"}),
        };
        let parsed_get = Params::parse(&req_get).unwrap();
        assert_eq!(parsed_get.method(), Method::EventsTriage);
        assert_eq!(parsed_get.to_value().unwrap(), req_get.params);

        let req_list = Request {
            id: 2,
            method: "triage.list".into(),
            params: Value::Null,
        };
        let parsed_list = Params::parse(&req_list).unwrap();
        assert_eq!(parsed_list.method(), Method::TriageList);

        let req_dismiss = Request {
            id: 3,
            method: "triage.dismiss_event".into(),
            params: json!({"bridge": "slack", "id": "slack:msg:C0123:1"}),
        };
        let parsed_dismiss = Params::parse(&req_dismiss).unwrap();
        assert_eq!(parsed_dismiss.method(), Method::TriageDismissEvent);
        assert_eq!(parsed_dismiss.to_value().unwrap(), req_dismiss.params);

        let _: <DismissTriageEvent as Call>::Result = Empty {};
    }

    #[test]
    fn replay_triage_defaults_round_trip_and_validation() {
        assert_eq!(ReplayTriage::METHOD, Method::TriageReplay);
        assert_eq!(Method::parse("triage.replay"), Some(Method::TriageReplay));
        assert_eq!(Method::TriageReplay.capability(), Capability::Decide);

        let default_req: ReplayTriage = serde_json::from_value(json!({
            "selection": {
                "kind": "events",
                "events": [{"bridge": "slack", "id": "slack:msg:C0123:1"}]
            }
        }))
        .unwrap();
        assert_eq!(default_req.context, ReplayContext::AtThatTime);
        assert!(default_req.dry_run);
        assert_eq!(default_req.check(), Ok(()));
        round_trip(&default_req);

        // Empty and >MAX_REPLAY_EVENTS are refused.
        let empty = ReplayTriage {
            selection: ReplaySelection::Events { events: Vec::new() },
            context: ReplayContext::Now,
            dry_run: false,
        };
        assert_eq!(
            empty
                .check()
                .unwrap_err()
                .into_iter()
                .map(|p| p.path)
                .collect::<Vec<_>>(),
            ["selection.events"]
        );

        let too_many = ReplayTriage {
            selection: ReplaySelection::Events {
                events: vec![
                    EventRef {
                        bridge: "slack".parse().unwrap(),
                        id: "slack:msg:C0123:1".parse().unwrap(),
                    };
                    MAX_REPLAY_EVENTS as usize + 1
                ],
            },
            context: ReplayContext::Now,
            dry_run: true,
        };
        assert_eq!(
            too_many
                .check()
                .unwrap_err()
                .into_iter()
                .map(|p| p.path)
                .collect::<Vec<_>>(),
            ["selection.events"]
        );

        // Range selection: from < to passes; from >= to fails; limit clamps to 1..=MAX_REPLAY_EVENTS.
        let range = ReplayTriage {
            selection: ReplaySelection::Range {
                from: T1.parse().unwrap(),
                to: T2.parse().unwrap(),
                bridge: Some("slack".parse().unwrap()),
                limit: None,
            },
            context: ReplayContext::Now,
            dry_run: false,
        };
        assert_eq!(range.check(), Ok(()));
        assert_eq!(range.limit(), MAX_REPLAY_EVENTS);
        round_trip(&range);

        let range_zero = ReplayTriage {
            selection: ReplaySelection::Range {
                from: T1.parse().unwrap(),
                to: T2.parse().unwrap(),
                bridge: None,
                limit: Some(0),
            },
            context: ReplayContext::AtThatTime,
            dry_run: true,
        };
        assert_eq!(range_zero.limit(), 1);

        let range_over = ReplayTriage {
            selection: ReplaySelection::Range {
                from: T1.parse().unwrap(),
                to: T2.parse().unwrap(),
                bridge: None,
                limit: Some(MAX_REPLAY_EVENTS + 99),
            },
            context: ReplayContext::AtThatTime,
            dry_run: true,
        };
        assert_eq!(range_over.limit(), MAX_REPLAY_EVENTS);

        let bad_range = ReplayTriage {
            selection: ReplaySelection::Range {
                from: T2.parse().unwrap(),
                to: T1.parse().unwrap(),
                bridge: None,
                limit: None,
            },
            context: ReplayContext::AtThatTime,
            dry_run: true,
        };
        assert_eq!(
            bad_range
                .check()
                .unwrap_err()
                .into_iter()
                .map(|p| p.path)
                .collect::<Vec<_>>(),
            ["selection.to"]
        );

        let result = ReplayTriageResult {
            items: vec![ReplayComparison {
                bridge: "slack".parse().unwrap(),
                event_id: "slack:msg:C0123:1".parse().unwrap(),
                event_title: "Direct question".into(),
                occurred_at: T1.parse().unwrap(),
                old: Some(sample_decision()),
                new: sample_decision(),
                changed: true,
            }],
            dry_run: false,
            executed_runs: vec![SES.parse().unwrap()],
            cost_micros: 15_000,
        };
        round_trip(&result);
    }
}
