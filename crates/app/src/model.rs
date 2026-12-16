//! What the shell draws: a snapshot shaped like the local API's objects (plan §3.3), limited to
//! what the shell shows. M2-api writes the real types in proto, and M3-client moves the app onto
//! them; until then they live here.
//!
//! The daemon sends facts, never wording: the health line and display names are the app's.

use serde::Deserialize;

use crate::identity;

/// The app's state as the daemon would report it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    /// The time the snapshot reflects. A fixture's fixed "now".
    pub now: Option<jiff::Timestamp>,
    pub inbox: Inbox,
    pub workstreams: Vec<Workstream>,
    pub bridges: Vec<Bridge>,
    /// The daemon isn't running: what is shown is the last known state, and nothing is being
    /// watched.
    pub offline: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Inbox {
    /// Decisions, questions and permissions waiting for you: the amber count.
    pub needs_you: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workstream {
    pub id: String,
    pub title: String,
    pub state: WorkstreamState,
}

/// A workstream's state, drawn as its glyph (DESIGN §Icons, Workstream states).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkstreamState {
    NeedsYou,
    Working,
    Waiting,
    Next,
    Done,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bridge {
    /// The bridge's name, as in its manifest: `slack`, `gitlab`, …
    pub name: String,
    pub health: BridgeHealth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeHealth {
    Ok,
    /// Stale, partial or rate-limited: what arrives may be missing something.
    Behind,
    /// It can't run until you fill in its settings.
    NeedsSettings,
    /// Broken: nothing arrives.
    Failed,
}

impl Bridge {
    /// A bridge as the daemon describes it (plan §3.3), as the shell draws it: behind when it is
    /// degraded or any of its scopes is stale or broken; failed when nothing it watches arrives.
    pub fn from_api(bridge: &armageddon_proto::local_api::Bridge) -> Self {
        use armageddon_proto::local_api::BridgeStatus as S;
        let behind = bridge.coverage.stale + bridge.coverage.broken > 0;
        let health = match bridge.status {
            S::NeedsSettings { .. } => BridgeHealth::NeedsSettings,
            // It goes on by itself once the keyring opens: behind, as its line says.
            S::Blocked {
                reason: armageddon_proto::local_api::bridges::BlockedReason::KeyringUnavailable,
                ..
            } => BridgeHealth::Behind,
            S::Error { .. }
            | S::Unreachable { .. }
            | S::Exited { .. }
            | S::Blocked { .. }
            | S::Removing { .. } => BridgeHealth::Failed,
            S::Degraded { .. } => BridgeHealth::Behind,
            S::Ok { .. } | S::Starting { .. } if behind => BridgeHealth::Behind,
            // A stopped bridge is one you turned off: nothing is expected of it.
            S::Ok { .. } | S::Starting { .. } | S::Stopped { .. } => BridgeHealth::Ok,
        };
        Self {
            name: bridge.name.clone(),
            health,
        }
    }

    pub fn display_name(&self) -> String {
        identity::source_display_name(&self.name)
    }
}

impl Snapshot {
    /// The sidebar's one health line (DESIGN §Behaviour, Source health), or `None` when every
    /// source is fresh, or while the daemon isn't running: nothing is watched then, and the pill
    /// says so. A failed bridge is behind too: nothing it watches arrives.
    pub fn health_line(&self) -> Option<String> {
        if self.offline {
            return None;
        }
        let behind: Vec<String> = self
            .bridges
            .iter()
            .filter(|b| matches!(b.health, BridgeHealth::Behind | BridgeHealth::Failed))
            .map(Bridge::display_name)
            .collect();
        crate::bridges::words::health_line(&behind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bridge_waiting_for_the_keyring_is_behind_and_one_without_its_token_failed() {
        let mut bridge = crate::bridges::sample("Jira", BridgeHealth::Ok);
        let blocked = |reason: &str| {
            serde_json::from_value(serde_json::json!({
                "state": "blocked", "since": "2026-12-15T10:00:00Z", "reason": reason,
            }))
            .unwrap()
        };
        bridge.status = blocked("keyring_unavailable");
        assert_eq!(Bridge::from_api(&bridge).health, BridgeHealth::Behind);
        bridge.status = blocked("token_missing");
        assert_eq!(Bridge::from_api(&bridge).health, BridgeHealth::Failed);
    }

    #[test]
    fn the_daemons_bridges_take_the_health_the_sidebar_shows() {
        use armageddon_proto::local_api::BridgeStatus;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api");
        let read = |name: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap()).unwrap()
        };
        let list = read("methods/bridges.list.json");
        let bridges: Vec<armageddon_proto::local_api::Bridge> =
            serde_json::from_value(list["response"]["result"]["bridges"].clone()).unwrap();
        let healths: Vec<(String, BridgeHealth)> = bridges
            .iter()
            .map(Bridge::from_api)
            .map(|b| (b.name, b.health))
            .collect();
        let expected = [
            ("Slack", BridgeHealth::Ok),
            ("Jira", BridgeHealth::Ok),
            // Degraded.
            ("GitLab", BridgeHealth::Behind),
            // Ok, with two stale scopes.
            ("Splunk", BridgeHealth::Behind),
            ("Confluence", BridgeHealth::NeedsSettings),
        ];
        let expected: Vec<(String, BridgeHealth)> =
            expected.iter().map(|(n, h)| (n.to_string(), *h)).collect();
        assert_eq!(healths, expected);

        // Every state the daemon has, on a bridge with nothing stale.
        let mut slack = bridges[0].clone();
        assert_eq!(slack.coverage.stale + slack.coverage.broken, 0);
        let states: Vec<BridgeStatus> =
            serde_json::from_value(read("objects/bridge-states.json")).unwrap();
        for status in states {
            slack.status = status.clone();
            let expected = match status {
                BridgeStatus::NeedsSettings { .. } => BridgeHealth::NeedsSettings,
                BridgeStatus::Degraded { .. } => BridgeHealth::Behind,
                // A locked keyring opens by itself: the bridge waits, behind.
                BridgeStatus::Blocked {
                    reason: armageddon_proto::local_api::bridges::BlockedReason::KeyringUnavailable,
                    ..
                } => BridgeHealth::Behind,
                BridgeStatus::Ok { .. }
                | BridgeStatus::Starting { .. }
                | BridgeStatus::Stopped { .. } => BridgeHealth::Ok,
                _ => BridgeHealth::Failed,
            };
            assert_eq!(Bridge::from_api(&slack).health, expected, "{status:?}");
        }
    }

    fn with(bridges: &[(&str, BridgeHealth)]) -> Snapshot {
        Snapshot {
            bridges: bridges
                .iter()
                .map(|(name, health)| Bridge {
                    name: name.to_string(),
                    health: *health,
                })
                .collect(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn the_health_line_names_one_behind_and_counts_more() {
        use BridgeHealth::*;
        assert_eq!(with(&[]).health_line(), None);
        assert_eq!(
            with(&[("Slack", Ok), ("Jira", NeedsSettings)]).health_line(),
            None
        );
        assert_eq!(
            with(&[("GitLab", Behind)]).health_line().as_deref(),
            Some("GitLab is behind")
        );
        assert_eq!(
            with(&[("Slack", Ok), ("GitLab", Behind), ("Splunk", Failed)])
                .health_line()
                .as_deref(),
            Some("2 sources are behind")
        );
    }

    #[test]
    fn offline_there_is_no_health_line() {
        use BridgeHealth::*;
        let two_behind = with(&[("Slack", Ok), ("GitLab", Behind), ("Splunk", Behind)]);
        assert!(two_behind.health_line().is_some(), "live");
        let offline = Snapshot {
            offline: true,
            ..two_behind
        };
        assert_eq!(offline.health_line(), None);
    }
}
