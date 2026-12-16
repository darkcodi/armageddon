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
