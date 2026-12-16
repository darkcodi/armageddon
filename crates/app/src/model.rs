//! What the shell draws: a snapshot shaped like the local API's objects (plan §3.3), limited to
//! what the shell shows. M2-api writes the real types in proto, and M3-client moves the app onto
//! them; until then they live here.
//!
//! The daemon sends facts, never wording: the health line and display names are the app's.

use serde::Deserialize;

use crate::identity;

/// The app's state as the daemon would report it.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// The time the snapshot reflects. A fixture's fixed "now".
    #[serde(default)]
    pub now: Option<jiff::Timestamp>,
    #[serde(default)]
    pub inbox: Inbox,
    #[serde(default)]
    pub workstreams: Vec<Workstream>,
    #[serde(default)]
    pub bridges: Vec<Bridge>,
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

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bridge {
    /// The bridge's name, as in its manifest: `slack`, `gitlab`, …
    pub name: String,
    pub health: BridgeHealth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    /// source is fresh. A failed bridge is behind too: nothing it watches arrives.
    pub fn health_line(&self) -> Option<String> {
        let behind: Vec<String> = self
            .bridges
            .iter()
            .filter(|b| matches!(b.health, BridgeHealth::Behind | BridgeHealth::Failed))
            .map(Bridge::display_name)
            .collect();
        match behind.as_slice() {
            [] => None,
            [one] => Some(format!("{one} is behind")),
            [init @ .., last] => Some(format!("{} and {last} are behind", init.join(", "))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_health_line_names_what_is_behind() {
        use BridgeHealth::*;
        assert_eq!(with(&[]).health_line(), None);
        assert_eq!(
            with(&[("slack", Ok), ("jira", NeedsSettings)]).health_line(),
            None
        );
        assert_eq!(
            with(&[("gitlab", Behind)]).health_line().as_deref(),
            Some("GitLab is behind")
        );
        assert_eq!(
            with(&[("slack", Ok), ("gitlab", Behind), ("splunk", Behind)])
                .health_line()
                .as_deref(),
            Some("GitLab and Splunk are behind")
        );
        assert_eq!(
            with(&[("gitlab", Behind), ("splunk", Failed), ("jira", Behind)])
                .health_line()
                .as_deref(),
            Some("GitLab, Splunk and Jira are behind")
        );
    }

    #[test]
    fn a_snapshot_refuses_unknown_keys_and_states() {
        assert!(
            serde_json::from_str::<Snapshot>(r#"{"inbox": {"needs_you": 1}, "extra": 1}"#).is_err()
        );
        let bad_state = r#"{"workstreams": [{"id": "a", "title": "A", "state": "sleeping"}]}"#;
        assert!(serde_json::from_str::<Snapshot>(bad_state).is_err());
        let ok = r#"{"workstreams": [{"id": "a", "title": "A", "state": "needs_you"}]}"#;
        assert_eq!(
            serde_json::from_str::<Snapshot>(ok).unwrap().workstreams[0].state,
            WorkstreamState::NeedsYou
        );
    }
}
