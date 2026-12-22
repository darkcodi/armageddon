//! The governor's state: pure, behind one lock, never held across an await.

use std::collections::{BTreeSet, HashMap, VecDeque};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use tokio::sync::oneshot;

use super::day::{Micros, day_of, micros};
use super::{Limit, Limits, Refused};
use crate::model::AgentKind;

/// What a waiter is told: it may take its permit, or it never will.
pub(super) type Admission = Result<(), Refused>;

#[derive(Debug)]
pub(super) struct Waiter {
    pub key: u64,
    /// The run's most, when it has a budget.
    pub most: Option<Micros>,
    pub since: Timestamp,
    /// The session it would run, when it is one: what [`super::Governor::waiting`] names.
    pub session: Option<String>,
    pub tx: Option<oneshot::Sender<Admission>>,
}

/// What a role, or all of them, is using today.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Use {
    pub running: u32,
    pub reserved: Micros,
    pub spent: Micros,
    pub failed: u32,
}

#[derive(Debug)]
pub(super) struct State {
    pub limits: Limits,
    /// The local day `spent` and `failed` are for.
    pub day: Date,
    pub roles: HashMap<AgentKind, Use>,
    pub total: Use,
    pub queues: HashMap<AgentKind, VecDeque<Waiter>>,
    /// Admitted by `dispatch`, not yet taken by their `permit()`.
    pub admitted: BTreeSet<u64>,
    pub next_key: u64,
}

/// A limit's daily cap, when one is set.
fn per_day(l: Limit) -> Option<Micros> {
    l.per_day.map(|b| micros(b.as_usd()).unwrap_or(0))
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

    /// A new local day starts with nothing spent. Only forward: a clock set back keeps
    /// today's spending, or setting it forward again would hand the day out twice.
    pub fn roll(&mut self, now: Timestamp, tz: &TimeZone) {
        let d = day_of(now, tz);
        if d > self.day {
            self.day = d;
            for u in self
                .roles
                .values_mut()
                .chain(std::iter::once(&mut self.total))
            {
                u.spent = 0;
                u.failed = 0;
            }
        }
    }

    /// Why a run of `most` can never start, if it can't. Money only matters where a daily
    /// cap is set: under one, a run must have a budget, and no more than the day's.
    pub fn never(&self, role: AgentKind, most: Option<Micros>) -> Option<Refused> {
        let (l, t) = (self.limits.of(role), self.limits.total);
        if l.at_once == 0 || t.at_once == 0 {
            return Some(Refused::Off);
        }
        let caps = [per_day(l), per_day(t)];
        match most {
            None if caps.iter().any(Option::is_some) => Some(Refused::NoBudget),
            None => None,
            Some(m) => caps
                .iter()
                .flatten()
                .any(|c| m > *c)
                .then_some(Refused::MoreThanADay),
        }
    }

    fn room(u: Use, l: Limit, most: Option<Micros>) -> (bool, bool) {
        let slot = u.running < l.at_once;
        let money = per_day(l).is_none_or(|cap| {
            u.spent
                .saturating_add(u.reserved)
                .saturating_add(most.unwrap_or(0))
                <= cap
        });
        (slot, money)
    }

    /// Whether a run of `most` fits now: (a slot in both, money in the role's day, money
    /// in the total's day).
    pub fn fits(&self, role: AgentKind, most: Option<Micros>) -> (bool, bool, bool) {
        let u = self.roles.get(&role).copied().unwrap_or_default();
        let (rs, rm) = Self::room(u, self.limits.of(role), most);
        let (ts, tm) = Self::room(self.total, self.limits.total, most);
        (rs && ts, rm, tm)
    }

    fn take_slot(&mut self, role: AgentKind, most: Option<Micros>) {
        let most = most.unwrap_or(0);
        let u = self.role(role);
        u.running += 1;
        u.reserved = u.reserved.saturating_add(most);
        self.total.running += 1;
        self.total.reserved = self.total.reserved.saturating_add(most);
    }

    /// Frees an admitted run's slot and reservation, charging nothing.
    pub fn unadmit(&mut self, role: AgentKind, most: Option<Micros>) {
        let most = most.unwrap_or(0);
        let u = self.role(role);
        u.running = u.running.saturating_sub(1);
        u.reserved = u.reserved.saturating_sub(most);
        self.total.running = self.total.running.saturating_sub(1);
        self.total.reserved = self.total.reserved.saturating_sub(most);
    }

    /// Frees a run's slot and reservation, and counts its charge today if it `counts`.
    pub fn release(
        &mut self,
        role: AgentKind,
        most: Option<Micros>,
        usd: Micros,
        failed: bool,
        counts: bool,
    ) {
        self.unadmit(role, most);
        if counts {
            self.spend(role, usd, failed);
        }
    }

    /// Counts a charge against today.
    pub fn spend(&mut self, role: AgentKind, usd: Micros, failed: bool) {
        let f = u32::from(failed);
        let u = self.role(role);
        u.spent = u.spent.saturating_add(usd);
        u.failed += f;
        self.total.spent = self.total.spent.saturating_add(usd);
        self.total.failed += f;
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

    /// Refuses every waiter, wherever it is in its queue, that can now never start: new
    /// limits can turn its role off, or set a cap it has no budget for or is more than.
    pub fn refuse_never(&mut self) {
        let refused: Vec<(AgentKind, u64, Refused)> = self
            .queues
            .iter()
            .flat_map(|(r, q)| q.iter().map(move |w| (*r, w)))
            .filter_map(|(r, w)| self.never(r, w.most).map(|why| (r, w.key, why)))
            .collect();
        for (role, key, why) in refused {
            let Some(q) = self.queues.get_mut(&role) else {
                continue;
            };
            let Some(i) = q.iter().position(|w| w.key == key) else {
                continue;
            };
            if let Some(mut w) = q.remove(i)
                && let Some(tx) = w.tx.take()
            {
                // A waiter gone already is undone by its own guard.
                let _ = tx.send(Err(why));
            }
        }
    }

    /// Admits every queue's head that fits, in the order they asked, until none does. Only a
    /// role's head is considered: one role's queue never holds up another's, and within a
    /// role it is first in, first out.
    pub fn dispatch(&mut self) {
        loop {
            let mut heads: Vec<(u64, AgentKind)> = self
                .queues
                .iter()
                .filter_map(|(r, q)| q.front().map(|w| (w.key, *r)))
                .collect();
            heads.sort_unstable_by_key(|(k, _)| *k);
            let mut moved = false;
            for (_, role) in heads {
                let Some(most) = self
                    .queues
                    .get(&role)
                    .and_then(|q| q.front())
                    .map(|w| w.most)
                else {
                    continue;
                };
                let refused = self.never(role, most);
                let (slot, rm, tm) = self.fits(role, most);
                if refused.is_none() && !(slot && rm && tm) {
                    continue;
                }
                let Some(mut w) = self.queues.get_mut(&role).and_then(VecDeque::pop_front) else {
                    continue;
                };
                moved = true;
                let admission = match refused {
                    Some(r) => Err(r),
                    None => {
                        self.take_slot(role, most);
                        self.admitted.insert(w.key);
                        Ok(())
                    }
                };
                if let Some(tx) = w.tx.take() {
                    // A waiter gone already is undone by its own guard.
                    let _ = tx.send(admission);
                }
            }
            if !moved {
                return;
            }
        }
    }
}
