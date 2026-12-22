//! Bursts: events wait for a debounce window and respect a cooldown between triage runs
//! (vision: "one batched call per burst of events, never one per message").
//!
//! Schedule: `next_run = max(first_event + debounce, last_run + effective_cooldown)`.
//! Direct messages, mentions, and ticket assignments can use a shorter fast-lane cooldown.
//!
//! Pure, with no clock of its own: the daemon passes its monotonic now and wakes at
//! [`Collector::next_deadline`].

use std::time::{Duration, Instant};

use armageddon_proto::vocab::StandardEventKind;

use super::{CategorizerEvent, EventKey, UnlinkFeedback};

/// How long a burst waits after its first event so quick replies land in one call.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_secs(20);
/// Minimum interval between triage model runs under steady traffic.
pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(300);
/// Shorter cooldown when a waiting burst contains a direct message, mention, or assignment.
pub const DEFAULT_FAST_LANE_COOLDOWN: Option<Duration> = Some(Duration::from_secs(30));
/// Maximum events per burst: one call's worth.
pub const MAX_EVENTS: usize = 25;

/// Debounce and cooldown parameters for [`Collector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollectorTiming {
    pub debounce: Duration,
    pub cooldown: Duration,
    pub fast_lane_cooldown: Option<Duration>,
}

impl Default for CollectorTiming {
    fn default() -> Self {
        Self {
            debounce: DEFAULT_DEBOUNCE,
            cooldown: DEFAULT_COOLDOWN,
            fast_lane_cooldown: DEFAULT_FAST_LANE_COOLDOWN,
        }
    }
}

/// Whether `ev` is directly addressed to the user and qualifies for the fast-lane cooldown.
pub fn is_fast_lane(ev: &CategorizerEvent) -> bool {
    ev.event.mentions_me
        || matches!(
            ev.event.kind.standard(),
            Some(
                StandardEventKind::MessageDm
                    | StandardEventKind::MessageMention
                    | StandardEventKind::TicketMentioned
                    | StandardEventKind::TicketAssigned
            )
        )
}

/// Gathers events into bursts under debounce + cooldown timing.
#[derive(Debug)]
pub struct Collector {
    timing: CollectorTiming,
    max_events: usize,
    pending: Vec<CategorizerEvent>,
    first: Option<Instant>,
    last_run: Option<Instant>,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new(CollectorTiming::default(), MAX_EVENTS)
    }
}

impl Collector {
    pub fn new(timing: CollectorTiming, max_events: usize) -> Self {
        Self {
            timing,
            max_events: max_events.max(1),
            pending: Vec::new(),
            first: None,
            last_run: None,
        }
    }

    pub fn timing(&self) -> CollectorTiming {
        self.timing
    }

    /// Updates debounce and cooldown timing without losing pending events, the first event's
    /// timestamp, or the last run's timestamp.
    pub fn set_timing(&mut self, timing: CollectorTiming) {
        self.timing = timing;
    }

    /// Whether the collector can accept more events before reaching `max_events`.
    pub fn has_capacity(&self) -> bool {
        self.pending.len() < self.max_events
    }

    /// How many more events fit before reaching `max_events`.
    pub fn remaining_capacity(&self) -> usize {
        self.max_events.saturating_sub(self.pending.len())
    }

    /// Whether cooldown since `last_run` has elapsed at `now` (always `true` before the first run).
    pub fn cooldown_elapsed(&self, now: Instant) -> bool {
        self.last_run
            .is_none_or(|last| now >= last + self.effective_cooldown())
    }

    /// Records that a triage model run occurred at `now`.
    pub fn record_run(&mut self, now: Instant) {
        self.last_run = Some(now);
    }

    /// When the last triage run occurred, if any.
    pub fn last_run(&self) -> Option<Instant> {
        self.last_run
    }

    /// Adds an event; returns the burst only if this fills `max_events` AND cooldown has already
    /// elapsed. An event already waiting (an edit before triage) is replaced where it stands.
    pub fn push(&mut self, ev: CategorizerEvent, now: Instant) -> Option<Vec<CategorizerEvent>> {
        self.insert(ev, now);
        (self.pending.len() >= self.max_events && self.cooldown_elapsed(now))
            .then(|| self.take_at(now))
    }

    /// The burst, if it is due at `now`.
    pub fn due(&mut self, now: Instant) -> Option<Vec<CategorizerEvent>> {
        let at = self.next_deadline()?;
        (now >= at).then(|| self.take_at(now))
    }

    /// When the waiting burst is due; `None` when nothing waits.
    pub fn next_deadline(&self) -> Option<Instant> {
        let first_due = self.first? + self.timing.debounce;
        match self.last_run {
            Some(last) => Some(first_due.max(last + self.effective_cooldown())),
            None => Some(first_due),
        }
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn effective_cooldown(&self) -> Duration {
        match self.timing.fast_lane_cooldown {
            Some(fast) if self.pending.iter().any(is_fast_lane) => fast.min(self.timing.cooldown),
            _ => self.timing.cooldown,
        }
    }

    /// Inserts or replaces a pending event without flushing or recording a run.
    pub(crate) fn insert(&mut self, ev: CategorizerEvent, now: Instant) {
        match self
            .pending
            .iter_mut()
            .find(|p| p.bridge == ev.bridge && p.event.id == ev.event.id)
        {
            Some(p) => *p = ev,
            None => self.pending.push(ev),
        }
        self.first.get_or_insert(now);
    }

    /// A skipped edit supersedes a pending revision of this event too. Does not alter `last_run`.
    pub(crate) fn remove(&mut self, ev: &CategorizerEvent) {
        self.pending
            .retain(|p| p.bridge != ev.bridge || p.event.id != ev.event.id);
        if self.pending.is_empty() {
            self.first = None;
        }
    }

    /// Updates the in-batch collapse metadata (`occurrences`, `window_end`, `sample_hosts`,
    /// `unlinked_from`) on a pending representative event identified by `key`.
    pub(crate) fn update_collapse(
        &mut self,
        key: &EventKey,
        occurrences: usize,
        window_end: Option<String>,
        sample_hosts: Vec<String>,
        unlinked_from: Vec<UnlinkFeedback>,
    ) {
        if let Some(p) = self
            .pending
            .iter_mut()
            .find(|p| p.bridge == key.bridge && p.event.id == key.id)
        {
            p.occurrences = occurrences;
            p.window_end = window_end;
            p.sample_hosts = sample_hosts;
            p.unlinked_from = unlinked_from;
        }
    }

    /// Drains pending events without updating `last_run` (call [`Self::record_run`] if a model
    /// call actually ran).
    pub(crate) fn take(&mut self) -> Vec<CategorizerEvent> {
        self.first = None;
        std::mem::take(&mut self.pending)
    }

    pub(crate) fn take_at(&mut self, now: Instant) -> Vec<CategorizerEvent> {
        self.last_run = Some(now);
        self.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::Event;
    use serde_json::{Value, json};

    fn ev(n: usize, kind: &str, extra: Value) -> CategorizerEvent {
        let mut obj = json!({
            "id": format!("slack:msg:C0123:1734259000.{n:06}"),
            "kind": kind,
            "occurred_at": "2026-12-15T09:00:00Z",
            "subject": format!("slack:thread:C0123:{n}"),
        });
        if let (Some(dst), Some(src)) = (obj.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let event: Event = serde_json::from_value(obj).expect("valid event fixture");
        CategorizerEvent::new(event)
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn no_events_has_no_deadline() {
        let mut c = Collector::default();
        assert_eq!(c.next_deadline(), None);
        assert!(c.due(Instant::now()).is_none());
        assert!(c.has_capacity());
    }

    #[test]
    fn single_event_without_prior_run_fires_at_debounce() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        assert!(c.push(ev(1, "message.channel", json!({})), t0).is_none());
        assert_eq!(c.next_deadline(), Some(t0 + DEFAULT_DEBOUNCE));
        assert!(c.due(t0 + secs(19)).is_none());
        let batch = c.due(t0 + secs(20)).expect("due at debounce");
        assert_eq!(batch.len(), 1);
        assert!(c.is_empty());
        assert_eq!(c.next_deadline(), None);
        assert_eq!(c.last_run(), Some(t0 + secs(20)));
    }

    #[test]
    fn multiple_events_over_15s_still_fire_at_first_plus_debounce() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        assert!(c.push(ev(1, "message.channel", json!({})), t0).is_none());
        assert!(
            c.push(ev(2, "message.channel", json!({})), t0 + secs(8))
                .is_none()
        );
        assert!(
            c.push(ev(3, "message.channel", json!({})), t0 + secs(15))
                .is_none()
        );
        assert_eq!(c.next_deadline(), Some(t0 + DEFAULT_DEBOUNCE));
        assert!(c.due(t0 + secs(19)).is_none());
        let batch = c.due(t0 + secs(20)).expect("fires at first + 20s");
        assert_eq!(batch.len(), 3);
    }

    #[test]
    fn after_run_normal_event_waits_for_cooldown() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        c.record_run(t0);
        assert!(
            c.push(ev(1, "message.channel", json!({})), t0 + secs(10))
                .is_none()
        );
        assert_eq!(c.next_deadline(), Some(t0 + DEFAULT_COOLDOWN));
        assert!(c.due(t0 + secs(30)).is_none());
        assert!(c.due(t0 + secs(299)).is_none());
        let batch = c.due(t0 + secs(300)).expect("due at cooldown");
        assert_eq!(batch.len(), 1);
        assert_eq!(c.last_run(), Some(t0 + secs(300)));
    }

    #[test]
    fn steady_stream_reaching_max_events_during_cooldown_does_not_flush_early() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        c.record_run(t0);
        for i in 1..=MAX_EVENTS {
            assert!(
                c.push(ev(i, "message.channel", json!({})), t0 + secs(10))
                    .is_none(),
                "event {i} must not bypass cooldown"
            );
        }
        assert!(!c.has_capacity());
        assert_eq!(c.len(), MAX_EVENTS);
        assert_eq!(c.next_deadline(), Some(t0 + DEFAULT_COOLDOWN));
        assert!(c.due(t0 + secs(299)).is_none());
        let batch = c.due(t0 + DEFAULT_COOLDOWN).expect("flushes at cooldown");
        assert_eq!(batch.len(), MAX_EVENTS);
        assert!(c.has_capacity());
    }

    #[test]
    fn full_burst_flushes_immediately_once_cooldown_has_elapsed() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        c.record_run(t0);
        let t1 = t0 + DEFAULT_COOLDOWN;
        for i in 1..MAX_EVENTS {
            assert!(c.push(ev(i, "message.channel", json!({})), t1).is_none());
        }
        let batch = c
            .push(ev(MAX_EVENTS, "message.channel", json!({})), t1)
            .expect("flushes when full and cooldown elapsed");
        assert_eq!(batch.len(), MAX_EVENTS);
        assert_eq!(c.last_run(), Some(t1));
    }

    #[test]
    fn fast_lane_kinds_and_mentions_me() {
        assert!(!is_fast_lane(&ev(1, "message.channel", json!({}))));
        assert!(is_fast_lane(&ev(
            2,
            "message.channel",
            json!({"mentions_me": true})
        )));
        for kind in [
            "message.dm",
            "message.mention",
            "ticket.mentioned",
            "ticket.assigned",
        ] {
            assert!(
                is_fast_lane(&ev(3, kind, json!({}))),
                "{kind} should be fast lane"
            );
        }
    }

    #[test]
    fn fast_lane_during_cooldown_fires_at_max_of_debounce_and_fast_cooldown() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        c.record_run(t0);

        // Arrives at t0 + 5s: max(t0 + 25s, t0 + 30s) = t0 + 30s.
        assert!(
            c.push(ev(1, "message.dm", json!({})), t0 + secs(5))
                .is_none()
        );
        assert_eq!(c.next_deadline(), Some(t0 + secs(30)));
        assert!(c.due(t0 + secs(29)).is_none());
        assert_eq!(c.due(t0 + secs(30)).map(|b| b.len()), Some(1));

        // Next run at t1 = t0 + 30s; mention arrives at t1 + 20s: max(t1 + 40s, t1 + 30s) = t1 + 40s.
        let t1 = t0 + secs(30);
        assert!(
            c.push(
                ev(2, "message.channel", json!({"mentions_me": true})),
                t1 + secs(20)
            )
            .is_none()
        );
        assert_eq!(c.next_deadline(), Some(t1 + secs(40)));
        assert!(c.due(t1 + secs(39)).is_none());
        assert_eq!(c.due(t1 + secs(40)).map(|b| b.len()), Some(1));
    }

    #[test]
    fn fast_lane_cooldown_is_capped_by_main_cooldown() {
        let t0 = Instant::now();
        let mut c = Collector::new(
            CollectorTiming {
                debounce: secs(5),
                cooldown: secs(15),
                fast_lane_cooldown: Some(secs(30)),
            },
            MAX_EVENTS,
        );
        c.record_run(t0);
        c.push(ev(1, "message.dm", json!({})), t0 + secs(1));
        assert_eq!(c.next_deadline(), Some(t0 + secs(15)));
    }

    #[test]
    fn fast_lane_disabled_waits_full_cooldown() {
        let t0 = Instant::now();
        let mut c = Collector::new(
            CollectorTiming {
                debounce: DEFAULT_DEBOUNCE,
                cooldown: DEFAULT_COOLDOWN,
                fast_lane_cooldown: None,
            },
            MAX_EVENTS,
        );
        c.record_run(t0);
        assert!(
            c.push(ev(1, "message.dm", json!({})), t0 + secs(5))
                .is_none()
        );
        assert_eq!(c.next_deadline(), Some(t0 + DEFAULT_COOLDOWN));
        assert!(c.due(t0 + secs(30)).is_none());
        assert_eq!(c.due(t0 + DEFAULT_COOLDOWN).map(|b| b.len()), Some(1));
    }

    #[test]
    fn set_timing_updates_deadline_without_losing_state() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        c.record_run(t0);
        c.push(ev(1, "message.channel", json!({})), t0 + secs(10));
        assert_eq!(c.next_deadline(), Some(t0 + secs(300)));

        c.set_timing(CollectorTiming {
            debounce: secs(20),
            cooldown: secs(45),
            fast_lane_cooldown: Some(secs(30)),
        });
        assert_eq!(c.len(), 1);
        assert_eq!(c.last_run(), Some(t0));
        assert_eq!(c.next_deadline(), Some(t0 + secs(45)));
        let batch = c.due(t0 + secs(45)).expect("flushes at shortened cooldown");
        assert_eq!(batch.len(), 1);
    }

    #[test]
    fn removing_all_pending_events_clears_deadline_without_setting_last_run() {
        let t0 = Instant::now();
        let mut c = Collector::default();
        let e = ev(1, "message.channel", json!({}));
        c.push(e.clone(), t0);
        assert_eq!(c.next_deadline(), Some(t0 + DEFAULT_DEBOUNCE));
        c.remove(&e);
        assert!(c.is_empty());
        assert_eq!(c.next_deadline(), None);
        assert_eq!(c.last_run(), None);
    }
}
