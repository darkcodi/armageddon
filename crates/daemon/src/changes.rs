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
//! differs. A notice is a moment, not state, so it isn't marked but queued, one per transition,
//! in order: at most [`MAX_NOTICES`], the oldest dropped past it with a warning.

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use armageddon_proto::local_api::{NoticeKind, ProposalId};
use armageddon_proto::{BridgeId, Timestamp};
use tokio::sync::Notify;

/// What changed, by bridge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dirty {
    /// Its state, or a fact beside it (hello, enabled, errors, `restart_required`, last seen).
    pub bridges: BTreeSet<BridgeId>,
    /// Its scopes' coverage: a scan report stored, or a new hello.
    pub coverage: BTreeSet<BridgeId>,
    /// Removed: its scopes and its row go.
    pub removed: BTreeSet<BridgeId>,
    /// A proposal changed: the Inbox is read again.
    pub proposals: bool,
    /// A workstream changed: the list is read again.
    pub workstreams: bool,
}

impl Dirty {
    pub fn is_empty(&self) -> bool {
        self.bridges.is_empty()
            && self.coverage.is_empty()
            && self.removed.is_empty()
            && !self.proposals
            && !self.workstreams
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

#[derive(Debug, Default)]
pub struct Changes {
    dirty: Mutex<Dirty>,
    notices: Mutex<VecDeque<Queued>>,
    wake: Notify,
}

impl Changes {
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

    /// The bridge's coverage changed: a report stored, or the scopes a hello declares.
    pub fn coverage(&self, id: &BridgeId) {
        self.dirty().coverage.insert(id.clone());
        self.wake.notify_one();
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

    /// A workstream changed.
    pub fn workstreams(&self) {
        self.dirty().workstreams = true;
        self.wake.notify_one();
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
}
