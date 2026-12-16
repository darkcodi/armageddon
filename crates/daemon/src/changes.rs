//! Which bridges changed since the local API last looked: their state or facts, their scopes, or
//! their removal. Every part of the daemon that changes a fact a bridge's status is made of
//! marks it here (a health round, a status push, a supervisor event, the registry), so the
//! topics task (`api::topics`) recomputes each status on every fact, not only when asked, and a
//! status that turns and turns back still gets a fresh `since`.
//!
//! A mark takes a std mutex for an insert and wakes the task. Nothing waits on the task, and
//! the sets hold each bridge at most once, so a burst of marks coalesces into one recompute and
//! memory stays bounded by the bridges.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

use armageddon_proto::BridgeId;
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
}

impl Dirty {
    pub fn is_empty(&self) -> bool {
        self.bridges.is_empty() && self.coverage.is_empty() && self.removed.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct Changes {
    dirty: Mutex<Dirty>,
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
}
