//! What core is told of each bridge's settled status: whether it needs its settings, for core's
//! "Finish setting up" suggestion (`Store::bridge_needs_settings`).
//!
//! Level-based. Each bridge whose settled status says "needs settings" or not, differently from
//! what core was last told, is due: told true on entering `needs_settings`, false on settling
//! anywhere else. Nothing is told at start, so each bridge's first settled status is told, and a
//! suggestion whose facts went away while the daemon was down is withdrawn.
//!
//! **Settled.** `starting` never is. A state the daemon decides itself (stopped, removing,
//! blocked, exited, unreachable) is at once. A state the bridge reports (ok, degraded, error,
//! needs_settings) is once the bridge has been heard from since this daemon started: until its
//! first health answer, a URL bridge's state is its restored hello's, from before the restart,
//! and telling core that would withdraw a card the bridge still needs, and release its key. A call that fails leaves the bridge due, so the next
//! recompute tells it again. A bridge removed is forgotten: core's `forget_bridge` withdraws its
//! suggestion itself.
//!
//! The topics task asks what is due after each recompute of the bridges' views, and tells core
//! through the executor, which carries what core returns.

use std::collections::BTreeMap;

use armageddon_proto::local_api::bridges::{Bridge, BridgeStatus};
use armageddon_proto::{BridgeId, Timestamp};

#[derive(Debug)]
pub struct Settled {
    /// When this daemon started: a bridge's own state is settled once it was heard from since.
    started: Timestamp,
    told: BTreeMap<BridgeId, bool>,
}

impl Settled {
    pub fn new(started: Timestamp) -> Self {
        Self {
            started,
            told: BTreeMap::new(),
        }
    }

    /// What is due now, from the bridges' views: each bridge and whether it needs its settings.
    /// Forgets the bridges gone.
    pub fn due(&mut self, bridges: &BTreeMap<BridgeId, Bridge>) -> Vec<(BridgeId, bool)> {
        self.told.retain(|id, _| bridges.contains_key(id));
        bridges
            .iter()
            .filter_map(|(id, bridge)| {
                let heard = bridge.last_seen_at.is_some_and(|at| at >= self.started);
                let needs = match bridge.status {
                    BridgeStatus::Starting { .. } => return None,
                    BridgeStatus::NeedsSettings { .. } if heard => true,
                    BridgeStatus::Ok { .. }
                    | BridgeStatus::Degraded { .. }
                    | BridgeStatus::Error { .. }
                        if heard =>
                    {
                        false
                    }
                    BridgeStatus::NeedsSettings { .. }
                    | BridgeStatus::Ok { .. }
                    | BridgeStatus::Degraded { .. }
                    | BridgeStatus::Error { .. } => return None,
                    BridgeStatus::Unreachable { .. }
                    | BridgeStatus::Exited { .. }
                    | BridgeStatus::Blocked { .. }
                    | BridgeStatus::Removing { .. }
                    | BridgeStatus::Stopped { .. } => false,
                };
                (self.told.get(id) != Some(&needs)).then(|| (id.clone(), needs))
            })
            .collect()
    }

    /// Core was told `needs` for `id`.
    pub fn told(&mut self, id: BridgeId, needs: bool) {
        self.told.insert(id, needs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const STARTED: &str = "2026-12-16T10:00:00Z";

    /// The golden list's first bridge as each of `states` (id, status), heard from after the
    /// start.
    fn bridges(states: &[(&str, &str)]) -> BTreeMap<BridgeId, Bridge> {
        heard(states, "2026-12-16T10:00:01Z")
    }

    /// The same, last heard from at `seen`.
    fn heard(states: &[(&str, &str)], seen: &str) -> BTreeMap<BridgeId, Bridge> {
        let golden: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/bridges.list.json"
        ))
        .unwrap();
        states
            .iter()
            .map(|(id, state)| {
                let mut bridge = golden["response"]["result"]["bridges"][0].clone();
                bridge["id"] = json!(id);
                bridge["status"] = json!({"state": state, "since": "2026-12-16T09:00:00Z"});
                bridge["last_seen_at"] = json!(seen);
                let bridge: Bridge = serde_json::from_value(bridge).unwrap();
                (bridge.id.clone(), bridge)
            })
            .collect()
    }

    fn id(s: &str) -> BridgeId {
        BridgeId::try_from(s).unwrap()
    }

    fn settled() -> Settled {
        Settled::new(STARTED.parse().unwrap())
    }

    #[test]
    fn a_reported_state_settles_once_heard_from_since_the_start() {
        let mut settled = settled();
        // Only the restored hello's state: not settled. The daemon's own states are.
        let before = heard(
            &[
                ("a", "needs_settings"),
                ("b", "ok"),
                ("c", "degraded"),
                ("d", "error"),
                ("e", "stopped"),
                ("f", "removing"),
            ],
            "2026-12-16T09:59:59Z",
        );
        assert_eq!(settled.due(&before), [(id("e"), false), (id("f"), false)]);
        // Heard from since: settled.
        let since = heard(&[("a", "needs_settings"), ("b", "ok")], STARTED);
        assert_eq!(settled.due(&since), [(id("a"), true), (id("b"), false)]);
    }

    #[test]
    fn each_settled_status_is_told_once_until_it_turns() {
        let mut settled = settled();
        let now = bridges(&[("a", "starting"), ("b", "needs_settings"), ("c", "ok")]);
        // Starting isn't settled; the first settled status is told, either way.
        assert_eq!(settled.due(&now), [(id("b"), true), (id("c"), false)]);
        settled.told(id("b"), true);
        // Not told yet: still due.
        assert_eq!(settled.due(&now), [(id("c"), false)]);
        settled.told(id("c"), false);
        assert_eq!(settled.due(&now), []);
        // Leaving it, and entering it; another status that isn't it changes nothing.
        let now = bridges(&[("a", "needs_settings"), ("b", "error"), ("c", "degraded")]);
        assert_eq!(settled.due(&now), [(id("a"), true), (id("b"), false)]);
        settled.told(id("a"), true);
        settled.told(id("b"), false);
        // A bridge removed is forgotten: added again, its first settled status is told.
        assert_eq!(settled.due(&bridges(&[("a", "needs_settings")])), []);
        assert_eq!(
            settled.due(&bridges(&[("a", "needs_settings"), ("b", "error")])),
            [(id("b"), false)]
        );
    }
}
