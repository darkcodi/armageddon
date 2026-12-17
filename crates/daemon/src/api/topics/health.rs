//! The publisher observes each watch independently. Its first sample is
//! silent, even if a restored scope is already behind. Only crossing between
//! clear and behind is news. Keep the latest reason for recovery.

use std::collections::BTreeMap;

use armageddon_core::store::ScopeNow;
use armageddon_proto::local_api::{HealthKind, Lag, Notice, ScopeHealth};
use armageddon_proto::{BridgeId, ScopeId, Timestamp};

use crate::changes::Dirty;

#[derive(Default)]
pub(super) struct Health {
    runtime: BTreeMap<BridgeId, Option<Lag>>,
    scopes: BTreeMap<BridgeId, BTreeMap<ScopeId, ScopeHealth>>,
}

impl Health {
    pub fn forget(&mut self, id: &BridgeId) {
        self.runtime.remove(id);
        self.scopes.remove(id);
    }

    pub fn reset(&mut self, dirty: &Dirty) {
        for id in dirty.removed.union(&dirty.health_reset) {
            self.forget(id);
        }
        for (id, kept) in &dirty.kept {
            if let Some(scopes) = self.scopes.get_mut(id) {
                scopes.retain(|s, _| kept.contains(s));
            }
        }
    }

    pub fn runtime(&mut self, id: &BridgeId, lag: Option<Lag>, at: Timestamp) -> Option<Notice> {
        let was = self.runtime.insert(id.clone(), lag)?;
        edge(id, None, was, lag, at)
    }

    pub fn coverage(
        &mut self,
        id: &BridgeId,
        scopes: &[ScopeNow],
        at: Timestamp,
        notices: &mut Vec<Notice>,
    ) {
        let mut next = BTreeMap::new();
        let old = self.scopes.get(id);
        for scope in scopes {
            let key = &scope.summary.scope;
            let health = scope.summary.health;
            if health == ScopeHealth::Archived {
                continue;
            }
            if let Some(&was) = old.and_then(|m| m.get(key)) {
                // Rolling back past the very same deadline makes the view
                // fresh again without a report. Keep that lapse until the
                // watch advances. Core wakes one nanosecond past 'since'.
                if let ScopeHealth::Stale { since } = was
                    && let Some(wake) = scope.stale_at
                    && wake.as_jiff().as_nanosecond() == since.as_jiff().as_nanosecond() + 1
                {
                    next.insert(key.clone(), was);
                    continue;
                }
                notices.extend(edge(id, Some(key), reason(was), reason(health), at));
            }
            next.insert(key.clone(), health);
        }
        self.scopes.insert(id.clone(), next);
    }
}

fn reason(health: ScopeHealth) -> Option<Lag> {
    match health {
        ScopeHealth::Stale { .. } => Some(Lag::Stale),
        ScopeHealth::Broken => Some(Lag::Failing),
        ScopeHealth::Fresh | ScopeHealth::Archived => None,
    }
}

fn edge(
    bridge: &BridgeId,
    scope: Option<&ScopeId>,
    was: Option<Lag>,
    now: Option<Lag>,
    at: Timestamp,
) -> Option<Notice> {
    let (what, lag) = match (was, now) {
        (None, Some(lag)) => (HealthKind::Behind, lag),
        (Some(lag), None) => (HealthKind::Recovered, lag),
        _ => return None,
    };
    Some(Notice::Health {
        at,
        what,
        bridge: bridge.clone(),
        scope: scope.cloned(),
        lag,
        show: Default::default(),
    })
}
