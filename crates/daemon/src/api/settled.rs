//! What core is told of each bridge's settled status:
//! - whether it needs its settings, for core's "Finish setting up" suggestion
//!   (`Store::bridge_needs_settings`);
//! - whether it is behind, degraded or failed, for Activity's source items
//!   (`Store::bridge_behind`), by the one mapping [`lag`] the Inbox summary's runtime part uses
//!   too.
//!
//! Level-based. Each bridge whose settled status says something different from what core was
//! last told is due. Nothing is told at start, so each bridge's first settled status is told:
//! a suggestion whose facts went away while the daemon was down is withdrawn, and a lapse left
//! open ends, or carries on. A lapse is told for enabled bridges only. Turning one off is
//! core's (`set_bridge_enabled` ends its lapses); turned on again, its first settled status is
//! told again.
//!
//! **Settled.** `starting` never is. A state the daemon decides itself (stopped, removing,
//! blocked, exited, unreachable) is at once. A state the bridge reports (ok, degraded, error,
//! needs_settings) is once the bridge has been heard from since this daemon started. A
//! restored URL hello leaves the state starting until a live report or health answer,
//! so its old state can't withdraw a card or end a lapse while the daemon waits.
//!
//! A call that fails leaves the bridge due, so the next recompute tells it again. A bridge
//! removed is forgotten: core's `forget_bridge` withdraws its suggestion and ends its lapses
//! itself.
//!
//! The topics task asks what is due after each recompute of the bridges' views, and tells core
//! through the executor, which carries what core returns.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_core::store::BridgeLag;
use armageddon_proto::local_api::bridges::{BlockedReason, Bridge, BridgeStatus, Mode};
use armageddon_proto::{BridgeId, Timestamp};

/// How far behind a bridge's runtime status puts it, and since when: the one mapping for core's
/// lapses and the Inbox summary.
///
/// - degraded, and waiting for the keyring: Degraded;
/// - error, unreachable, exited, missing token or command secret, and removing (a stuck
///   removal needs the person): Failed;
/// - needs_settings, starting, ok and stopped: not behind.
pub const fn lag(status: &BridgeStatus) -> Option<(BridgeLag, Timestamp)> {
    match status {
        BridgeStatus::Blocked {
            since,
            keyring: Some(armageddon_proto::local_api::KeyringFailure::Incomplete),
            ..
        } => Some((BridgeLag::Failed, *since)),
        BridgeStatus::Degraded { since, .. }
        | BridgeStatus::Blocked {
            since,
            reason: BlockedReason::KeyringUnavailable,
            ..
        } => Some((BridgeLag::Degraded, *since)),
        BridgeStatus::Error { since, .. }
        | BridgeStatus::Unreachable { since, .. }
        | BridgeStatus::Exited { since, .. }
        | BridgeStatus::Blocked { since, .. }
        | BridgeStatus::Removing { since } => Some((BridgeLag::Failed, *since)),
        BridgeStatus::Starting { .. }
        | BridgeStatus::NeedsSettings { .. }
        | BridgeStatus::Ok { .. }
        | BridgeStatus::Stopped { .. } => None,
    }
}

/// What core is to be told of one bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tell {
    /// Whether it needs its settings.
    NeedsSettings(BridgeId, bool),
    /// How far behind it is (`None`: not), since when.
    Behind(BridgeId, Option<BridgeLag>, Timestamp),
}

impl Tell {
    pub const fn bridge(&self) -> &BridgeId {
        match self {
            Self::NeedsSettings(id, _) | Self::Behind(id, _, _) => id,
        }
    }

    /// Its bridge and its kind: what a failure is kept by.
    fn key(&self) -> (BridgeId, Kind) {
        match self {
            Self::NeedsSettings(id, _) => (id.clone(), Kind::NeedsSettings),
            Self::Behind(id, _, _) => (id.clone(), Kind::Behind),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    NeedsSettings,
    Behind,
}

#[derive(Debug)]
pub struct Settled {
    /// When this daemon started, for command bridges.
    started: Timestamp,
    needs: BTreeMap<BridgeId, bool>,
    behind: BTreeMap<BridgeId, Option<BridgeLag>>,
    /// The tells that failed, by bridge and kind, until one of that kind is told: each failure
    /// is logged once.
    failing: BTreeSet<(BridgeId, Kind)>,
}

impl Settled {
    pub fn new(started: Timestamp) -> Self {
        Self {
            started,
            needs: BTreeMap::new(),
            behind: BTreeMap::new(),
            failing: BTreeSet::new(),
        }
    }

    /// What is due now, from the bridges' views, by bridge: its settings, then its lag. Forgets
    /// the bridges gone, and the lag told of a bridge turned off.
    pub fn due(&mut self, bridges: &BTreeMap<BridgeId, Bridge>) -> Vec<Tell> {
        self.needs.retain(|id, _| bridges.contains_key(id));
        self.failing.retain(|(id, _)| bridges.contains_key(id));
        self.behind
            .retain(|id, _| bridges.get(id).is_some_and(|b| b.enabled));
        let mut due = Vec::new();
        for (id, bridge) in bridges {
            let Some(status) = self.settled(bridge) else {
                continue;
            };
            let needs = matches!(status, BridgeStatus::NeedsSettings { .. });
            if self.needs.get(id) != Some(&needs) {
                due.push(Tell::NeedsSettings(id.clone(), needs));
            }
            if bridge.enabled {
                let (lag, since) = match lag(status) {
                    Some((lag, since)) => (Some(lag), since),
                    None => (None, status_since(status)),
                };
                if self.behind.get(id) != Some(&lag) {
                    due.push(Tell::Behind(id.clone(), lag, since));
                }
            }
        }
        due
    }

    /// Core was told `tell`. True if tells of its bridge and kind were failing until now.
    pub fn told(&mut self, tell: Tell) -> bool {
        let failing = self.failing.remove(&tell.key());
        match tell {
            Tell::NeedsSettings(id, needs) => {
                self.needs.insert(id, needs);
            }
            Tell::Behind(id, lag, _) => {
                self.behind.insert(id, lag);
            }
        }
        failing
    }

    /// Telling core `tell` failed: it stays due. True if that starts a failure of its bridge
    /// and kind, which is then logged.
    pub fn failed(&mut self, tell: &Tell) -> bool {
        self.failing.insert(tell.key())
    }

    /// The bridge's status if it is settled.
    pub(super) fn settled<'a>(&self, bridge: &'a Bridge) -> Option<&'a BridgeStatus> {
        // A URL bridge's reported state already comes from this run. Its stored
        // last_seen_at can be ahead of the clock, or a fresh report can predate startup.
        let heard = matches!(bridge.mode, Mode::Url { .. })
            || bridge.last_seen_at.is_some_and(|at| at >= self.started);
        match bridge.status {
            BridgeStatus::Starting { .. } => None,
            BridgeStatus::NeedsSettings { .. }
            | BridgeStatus::Ok { .. }
            | BridgeStatus::Degraded { .. }
            | BridgeStatus::Error { .. } => heard.then_some(&bridge.status),
            BridgeStatus::Unreachable { .. }
            | BridgeStatus::Exited { .. }
            | BridgeStatus::Blocked { .. }
            | BridgeStatus::Removing { .. }
            | BridgeStatus::Stopped { .. } => Some(&bridge.status),
        }
    }
}

/// When the status began.
const fn status_since(status: &BridgeStatus) -> Timestamp {
    match status {
        BridgeStatus::Starting { since, .. }
        | BridgeStatus::NeedsSettings { since, .. }
        | BridgeStatus::Ok { since, .. }
        | BridgeStatus::Degraded { since, .. }
        | BridgeStatus::Error { since, .. }
        | BridgeStatus::Unreachable { since, .. }
        | BridgeStatus::Exited { since, .. }
        | BridgeStatus::Blocked { since, .. }
        | BridgeStatus::Removing { since }
        | BridgeStatus::Stopped { since } => *since,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const STARTED: &str = "2026-12-16T10:00:00Z";
    const SINCE: &str = "2026-12-16T09:00:00Z";

    /// The golden list's first bridge as each of `states` (id, status), enabled and heard from
    /// after the start.
    fn bridges(states: &[(&str, &str)]) -> BTreeMap<BridgeId, Bridge> {
        heard(states, "2026-12-16T10:00:01Z")
    }

    /// The same, last heard from at `seen`.
    fn heard(states: &[(&str, &str)], seen: &str) -> BTreeMap<BridgeId, Bridge> {
        states
            .iter()
            .map(|(id, state)| {
                let b = bridge(id, status(state), true, seen);
                (b.id.clone(), b)
            })
            .collect()
    }

    /// A whole status of `state`, since [`SINCE`].
    fn status(state: &str) -> Value {
        match state {
            "unreachable" => json!({"state": state, "since": SINCE, "failures": 3}),
            "exited" => json!({
                "state": state, "since": SINCE, "exit": {"kind": "code", "code": 2},
                "started_at": SINCE, "said_hello": false
            }),
            _ => json!({"state": state, "since": SINCE}),
        }
    }

    fn bridge(id: &str, status: Value, enabled: bool, seen: &str) -> Bridge {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/bridges.list.json"
        ))
        .unwrap();
        let mut bridge = golden["response"]["result"]["bridges"][0].clone();
        bridge["id"] = json!(id);
        bridge["status"] = status;
        bridge["enabled"] = json!(enabled);
        bridge["last_seen_at"] = json!(seen);
        serde_json::from_value(bridge).unwrap()
    }

    fn id(s: &str) -> BridgeId {
        BridgeId::try_from(s).unwrap()
    }

    fn settled() -> Settled {
        Settled::new(STARTED.parse().unwrap())
    }

    fn since() -> Timestamp {
        SINCE.parse().unwrap()
    }

    /// The `NeedsSettings` tells in `due`.
    fn needs(due: &[Tell]) -> Vec<(BridgeId, bool)> {
        due.iter()
            .filter_map(|t| match t {
                Tell::NeedsSettings(id, needs) => Some((id.clone(), *needs)),
                Tell::Behind(..) => None,
            })
            .collect()
    }

    /// The `Behind` tells in `due`.
    fn behind(due: &[Tell]) -> Vec<(BridgeId, Option<BridgeLag>)> {
        due.iter()
            .filter_map(|t| match t {
                Tell::Behind(id, lag, _) => Some((id.clone(), *lag)),
                Tell::NeedsSettings(..) => None,
            })
            .collect()
    }

    /// Everything due, told.
    fn tell_all(settled: &mut Settled, bridges: &BTreeMap<BridgeId, Bridge>) {
        for tell in settled.due(bridges) {
            settled.told(tell);
        }
    }

    #[test]
    fn every_status_maps_to_its_lag() {
        use BridgeLag::{Degraded, Failed};
        let cases = [
            (json!({"state": "degraded", "since": SINCE}), Some(Degraded)),
            (
                json!({"state": "blocked", "since": SINCE, "reason": "keyring_unavailable"}),
                Some(Degraded),
            ),
            (
                json!({"state": "blocked", "since": SINCE, "reason": "keyring_unavailable", "keyring": "incomplete"}),
                Some(Failed),
            ),
            (
                json!({"state": "blocked", "since": SINCE, "reason": "token_missing"}),
                Some(Failed),
            ),
            (json!({"state": "error", "since": SINCE}), Some(Failed)),
            (status("unreachable"), Some(Failed)),
            (status("exited"), Some(Failed)),
            (json!({"state": "removing", "since": SINCE}), Some(Failed)),
            (json!({"state": "needs_settings", "since": SINCE}), None),
            (json!({"state": "starting", "since": SINCE}), None),
            (json!({"state": "ok", "since": SINCE}), None),
            (json!({"state": "stopped", "since": SINCE}), None),
        ];
        for (status, want) in cases {
            let b = bridge("b1", status.clone(), true, STARTED);
            assert_eq!(lag(&b.status), want.map(|lag| (lag, since())), "{status}");
        }
    }

    #[test]
    fn restored_url_settles_by_its_live_state_even_if_the_clock_went_back() {
        let mut s = settled();
        let mut b = bridge("url", status("starting"), true, STARTED);
        b.mode = Mode::Url {
            base_url: "http://127.0.0.1:47831".try_into().unwrap(),
        };
        for seen in [STARTED, "2026-12-16T10:01:00Z"] {
            b.last_seen_at = Some(seen.parse().unwrap());
            assert!(
                s.due(&BTreeMap::from([(b.id.clone(), b.clone())]))
                    .is_empty()
            );
        }
        b.status = serde_json::from_value(status("degraded")).unwrap();
        b.last_seen_at = Some(since());
        let due = s.due(&BTreeMap::from([(b.id.clone(), b)]));
        assert_eq!(behind(&due), [(id("url"), Some(BridgeLag::Degraded))]);
    }

    #[test]
    fn a_command_bridges_reported_state_settles_once_heard_from_since_the_start() {
        let mut settled = settled();
        // Nothing heard from the current run. The daemon's own states still settle.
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
        let due = settled.due(&before);
        assert_eq!(needs(&due), [(id("e"), false), (id("f"), false)]);
        assert_eq!(
            behind(&due),
            [(id("e"), None), (id("f"), Some(BridgeLag::Failed))]
        );
        // Heard from since: settled.
        let since = heard(&[("a", "needs_settings"), ("c", "degraded")], STARTED);
        let due = settled.due(&since);
        assert_eq!(needs(&due), [(id("a"), true), (id("c"), false)]);
        assert_eq!(
            behind(&due),
            [(id("a"), None), (id("c"), Some(BridgeLag::Degraded))]
        );
    }

    #[test]
    fn each_settled_status_is_told_once_until_it_turns() {
        let mut settled = settled();
        let now = bridges(&[("a", "starting"), ("b", "needs_settings"), ("c", "ok")]);
        // Starting isn't settled; the first settled status is told, either way.
        assert_eq!(
            settled.due(&now),
            [
                Tell::NeedsSettings(id("b"), true),
                Tell::Behind(id("b"), None, since()),
                Tell::NeedsSettings(id("c"), false),
                Tell::Behind(id("c"), None, since()),
            ]
        );
        settled.told(Tell::NeedsSettings(id("b"), true));
        settled.told(Tell::Behind(id("b"), None, since()));
        // Not told yet: still due.
        assert_eq!(
            settled.due(&now),
            [
                Tell::NeedsSettings(id("c"), false),
                Tell::Behind(id("c"), None, since())
            ]
        );
        tell_all(&mut settled, &now);
        assert_eq!(settled.due(&now), []);
        // Leaving it, and entering it; another status that isn't it changes nothing.
        let now = bridges(&[("a", "needs_settings"), ("b", "ok"), ("c", "ok")]);
        assert_eq!(
            needs(&settled.due(&now)),
            [(id("a"), true), (id("b"), false)]
        );
        tell_all(&mut settled, &now);
        // A bridge removed is forgotten: added again, its first settled status is told.
        assert_eq!(settled.due(&bridges(&[("a", "needs_settings")])), []);
        assert_eq!(
            needs(&settled.due(&bridges(&[("a", "needs_settings"), ("b", "ok")]))),
            [(id("b"), false)]
        );
    }

    #[test]
    fn a_failure_stays_due_and_starts_once_until_told() {
        let mut settled = settled();
        let now = bridges(&[("a", "degraded")]);
        let tell = Tell::Behind(id("a"), Some(BridgeLag::Degraded), since());
        assert!(settled.due(&now).contains(&tell));
        // Fails twice: due each time, its failure starting once.
        assert!(settled.failed(&tell));
        assert!(settled.due(&now).contains(&tell));
        assert!(!settled.failed(&tell));
        // Told: it was failing, and is no longer due; a later failure starts again.
        assert!(settled.told(tell.clone()));
        assert!(!settled.due(&now).contains(&tell));
        assert!(!settled.told(tell.clone()));
        assert!(settled.failed(&tell));
        // Another kind told for the bridge doesn't end this one's failure.
        assert!(!settled.told(Tell::NeedsSettings(id("a"), false)));
        assert!(!settled.failed(&tell));
    }

    #[test]
    fn a_lag_is_told_when_it_turns_and_for_enabled_bridges_only() {
        use BridgeLag::{Degraded, Failed};
        let mut settled = settled();
        tell_all(&mut settled, &bridges(&[("a", "ok")]));
        // Entering, moving between two, the same lag again, leaving.
        for (state, want) in [
            ("degraded", vec![(id("a"), Some(Degraded))]),
            ("error", vec![(id("a"), Some(Failed))]),
            ("unreachable", vec![]),
            ("ok", vec![(id("a"), None)]),
        ] {
            let now = bridges(&[("a", state)]);
            let due = settled.due(&now);
            assert_eq!(behind(&due), want, "{state}");
            tell_all(&mut settled, &now);
        }
        // The status's own since goes with it.
        let now = bridges(&[("a", "degraded")]);
        assert_eq!(
            settled.due(&now),
            [Tell::Behind(id("a"), Some(Degraded), since())]
        );
        tell_all(&mut settled, &now);
        // Turned off: nothing told (core ended its lapses), and forgotten; turned on, told again.
        let off: BTreeMap<_, _> = [(
            id("a"),
            bridge(
                "a",
                json!({"state": "stopped", "since": SINCE}),
                false,
                STARTED,
            ),
        )]
        .into();
        assert_eq!(behind(&settled.due(&off)), []);
        tell_all(&mut settled, &off);
        let on = bridges(&[("a", "degraded")]);
        assert_eq!(behind(&settled.due(&on)), [(id("a"), Some(Degraded))]);
    }
}
