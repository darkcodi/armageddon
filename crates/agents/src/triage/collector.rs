//! Bursts: events wait a little so they are triaged together, in one call (vision: "one
//! batched call per burst of events, never one per message").
//!
//! Pure, with no clock of its own: the daemon passes its monotonic now and wakes at
//! [`Collector::next_deadline`].

use std::time::{Duration, Instant};

use super::TriageEvent;

/// A burst flushes after this long with no new event: a thread's quick replies land in one
/// burst, and a mention waits only about this long.
pub const QUIET: Duration = Duration::from_secs(10);
/// …or once its oldest event has waited this long, so a channel that never goes quiet
/// still flushes every minute.
pub const MAX_AGE: Duration = Duration::from_secs(60);
/// …or at this many events: one call's worth.
pub const MAX_EVENTS: usize = 25;

/// Gathers events into bursts.
#[derive(Debug)]
pub struct Collector {
    quiet: Duration,
    max_age: Duration,
    max_events: usize,
    pending: Vec<TriageEvent>,
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new(QUIET, MAX_AGE, MAX_EVENTS)
    }
}

impl Collector {
    pub fn new(quiet: Duration, max_age: Duration, max_events: usize) -> Self {
        Self {
            quiet,
            max_age,
            max_events: max_events.max(1),
            pending: Vec::new(),
            first: None,
            last: None,
        }
    }

    /// Adds an event; the burst, if this one fills it. An event already waiting (an edit
    /// before triage) is replaced where it stands.
    pub fn push(&mut self, ev: TriageEvent, now: Instant) -> Option<Vec<TriageEvent>> {
        match self
            .pending
            .iter_mut()
            .find(|p| p.bridge == ev.bridge && p.event.id == ev.event.id)
        {
            Some(p) => *p = ev,
            None => self.pending.push(ev),
        }
        self.first.get_or_insert(now);
        self.last = Some(now);
        (self.pending.len() >= self.max_events).then(|| self.take())
    }

    /// The burst, if it is due at `now`.
    pub fn due(&mut self, now: Instant) -> Option<Vec<TriageEvent>> {
        let at = self.next_deadline()?;
        (now >= at).then(|| self.take())
    }

    /// When the waiting burst is due; `None` when nothing waits.
    pub fn next_deadline(&self) -> Option<Instant> {
        let quiet = self.last? + self.quiet;
        let age = self.first? + self.max_age;
        Some(quiet.min(age))
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// A skipped edit supersedes a pending revision of this event too.
    pub(crate) fn remove(&mut self, ev: &TriageEvent) {
        self.pending
            .retain(|p| p.bridge != ev.bridge || p.event.id != ev.event.id);
        if self.pending.is_empty() {
            self.first = None;
            self.last = None;
        }
    }

    pub(crate) fn take(&mut self) -> Vec<TriageEvent> {
        self.first = None;
        self.last = None;
        std::mem::take(&mut self.pending)
    }
}
