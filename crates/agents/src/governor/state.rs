//! The governor's state: pure, behind one lock, never held across an await.

use std::collections::{BTreeSet, HashMap, VecDeque};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use tokio::sync::oneshot;

use super::day::day_of;
use super::{Limits, Refused};
use crate::model::AgentKind;

/// What a waiter is told: it may take its permit, or it never will.
pub(super) type Admission = Result<(), Refused>;

#[derive(Debug)]
pub(super) struct Waiter {
    pub key: u64,
    pub since: Timestamp,
    /// The session it would run, when it is one: what [`super::Governor::waiting`] names.
    pub session: Option<String>,
    pub tx: oneshot::Sender<Admission>,
}

/// What a role, or all of them, is using today.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Use {
    pub running: u32,
    pub failed: u32,
}

#[derive(Debug)]
pub(super) struct State {
    pub limits: Limits,
    /// The local day for failure counts.
    pub day: Date,
    pub roles: HashMap<AgentKind, Use>,
    pub total: Use,
    pub queues: HashMap<AgentKind, VecDeque<Waiter>>,
    /// Admitted by `dispatch`, not yet taken by their `permit()`.
    pub admitted: BTreeSet<u64>,
    pub next_key: u64,
}

impl State {
    pub fn new(limits: Limits, day: Date) -> Self {
        Self {
            limits,
            day,
            roles: AgentKind::ALL
                .iter()
                .map(|r| (*r, Use::default()))
                .collect(),
            total: Use::default(),
            queues: AgentKind::ALL
                .iter()
                .map(|r| (*r, VecDeque::new()))
                .collect(),
            admitted: BTreeSet::new(),
            next_key: 0,
        }
    }

    fn role(&mut self, role: AgentKind) -> &mut Use {
        self.roles.entry(role).or_default()
    }

    /// Reset failure counts when the local date advances.
    pub fn roll(&mut self, now: Timestamp, tz: &TimeZone) {
        let d = day_of(now, tz);
        if d > self.day {
            self.day = d;
            for u in self
                .roles
                .values_mut()
                .chain(std::iter::once(&mut self.total))
            {
                u.failed = 0;
            }
        }
    }

    pub fn disabled(&self, role: AgentKind) -> bool {
        self.limits.of(role).at_once == 0 || self.limits.total.at_once == 0
    }

    fn has_slot(&self, role: AgentKind) -> bool {
        self.total.running < self.limits.total.at_once
            && self
                .roles
                .get(&role)
                .is_none_or(|u| u.running < self.limits.of(role).at_once)
    }

    pub fn unadmit(&mut self, role: AgentKind) {
        let u = self.role(role);
        u.running = u.running.saturating_sub(1);
        self.total.running = self.total.running.saturating_sub(1);
    }

    pub fn record_failure(&mut self, role: AgentKind) {
        self.role(role).failed += 1;
        self.total.failed += 1;
    }

    /// Takes the waiter out of its queue; whether it was there.
    pub fn remove(&mut self, role: AgentKind, key: u64) -> bool {
        let Some(q) = self.queues.get_mut(&role) else {
            return false;
        };
        let before = q.len();
        q.retain(|w| w.key != key);
        q.len() != before
    }

    /// A disabled role cannot take any slots, even for previously queued runs.
    pub fn refuse_disabled(&mut self) {
        for role in AgentKind::ALL {
            if self.disabled(role)
                && let Some(queue) = self.queues.get_mut(&role)
            {
                for waiter in queue.drain(..) {
                    let _ = waiter.tx.send(Err(Refused::Off));
                }
            }
        }
    }

    /// Admit the oldest eligible waiter. A full role never delays another role.
    pub fn dispatch(&mut self) {
        loop {
            let next = self
                .queues
                .iter()
                .filter(|(role, _)| self.has_slot(**role))
                .filter_map(|(role, q)| q.front().map(|w| (w.key, *role)))
                .min_by_key(|(key, _)| *key);
            let Some((role, waiter)) = next
                .and_then(|(_, role)| self.queues.get_mut(&role)?.pop_front().map(|w| (role, w)))
            else {
                return;
            };
            self.role(role).running += 1;
            self.total.running += 1;
            self.admitted.insert(waiter.key);
            // A waiter gone already is undone by its own guard.
            let _ = waiter.tx.send(Ok(()));
        }
    }
}
