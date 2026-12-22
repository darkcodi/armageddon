//! Decide when a bridge's problem is worth a line in the window. A restart, one failed
//! attempt or a backlog that is being worked off isn't.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

/// Awake time that a problem has to last. Bridges retry once a minute.
const PATIENCE: Duration = Duration::from_secs(120);

pub(super) struct Trouble {
    since: Instant,
    /// The places that are late and how far each has got, once lateness is the problem.
    late: BTreeMap<String, Time>,
    /// Since when it can't work at all.
    away: Option<Instant>,
}

impl Engine {
    pub(in crate::backend) fn notice_bridges(&mut self, at: Instant) {
        let state = self.state.clone();
        let time = now();
        let mut troubled = BTreeSet::new();
        for c in &state.connections {
            let condition = c.condition(time);
            let patience = match condition {
                // Only the person can solve these.
                Condition::NeedsSettings | Condition::OtherAccount => Duration::ZERO,
                Condition::Reconnect
                    if !state
                        .connections
                        .iter()
                        .any(|new| new.wire.is_some() && new.builtin() == c.builtin()) =>
                {
                    Duration::ZERO
                }
                Condition::Offline
                | Condition::Failed
                | Condition::Behind
                | Condition::Attention => PATIENCE,
                _ => {
                    self.protocol.trouble.remove(&c.id);
                    continue;
                }
            };
            let trouble = self.protocol.trouble.entry(c.id).or_insert(Trouble {
                since: at,
                late: BTreeMap::new(),
                away: None,
            });
            // Once it is shown, it stays until the bridge is well again.
            let mut shown = state.troubled.contains(&c.id);
            if matches!(condition, Condition::Failed | Condition::Behind) {
                let late: BTreeMap<_, _> = c
                    .watches
                    .iter()
                    .filter(|(scope, w)| {
                        c.watch_health(scope, w, time) != crate::scans::Health::Fresh
                    })
                    .map(|(scope, w)| (scope.clone(), w.covered.last().map_or(0, |w| w.to)))
                    .collect();
                // Back from an outage, it gets time to catch up. One that ends after
                // every start is never away for long.
                if (trouble.away.take())
                    .is_some_and(|from| at.saturating_duration_since(from) >= PATIENCE)
                {
                    trouble.late.clear();
                }
                shown &= !trouble.late.is_empty();
                trouble.late.retain(|scope, to| late.get(scope) == Some(to));
                if trouble.late.is_empty() {
                    // Every place is still moving.
                    *trouble = Trouble {
                        since: at,
                        late,
                        away: None,
                    };
                }
            } else {
                trouble.away.get_or_insert(at);
            }
            if shown || at.saturating_duration_since(trouble.since) >= patience {
                troubled.insert(c.id);
            }
        }
        self.protocol
            .trouble
            .retain(|id, _| state.connection(*id).is_some());
        if troubled != state.troubled {
            let mut next = (*state).clone();
            next.troubled = troubled;
            self.publish(next);
        }
    }
}
