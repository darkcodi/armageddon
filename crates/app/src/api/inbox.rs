//! The Inbox as the app knows it: the `inbox` topic's snapshot with its pushes applied, and the
//! answers of the actions the app sends.
//!
//! - **Rows, newest first.** A `row` push replaces the row with its id, or puts a new one in by
//!   `created_at`. A row out of the Inbox's states leaves the list.
//! - **The card shown keeps a row that left.** A `removed` push carries the row's final brief
//!   ("Sent at 11:24"); the last few are kept in [`InboxState::gone`] for the card that shows one.
//!   A row removed while it still needs you (moved past the snapshot's bound by newer ones)
//!   isn't: its card goes with it.
//! - **An answer never rolls back a push.** A brief carries no sequence number, and the daemon
//!   writes a method's answer and the topic's pushes on one socket in either order. An action's
//!   answer replaces its row only when nothing about that row came from the daemon after the
//!   call was sent ([`InboxState::mark`]); otherwise the pushes stand, and they end right, since
//!   every change is pushed and pushes come in seq order.

use std::collections::{HashMap, VecDeque};

use armageddon_proto::local_api::ProposalId;
use armageddon_proto::local_api::agents::asks::AskRow;
use armageddon_proto::local_api::inbox::{Inbox, InboxChange, Summary};
use armageddon_proto::local_api::proposals::{ProposalBrief, ProposalState};
use armageddon_proto::local_api::triage::NeedsYouEvent;
use armageddon_proto::{BridgeId, EventId};

/// How many rows that left the Inbox are kept for the card showing one.
const GONE: usize = 32;

/// The Inbox: its rows, what is left out, its summary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InboxState {
    /// Newest first.
    pub rows: Vec<ProposalBrief>,
    /// The oldest rows the daemon left out.
    pub more: u32,
    pub summary: Summary,
    /// Whole waiting asks, newest first.
    pub asks: Vec<AskRow>,
    pub asks_more: u32,
    /// Events flagged as needing you without a playbook, newest first by `triaged_at`.
    pub events: Vec<NeedsYouEvent>,
    /// The oldest needs-you events the daemon left out.
    pub events_more: u32,
    /// Rows that left in a final state, newest last.
    pub gone: VecDeque<ProposalBrief>,
    /// Each row's last word from the daemon: [`InboxState::changes`] then.
    touched: HashMap<ProposalId, u64>,
    /// Snapshots and pushes taken.
    changes: u64,
    /// The last snapshot, as `changes` counted it.
    snapshot_at: u64,
}

/// Whether a proposal in `state` is one of the Inbox's rows: it waits for you, counts down or
/// is being sent. Anything decided, deferred or hidden has left.
pub fn in_inbox(state: &ProposalState) -> bool {
    state.needs_you()
        || matches!(
            state,
            ProposalState::CountingDown { .. } | ProposalState::Sending { .. }
        )
}

fn waiting(row: &AskRow) -> bool {
    row.needs_you && row.state.needs_you()
}

/// A local reveal belongs to one Focus interval on one snapshot. The count
/// may change during that interval as rows arrive and leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Period {
    snapshot: u64,
    start: jiff::Timestamp,
    pub until: jiff::Timestamp,
}

impl InboxState {
    pub(crate) fn period(&self) -> Option<Period> {
        let f = self.summary.focus.as_ref()?;
        Some(Period {
            snapshot: self.epoch(),
            start: f.started_at.as_jiff(),
            until: f.until.as_jiff(),
        })
    }

    /// A new snapshot or a push for this proposal invalidates its controls.
    pub(crate) fn version(&self, id: &ProposalId) -> u64 {
        self.touched.get(id).copied().unwrap_or(self.snapshot_at)
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.snapshot_at
    }

    /// A snapshot, keeping what `before` knew of rows that left.
    pub fn snapshot(inbox: Inbox, before: Option<&InboxState>) -> Self {
        let changes = before.map_or(0, |b| b.changes) + 1;
        let mut rows = inbox.rows;
        rows.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        let mut events = inbox.events;
        events.sort_by_key(|e| std::cmp::Reverse(e.triaged_at));
        Self {
            rows,
            more: inbox.more,
            summary: inbox.summary,
            asks: inbox.asks.into_iter().filter(waiting).collect(),
            asks_more: inbox.asks_more,
            events,
            events_more: inbox.events_more,
            gone: before.map(|b| b.gone.clone()).unwrap_or_default(),
            touched: HashMap::new(),
            changes,
            snapshot_at: changes,
        }
    }

    /// A push.
    pub fn apply(&mut self, change: InboxChange) {
        self.changes += 1;
        match change {
            InboxChange::Row { row } => {
                self.touched.insert(row.id.clone(), self.changes);
                self.put(*row);
            }
            InboxChange::Removed { row } => {
                self.touched.insert(row.id.clone(), self.changes);
                self.rows.retain(|r| r.id != row.id);
                // Still needing you, it was moved past the bound: nothing shows it.
                if row.needs_you {
                    self.gone.retain(|g| g.id != row.id);
                } else {
                    self.keep_gone(*row);
                }
            }
            InboxChange::Summary { summary } => self.summary = summary,
            InboxChange::Ask { ask } => {
                self.asks.retain(|a| a.id != ask.id);
                if !waiting(&ask) {
                    return;
                }
                let at = self
                    .asks
                    .iter()
                    .position(|a| a.asked_at < ask.asked_at)
                    .unwrap_or(self.asks.len());
                self.asks.insert(at, *ask);
            }
            InboxChange::AskRemoved { ask } => self
                .asks
                .retain(|a| a.id != ask.id || a.session != ask.session),
            InboxChange::Event { event } => {
                self.events
                    .retain(|e| e.bridge != event.bridge || e.event_id != event.event_id);
                let at = self
                    .events
                    .iter()
                    .position(|e| e.triaged_at < event.triaged_at)
                    .unwrap_or(self.events.len());
                self.events.insert(at, *event);
            }
            InboxChange::EventRemoved { event } => {
                self.events
                    .retain(|e| e.bridge != event.bridge || e.event_id != event.event_id);
            }
        }
    }

    /// The needs-you event with `(bridge, event_id)`, if present.
    pub fn find_event(&self, bridge: &BridgeId, event_id: &EventId) -> Option<&NeedsYouEvent> {
        self.events
            .iter()
            .find(|e| &e.bridge == bridge && &e.event_id == event_id)
    }

    /// What the daemon has said so far, to give with an action's call: its answer applies only
    /// if nothing about its row comes after.
    pub fn mark(&self) -> u64 {
        self.changes
    }

    /// An action's answer, for a call sent at `mark`. Whether it was taken.
    pub fn answer(&mut self, brief: ProposalBrief, mark: u64) -> bool {
        let newer =
            self.snapshot_at > mark || self.touched.get(&brief.id).is_some_and(|at| *at > mark);
        if newer {
            return false;
        }
        self.put(brief);
        true
    }

    /// The row with `id`, or its final brief if it left.
    pub fn find(&self, id: &ProposalId) -> Option<&ProposalBrief> {
        self.rows
            .iter()
            .find(|r| &r.id == id)
            .or_else(|| self.gone.iter().rev().find(|r| &r.id == id))
    }

    /// Replaces or puts in a row; one out of the Inbox's states leaves, kept for its card.
    fn put(&mut self, brief: ProposalBrief) {
        if !in_inbox(&brief.state) {
            self.rows.retain(|r| r.id != brief.id);
            self.keep_gone(brief);
            return;
        }
        self.gone.retain(|g| g.id != brief.id);
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == brief.id) {
            *row = brief;
            return;
        }
        let at = self
            .rows
            .iter()
            .position(|r| r.created_at < brief.created_at)
            .unwrap_or(self.rows.len());
        self.rows.insert(at, brief);
    }

    fn keep_gone(&mut self, brief: ProposalBrief) {
        self.gone.retain(|g| g.id != brief.id);
        self.gone.push_back(brief);
        while self.gone.len() > GONE {
            self.gone.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::{Value, json};

    use super::*;

    /// The local API's example `inbox` topic: its snapshot and its pushes.
    fn golden() -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/local_api/topics/inbox.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn inbox() -> InboxState {
        let snapshot = golden()["response"]["result"]["snapshot"].clone();
        InboxState::snapshot(serde_json::from_value(snapshot).unwrap(), None)
    }

    /// The golden's `n`th push.
    fn push(n: usize) -> InboxChange {
        serde_json::from_value(golden()["pushes"][n]["data"].clone()).unwrap()
    }

    fn row(change: &InboxChange) -> ProposalBrief {
        match change {
            InboxChange::Row { row } | InboxChange::Removed { row } => (**row).clone(),
            other => panic!("not a row: {other:?}"),
        }
    }

    fn id(n: u8) -> ProposalId {
        format!("prop_01JFP00000000000000000000{n}")
            .parse()
            .unwrap()
    }

    fn ids(inbox: &InboxState) -> Vec<String> {
        inbox.rows.iter().map(|r| r.id.to_string()).collect()
    }

    /// The reaction counting down: sending (5121), then sent and removed (5122).
    #[test]
    fn a_row_push_replaces_it_and_removed_keeps_its_last_brief() {
        let mut inbox = inbox();
        assert_eq!(inbox.rows.len(), 8);
        let order = ids(&inbox);
        inbox.apply(push(0));
        assert_eq!(ids(&inbox), order, "replaced in its place");
        assert!(matches!(
            inbox.find(&id(5)).unwrap().state,
            ProposalState::Sending { .. }
        ));
        inbox.apply(push(1));
        assert!(!inbox.rows.iter().any(|r| r.id == id(5)));
        assert!(matches!(
            inbox.find(&id(5)).unwrap().state,
            ProposalState::Sent { .. }
        ));
        inbox.apply(push(2));
        assert_eq!(inbox.summary.needs_you, 8);
    }

    /// A new row goes in by when it was made, newest first.
    #[test]
    fn a_new_row_goes_in_by_its_time() {
        let mut inbox = inbox();
        let mut brief = inbox.rows[3].clone();
        brief.id = "prop_01JFP0000000000000000000NE".parse().unwrap();
        brief.created_at = inbox.rows[0].created_at;
        inbox.apply(InboxChange::Row {
            row: Box::new(brief.clone()),
        });
        assert_eq!(inbox.rows.len(), 9);
        let at = inbox.rows.iter().position(|r| r.id == brief.id).unwrap();
        assert!(
            inbox.rows[..at]
                .iter()
                .all(|r| r.created_at >= brief.created_at)
        );
        assert!(
            inbox.rows[at + 1..]
                .iter()
                .all(|r| r.created_at <= brief.created_at)
        );
    }

    /// A row moved past the snapshot's bound while it still needs you leaves the list and keeps
    /// no card.
    #[test]
    fn removed_while_needing_you_leaves_nothing() {
        let mut inbox = inbox();
        let pending = inbox.rows.iter().find(|r| r.needs_you).unwrap().clone();
        inbox.apply(InboxChange::Removed {
            row: Box::new(pending.clone()),
        });
        assert!(inbox.find(&pending.id).is_none());
    }

    /// Correction 1: the approve's answer ("sending") came after the push that says sent. It is
    /// dropped, and the row stays as the push left it.
    #[test]
    fn an_answer_after_a_newer_push_is_dropped() {
        let mut inbox = inbox();
        let mark = inbox.mark();
        let sending = row(&push(0));
        inbox.apply(push(1));
        assert!(!inbox.answer(sending, mark));
        assert!(matches!(
            inbox.find(&id(5)).unwrap().state,
            ProposalState::Sent { .. }
        ));
        assert!(!inbox.rows.iter().any(|r| r.id == id(5)));
    }

    /// The other order: the answer first, then the pushes, which end it right.
    #[test]
    fn an_answer_before_the_pushes_replaces_its_row_at_once() {
        let mut inbox = inbox();
        let mark = inbox.mark();
        assert!(inbox.answer(row(&push(0)), mark));
        assert!(matches!(
            inbox.find(&id(5)).unwrap().state,
            ProposalState::Sending { .. }
        ));
        inbox.apply(push(0));
        inbox.apply(push(1));
        assert!(matches!(
            inbox.find(&id(5)).unwrap().state,
            ProposalState::Sent { .. }
        ));
    }

    /// A push for another row doesn't stop an answer; a snapshot since the call does.
    #[test]
    fn only_news_of_its_own_row_or_a_snapshot_stops_an_answer() {
        let mut inbox = inbox();
        let mark = inbox.mark();
        inbox.apply(push(3));
        assert!(inbox.answer(row(&push(0)), mark), "5124 is Dana's reply");
        let mark = inbox.mark();
        let again =
            serde_json::from_value(golden()["response"]["result"]["snapshot"].clone()).unwrap();
        inbox = InboxState::snapshot(again, Some(&inbox));
        assert!(!inbox.answer(row(&push(1)), mark));
    }

    /// A decided answer takes its row out; the card keeps it.
    #[test]
    fn an_answer_out_of_the_inbox_takes_the_row_out() {
        let mut inbox = inbox();
        let mut rejected = inbox.rows[1].clone();
        rejected.state = serde_json::from_value(json!({
            "state": "rejected", "at": "2026-12-15T11:24:00Z"
        }))
        .unwrap();
        let mark = inbox.mark();
        assert!(inbox.answer(rejected.clone(), mark));
        assert!(!inbox.rows.iter().any(|r| r.id == rejected.id));
        assert_eq!(inbox.find(&rejected.id), Some(&rejected));
    }

    /// The golden's Splunk ask leaves and comes back.
    #[test]
    fn an_ask_is_held_until_it_leaves() {
        let mut inbox = inbox();
        let rows = inbox.rows.len();
        assert_eq!(inbox.asks.len(), 1);
        let pushes = golden()["pushes"].as_array().unwrap().clone();
        let at = |kind: &str| {
            pushes
                .iter()
                .position(|p| p["data"]["change"] == kind)
                .unwrap()
        };
        inbox.apply(push(at("ask_removed")));
        assert!(inbox.asks.is_empty());
        inbox.apply(push(at("ask")));
        assert_eq!(inbox.asks.len(), 1);
        inbox.apply(push(at("ask")));
        assert_eq!(inbox.asks.len(), 1, "the same ask again replaces it");
        assert_eq!(inbox.rows.len(), rows, "no row comes of an ask");
    }

    fn sample_event(bridge: &str, id: &str, triaged_at: &str, title: &str) -> NeedsYouEvent {
        NeedsYouEvent {
            bridge: bridge.parse().unwrap(),
            event_id: id.parse().unwrap(),
            event_revision: 1,
            occurred_at: "2026-12-15T10:00:00Z".parse().unwrap(),
            triaged_at: triaged_at.parse().unwrap(),
            subject: id.parse().unwrap(),
            title: title.into(),
            summary: format!("Summary for {title}"),
            workstream: None,
            reason: "Needs direct attention".into(),
            playbook: None,
            runs: Vec::new(),
        }
    }

    /// Needs-you events sort newest first by `triaged_at`, replace in place by `(bridge, event_id)`,
    /// and leave cleanly on `EventRemoved`.
    #[test]
    fn event_pushes_insert_replace_sort_and_remove() {
        let older = sample_event(
            "source-a",
            "source-a:msg:1",
            "2026-12-15T10:05:00Z",
            "Older",
        );
        let newer = sample_event(
            "source-a",
            "source-a:msg:2",
            "2026-12-15T10:15:00Z",
            "Newer",
        );
        let mut raw = Inbox::new(Vec::new(), 0, Summary::default());
        raw.events = vec![older.clone(), newer.clone()];
        raw.events_more = 4;

        let mut state = InboxState::snapshot(raw, None);
        assert_eq!(state.events_more, 4);
        assert_eq!(
            state
                .events
                .iter()
                .map(|e| e.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Newer", "Older"]
        );

        // Insert a middle event between Newer and Older.
        let middle = sample_event(
            "source-b",
            "source-a:msg:1",
            "2026-12-15T10:10:00Z",
            "Middle on another bridge",
        );
        state.apply(InboxChange::Event {
            event: Box::new(middle.clone()),
        });
        assert_eq!(
            state
                .events
                .iter()
                .map(|e| e.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Newer", "Middle on another bridge", "Older"]
        );

        // Replace `older` with a newer `triaged_at` and revision: moves to the top without touching
        // the same `event_id` on `source-b`.
        let mut updated = older.clone();
        updated.event_revision = 2;
        updated.triaged_at = "2026-12-15T10:20:00Z".parse().unwrap();
        updated.title = "Older revised".into();
        state.apply(InboxChange::Event {
            event: Box::new(updated.clone()),
        });
        assert_eq!(
            state
                .events
                .iter()
                .map(|e| e.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Older revised", "Newer", "Middle on another bridge"]
        );
        assert_eq!(
            state
                .find_event(&updated.bridge, &updated.event_id)
                .map(|e| e.event_revision),
            Some(2)
        );

        // Remove `older` only; `middle` on `source-b` stays.
        state.apply(InboxChange::EventRemoved {
            event: Box::new(updated.clone()),
        });
        assert_eq!(
            state
                .events
                .iter()
                .map(|e| e.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Newer", "Middle on another bridge"]
        );
        assert!(
            state
                .find_event(&updated.bridge, &updated.event_id)
                .is_none()
        );
        assert!(state.find_event(&middle.bridge, &middle.event_id).is_some());

        // Removing an already-absent event is a clean no-op.
        state.apply(InboxChange::EventRemoved {
            event: Box::new(updated),
        });
        assert_eq!(state.events.len(), 2);
    }
}
