//! Each bridge's last state, from its hello or its status pushes (SPEC §7.4, §8.5), for the
//! local API to show. Kept in memory: a restart starts empty until the next hello.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use armageddon_proto::{BridgeId, BridgeState, Timestamp};

use crate::changes::Changes;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeStatus {
    pub state: BridgeState,
    pub message: Option<String>,
    /// When the bridge expects the condition to end.
    pub until: Option<Timestamp>,
    /// When the daemon received it.
    pub at: jiff::Timestamp,
}

/// The last status of every bridge. Reading never waits on a writer for long: each write swaps
/// in a new map.
#[derive(Default)]
pub struct StatusBoard {
    statuses: RwLock<Arc<HashMap<BridgeId, BridgeStatus>>>,
    changes: Arc<Changes>,
}

impl StatusBoard {
    pub fn new() -> Self {
        Self::default()
    }

    /// A board that tells `changes` of each status push.
    pub fn with_changes(changes: Arc<Changes>) -> Self {
        Self {
            statuses: RwLock::default(),
            changes,
        }
    }

    /// Where the bridges' changes are told: ingest tells it of stored scan reports too.
    pub fn changes(&self) -> &Arc<Changes> {
        &self.changes
    }

    pub fn get(&self, id: &BridgeId) -> Option<BridgeStatus> {
        self.snapshot().get(id).cloned()
    }

    pub fn snapshot(&self) -> Arc<HashMap<BridgeId, BridgeStatus>> {
        self.statuses
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set(&self, id: &BridgeId, status: BridgeStatus) {
        self.swap(|m| {
            m.insert(id.clone(), status);
        });
        self.changes.bridge(id);
    }

    pub fn forget(&self, id: &BridgeId) {
        self.swap(|m| {
            m.remove(id);
        });
    }

    fn swap(&self, f: impl FnOnce(&mut HashMap<BridgeId, BridgeStatus>)) {
        let mut guard = self
            .statuses
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let mut next = (**guard).clone();
        f(&mut next);
        *guard = Arc::new(next);
    }
}
