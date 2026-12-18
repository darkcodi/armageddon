//! Which bridges changed since the local API last looked: their state or facts, their scopes, or
//! their removal. Every part of the daemon that changes a fact a bridge's status is made of
//! marks it here (a health round, a status push, a supervisor event, the registry), so the
//! topics task (`api::topics`) recomputes each status on every fact, not only when asked, and a
//! status that turns and turns back still gets a fresh `since`.
//!
//! A mark takes a std mutex for an insert and wakes the task. Nothing waits on the task, and
//! the sets hold each bridge at most once, so a burst of marks coalesces into one recompute and
//! memory stays bounded by the bridges.
//!
//! The proposals and the workstreams are marked the same way, by the executor's carry and by
//! each call's own store job, inside that job: the task reads the store again and pushes what
//! differs. A proposal notice is queued once per transition, in order: at most
//! [`MAX_NOTICES`], the oldest dropped past it with a warning. Health notices
//! come from the publisher's observations of the marked facts.
//!
//! Activity is queued too, as what to read again when the task drains it: the proposals marked
//! (an item that changes with its proposal is found through it) and the items core names apart
//! (`Executed::activity`: those whose state changed past their proposal's). Each once however
//! often it is queued before the drain; at most [`MAX_ACTIVITY`] of each, the oldest dropped
//! past it with a warning. A workstream archived or brought back changes which
//! items Activity lists at all: that is marked apart, `activity_reset`, and the task tells every
//! `activity` subscriber to take a fresh snapshot.

//!
//! Pins are queued as their changes, in the order their store jobs committed them: each writer
//! queues inside its own job ([`Changes::pins`]), and the task drains them inside a store job,
//! with the `pins` snapshot it answers a subscribe with. At most [`MAX_PIN_CHANGES`]: past it
//! the queue is dropped with a warning and every subscriber starts again from a snapshot.
//!
//! The host marks session changes in the committing job ([`Changes::session`]), which reads the
//! workstreams again too: a board card's agent and line are its sessions' states and asks. Every
//! writer of a session or an ask marks it, the Coder's job store's included. [`agents`] also keeps the
//! final rows of ended asks and the latest change to each watched transcript entry.
//! The publisher drains those queues alongside the snapshots they belong to.

pub(crate) mod agents;

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use armageddon_proto::local_api::{
    ActivityId, NoticeKind, ProposalId, WorkstreamId, workstreams::MAX_WORKSTREAMS,
};
use armageddon_proto::{BridgeId, ScopeId, Timestamp};
use tokio::sync::Notify;

/// What changed, by bridge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dirty {
    /// A session changed. Refresh the list and watched heads.
    pub agents: bool,
    /// Its state, or a fact beside it (hello, enabled, errors, `restart_required`, last seen).
    pub bridges: BTreeSet<BridgeId>,
    /// Its scopes' coverage: a scan report stored, or a new hello.
    pub coverage: BTreeSet<BridgeId>,
    /// Removed: its scopes and its row go.
    pub removed: BTreeSet<BridgeId>,
    /// A change of endpoint or enabled state ends the old health watch, even
    /// when the final view looks exactly as it did before the change.
    pub(crate) health_reset: BTreeSet<BridgeId>,
    /// Scopes continuously declared across all hellos in this batch.
    pub(crate) kept: BTreeMap<BridgeId, BTreeSet<ScopeId>>,
    /// A proposal changed: the Inbox is read again.
    pub proposals: bool,
    /// First run, a schedule or a sheet's seen state changed.
    pub briefings: bool,
    /// A workstream changed: the list is read again.
    pub workstreams: bool,
    /// Activity items were queued: the task drains them.
    pub activity: bool,
    /// A workstream entered or left Archived: Activity's set changed under its subscribers.
    pub activity_reset: bool,
    /// Pin changes were queued: the task drains them.
    pub pins: bool,
    /// Bridges whose built-in My MRs pin may have changed (a `change.*` or `pipeline.*`
    /// event, or a new hello).
    pub my_mrs: BTreeSet<BridgeId>,
}

impl Dirty {
    pub fn is_empty(&self) -> bool {
        self.bridges.is_empty()
            && self.coverage.is_empty()
            && self.removed.is_empty()
            && !self.proposals
            && !self.briefings
            && !self.agents
            && !self.workstreams
            && !self.activity
            && !self.activity_reset
            && !self.pins
            && self.my_mrs.is_empty()
    }
}

/// How many notices wait for the task at most. The task drains them at every wake, so this
/// is never reached unless it is stuck.
pub const MAX_NOTICES: usize = 4096;

/// A notice waiting to be pushed: its proposal's brief is read when it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub at: Timestamp,
    pub what: NoticeKind,
    pub proposal: ProposalId,
}

/// How many Activity items wait for the task at most, as [`MAX_NOTICES`].
pub const MAX_ACTIVITY: usize = 4096;

/// What to read again of Activity, as the task drains it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityQueued {
    /// The proposals whose items to read, oldest queued first.
    pub of: Vec<ProposalId>,
    /// The items core named, oldest queued first.
    pub named: Vec<ActivityId>,
}

/// Values waiting, oldest first, each once, at most [`MAX_ACTIVITY`].
#[derive(Debug)]
struct Unique<T> {
    order: VecDeque<T>,
    queued: HashSet<T>,
}

impl<T> Default for Unique<T> {
    fn default() -> Self {
        Self {
            order: VecDeque::new(),
            queued: HashSet::new(),
        }
    }
}

impl<T: Clone + Eq + std::hash::Hash> Unique<T> {
    fn push(&mut self, value: T) {
        if self.queued.contains(&value) {
            return;
        }
        if self.order.len() >= MAX_ACTIVITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.queued.remove(&oldest);
            tracing::warn!("an Activity read was dropped: more than {MAX_ACTIVITY} waited");
        }
        self.queued.insert(value.clone());
        self.order.push_back(value);
    }

    fn take(&mut self) -> Vec<T> {
        self.queued.clear();
        self.order.drain(..).collect()
    }
}

/// How many pin changes wait for the task at most. Each is a whole pin, and the task drains them
/// at every wake, so this is never reached unless it is stuck.
pub const MAX_PIN_CHANGES: usize = 256;

/// The pin changes queued, in store order, as the task drains them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinsQueued {
    pub changes: Vec<armageddon_proto::local_api::pins::PinsChange>,
    /// Changes were dropped: each subscriber starts again from a snapshot.
    pub reset: bool,
}

#[derive(Debug, Default)]
struct ActivityQueue {
    of: Unique<ProposalId>,
    named: Unique<ActivityId>,
}

#[derive(Debug, Default)]
pub struct Changes {
    pub(crate) reviews: Notify,
    pub(crate) fixes: Notify,
    pub(crate) ready_fixes: Notify,
    read_guards: std::sync::OnceLock<tokio::sync::watch::Sender<()>>,
    pub(crate) commitments: Notify,
    pub(crate) ready_reviews: Notify,
    pub(crate) incidents: Notify,
    /// An observed failure may have no Coder job yet: the offer loop looks again.
    pub(crate) coders: Notify,
    /// A press on an agent's pin was kept for its owner.
    pub(crate) presses: Notify,
    pub(crate) answers:
        std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<crate::agents::Pending>>,
    pub(crate) intake: std::sync::OnceLock<std::sync::Weak<armageddon_agents::host::Intake>>,
    agents: Mutex<agents::Feed>,
    dirty: Mutex<Dirty>,
    touched: Mutex<HashSet<WorkstreamId>>,
    notices: Mutex<VecDeque<Queued>>,
    activity: Mutex<ActivityQueue>,
    pins: Mutex<PinsQueued>,
    wake: Notify,
}

impl Changes {
    /// In the committing writer job. Only ids cross the channel. The
    /// request table retains the first resolution through shutdown.
    pub(crate) fn requests(&self, receipt: armageddon_core::store::RequestChanges) {
        // Any first settlement can free a slot, including a manual request.
        // Empty sweeps and duplicate outcomes must not keep the worker awake.
        if !receipt.ids.is_empty() {
            self.reviews.notify_one();
            self.fixes.notify_one();
            self.coders.notify_one();
            self.recheck_reads();
        }
        if let Some(tx) = self.answers.get() {
            for a in receipt.answers {
                let _ = tx.send(crate::agents::Pending::from(a));
            }
        }
    }

    // All outstanding fixed reads can lose authority, even those still
    // waiting for publication or capacity on the other bridge.
    pub(crate) fn read_guards(&self) -> tokio::sync::watch::Receiver<()> {
        self.read_guards
            .get_or_init(|| tokio::sync::watch::Sender::new(()))
            .subscribe()
    }

    pub(crate) fn recheck_reads(&self) {
        if let Some(tx) = self.read_guards.get() {
            tx.send_replace(());
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    fn dirty(&self) -> MutexGuard<'_, Dirty> {
        self.dirty.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The bridge's state or facts changed.
    pub fn bridge(&self, id: &BridgeId) {
        self.dirty().bridges.insert(id.clone());
        self.wake.notify_one();
    }

    /// A `change.*` or `pipeline.*` event, or a new hello, arrived for `id`: rebuild its My MRs pin.
    pub fn my_mrs(&self, id: &BridgeId) {
        self.dirty().my_mrs.insert(id.clone());
        self.wake.notify_one();
    }

    /// An agent session or job changed.
    pub fn agents(&self) {
        self.dirty().agents = true;
        self.wake.notify_one();
    }

    /// The bridge's coverage changed: a report stored, or the scopes a hello declares.
    pub fn coverage(&self, id: &BridgeId) {
        self.recheck_reads();
        self.dirty().coverage.insert(id.clone());
        self.wake.notify_one();
    }

    pub(crate) fn scanned(&self, id: &BridgeId, receipt: &armageddon_core::store::ScansReceipt) {
        if receipt.incidents {
            self.incidents.notify_one();
        }
        if receipt.response.accepted > 0 {
            self.coverage(id);
        }
    }

    pub(crate) fn reset_health(&self, id: &BridgeId) {
        let mut dirty = self.dirty();
        dirty.health_reset.insert(id.clone());
        dirty.coverage.insert(id.clone());
        self.wake.notify_one();
    }

    /// Intersect successive declarations so an archive and immediate return
    /// can't look like a recovery. Bounded by the first declaration.
    pub(crate) fn declared(&self, id: &BridgeId, scopes: &[ScopeId]) {
        let mut dirty = self.dirty();
        let current: BTreeSet<_> = scopes.iter().cloned().collect();
        dirty
            .kept
            .entry(id.clone())
            .and_modify(|kept| kept.retain(|s| current.contains(s)))
            .or_insert(current);
        dirty.coverage.insert(id.clone());
        self.wake.notify_one();
    }

    /// A lifecycle change may have arrived during the publisher's store read.
    pub(crate) fn still_watching(&self, id: &BridgeId, scope: Option<&ScopeId>) -> bool {
        let dirty = self.dirty();
        !dirty.removed.contains(id)
            && !dirty.health_reset.contains(id)
            && scope.is_none_or(|s| dirty.kept.get(id).is_none_or(|kept| kept.contains(s)))
    }

    /// The bridge is gone.
    pub fn removed(&self, id: &BridgeId) {
        self.dirty().removed.insert(id.clone());
        self.wake.notify_one();
    }

    /// A proposal changed.
    pub fn proposals(&self) {
        self.dirty().proposals = true;
        self.wake.notify_one();
    }

    pub(crate) fn briefings(&self) {
        self.dirty().briefings = true;
        self.wake.notify_one();
    }

    /// A workstream changed.
    pub fn workstreams(&self) {
        self.recheck_reads();
        self.dirty().workstreams = true;
        self.wake.notify_one();
    }

    // A detail can change without changing its head. Retain one extra
    // id to indicate overflow and force a fresh snapshot in that case.
    pub(crate) fn touch_workstreams(&self, ids: &[WorkstreamId]) {
        let mut touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
        for id in ids {
            if touched.len() > MAX_WORKSTREAMS {
                break;
            }
            touched.insert(id.clone());
        }
        drop(touched);
        self.workstreams();
    }

    pub(crate) fn take_touched(&self) -> HashSet<WorkstreamId> {
        std::mem::take(&mut *self.touched.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Queues a notice, after those queued before it.
    pub fn notice(&self, queued: Queued) {
        let mut notices = self.notices.lock().unwrap_or_else(PoisonError::into_inner);
        if notices.len() >= MAX_NOTICES {
            notices.pop_front();
            tracing::warn!("a notice was dropped: more than {MAX_NOTICES} waited");
        }
        notices.push_back(queued);
        drop(notices);
        self.wake.notify_one();
    }

    /// Queues an Activity item core named: its state changed past its proposal's.
    pub fn activity(&self, id: ActivityId) {
        self.activity_queue().named.push(id);
        self.dirty().activity = true;
        self.wake.notify_one();
    }

    /// Queues a proposal whose Activity items to read again: it changed.
    pub fn activity_of(&self, proposal: ProposalId) {
        self.activity_queue().of.push(proposal);
        self.dirty().activity = true;
        self.wake.notify_one();
    }

    fn activity_queue(&self) -> MutexGuard<'_, ActivityQueue> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What is queued of Activity, leaving nothing.
    pub fn take_activity(&self) -> ActivityQueued {
        let mut queue = self.activity_queue();
        ActivityQueued {
            of: queue.of.take(),
            named: queue.named.take(),
        }
    }

    /// Pin changes, inside the store job that committed them, after those queued before.
    pub fn pins(
        &self,
        changes: impl IntoIterator<Item = armageddon_proto::local_api::pins::PinsChange>,
    ) {
        let mut queued = self.pins.lock().unwrap_or_else(PoisonError::into_inner);
        let before = queued.changes.len();
        queued.changes.extend(changes);
        if queued.changes.len() == before {
            return;
        }
        if queued.changes.len() > MAX_PIN_CHANGES {
            queued.changes.clear();
            queued.reset = true;
            tracing::warn!("pin changes were dropped: more than {MAX_PIN_CHANGES} waited");
        }
        drop(queued);
        self.dirty().pins = true;
        self.wake.notify_one();
    }

    /// The pin changes queued, oldest first, leaving none. Inside a store job, so that they are
    /// exactly those committed before it.
    pub fn take_pins(&self) -> PinsQueued {
        std::mem::take(&mut *self.pins.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// A workstream entered or left Archived.
    pub fn activity_reset(&self) {
        self.dirty().activity_reset = true;
        self.wake.notify_one();
    }

    /// The notices queued, oldest first, leaving none.
    pub fn take_notices(&self) -> Vec<Queued> {
        let mut notices = self.notices.lock().unwrap_or_else(PoisonError::into_inner);
        notices.drain(..).collect()
    }

    /// Everything marked since the last take, leaving nothing marked.
    pub fn take(&self) -> Dirty {
        std::mem::take(&mut *self.dirty())
    }

    /// Returns once something is marked: at once if something was marked since the last wait
    /// (a mark while nobody waits is kept for the next wait).
    pub async fn changed(&self) {
        self.wake.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> BridgeId {
        BridgeId::try_from(s).unwrap()
    }

    /// Pin changes wait in the order queued; past the bound they are dropped for a reset.
    #[test]
    fn pin_changes_are_taken_in_order_and_dropped_for_a_reset_past_the_bound() {
        use armageddon_proto::local_api::pins::PinsChange;
        let removed = |n: usize| PinsChange::Removed {
            id: format!("pin_{n:026}").as_str().try_into().unwrap(),
        };
        let changes = Changes::new();
        changes.pins([]);
        assert!(!changes.take().pins, "nothing queued, nothing marked");
        changes.pins([removed(1), removed(2)]);
        changes.pins([removed(3)]);
        assert!(changes.take().pins);
        let queued = changes.take_pins();
        assert_eq!(queued.changes, [removed(1), removed(2), removed(3)]);
        assert!(!queued.reset);
        assert_eq!(changes.take_pins(), PinsQueued::default());
        changes.pins((0..=MAX_PIN_CHANGES).map(removed));
        let queued = changes.take_pins();
        assert!(queued.changes.is_empty() && queued.reset);
        changes.pins([removed(1)]);
        assert_eq!(changes.take_pins().changes, [removed(1)]);
    }

    #[test]
    fn a_watch_ending_during_a_read_invalidates_only_its_own_pending_notices() {
        let changes = Changes::new();
        let bridge = id("b1");
        let dms = ScopeId::try_from("dms").unwrap();
        let other = ScopeId::try_from("other").unwrap();
        changes.declared(&bridge, std::slice::from_ref(&other));
        changes.declared(&bridge, &[other.clone(), dms.clone()]);
        assert!(!changes.still_watching(&bridge, Some(&dms)));
        assert!(changes.still_watching(&bridge, Some(&other)));
        assert!(changes.still_watching(&bridge, None));
        changes.reset_health(&bridge);
        assert!(!changes.still_watching(&bridge, Some(&other)));
        assert!(!changes.still_watching(&bridge, None));
        assert!(changes.still_watching(&id("b2"), None));
        changes.take();
        changes.removed(&bridge);
        changes.bridge(&bridge);
        assert!(!changes.still_watching(&bridge, None));
    }

    #[tokio::test]
    async fn marks_coalesce_and_a_mark_before_the_wait_is_kept() {
        let changes = Changes::new();
        for _ in 0..1000 {
            changes.bridge(&id("slack"));
        }
        changes.coverage(&id("jira"));
        changes.removed(&id("gitlab"));
        // Marked before anyone waited: the wait returns at once.
        tokio::time::timeout(std::time::Duration::from_secs(1), changes.changed())
            .await
            .unwrap();
        let dirty = changes.take();
        assert_eq!(dirty.bridges.len(), 1);
        assert!(dirty.coverage.contains(&id("jira")));
        assert!(dirty.removed.contains(&id("gitlab")));
        assert!(changes.take().is_empty());
    }

    #[test]
    fn notices_keep_their_order_and_the_oldest_go_past_the_bound() {
        let changes = Changes::new();
        let at: Timestamp = "2026-12-16T10:00:00Z".parse().unwrap();
        let id = |n: usize| ProposalId::try_from(format!("prop_{n:026}").as_str()).unwrap();
        for n in 0..MAX_NOTICES + 2 {
            changes.notice(Queued {
                at,
                what: NoticeKind::Sent,
                proposal: id(n),
            });
        }
        let taken = changes.take_notices();
        assert_eq!(taken.len(), MAX_NOTICES);
        assert_eq!(taken.first().unwrap().proposal, id(2));
        assert_eq!(taken.last().unwrap().proposal, id(MAX_NOTICES + 1));
        assert!(changes.take_notices().is_empty());
        changes.proposals();
        changes.workstreams();
        let dirty = changes.take();
        assert!(dirty.proposals && dirty.workstreams && !dirty.is_empty());
    }

    #[test]
    fn activity_is_queued_once_in_order_and_the_oldest_go_past_the_bound() {
        let changes = Changes::new();
        let item = |n: usize| ActivityId::try_from(format!("actv_{n:026}").as_str()).unwrap();
        let proposal = |n: usize| ProposalId::try_from(format!("prop_{n:026}").as_str()).unwrap();
        changes.activity(item(0));
        changes.activity_of(proposal(1));
        changes.activity(item(1));
        changes.activity(item(0));
        changes.activity_of(proposal(1));
        assert_eq!(
            changes.take_activity(),
            ActivityQueued {
                of: vec![proposal(1)],
                named: vec![item(0), item(1)],
            }
        );
        assert!(changes.take().activity);
        // Taken, it is queued again.
        changes.activity(item(0));
        assert_eq!(changes.take_activity().named, [item(0)]);
        for n in 0..MAX_ACTIVITY + 2 {
            changes.activity_of(proposal(n));
        }
        // One dropped past the bound can be queued again; one still queued can't.
        changes.activity_of(proposal(0));
        changes.activity_of(proposal(5));
        let taken = changes.take_activity().of;
        assert_eq!(taken.len(), MAX_ACTIVITY);
        assert_eq!(taken.first().unwrap(), &proposal(3));
        assert_eq!(taken.last().unwrap(), &proposal(0));
        assert_eq!(changes.take_activity(), ActivityQueued::default());
        changes.activity_reset();
        assert!(changes.take().activity_reset);
    }
}
