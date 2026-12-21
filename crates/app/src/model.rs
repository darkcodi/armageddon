//! What the shell draws: a snapshot shaped like the local API's objects (plan §3.3), limited to
//! what the shell shows. M2-api writes the real types in proto, and M3-client moves the app onto
//! them; until then they live here.
//!
//! The daemon sends facts, never wording: the health line and display names are the app's.

use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::workstreams::{AgentState, Priority, WorkstreamHead};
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
    /// The sources behind, by name, once the Inbox's summary is read: one per bridge, as
    /// [`crate::inbox::words::sources_behind`] counts them.
    pub behind: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Inbox {
    /// Decisions, questions and permissions waiting for you: the amber count.
    pub needs_you: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Workstream {
    pub id: String,
    pub title: String,
    pub state: WorkstreamState,
    pub priority: Priority,
    pub needs_you: u32,
    pub promises_due: u32,
    pub folders: Vec<String>,
    pub lead_session: Option<SessionId>,
    pub agent_state: Option<AgentState>,
}

/// Sort key for [`Priority`]: `Urgent` first, `Low` last.
pub fn priority_rank(priority: Priority) -> u8 {
    match priority {
        Priority::Urgent => 0,
        Priority::High => 1,
        Priority::Normal => 2,
        Priority::Low => 3,
    }
}

impl Workstream {
    /// The sidebar's rows from the daemon's heads: needing you first (most decisions first),
    /// then priority (`Urgent` → `High` → `Normal` → `Low`), then state (`Working` → `Waiting`
    /// → `Next` → `Done`), then `updated_at` (most recently updated first). Archived ones are
    /// hidden.
    pub fn sidebar(heads: &[WorkstreamHead]) -> Vec<Self> {
        use armageddon_proto::local_api::workstreams::WorkstreamState as S;
        let mut rows: Vec<(u8, u8, u8, &WorkstreamHead, WorkstreamState)> = heads
            .iter()
            .filter_map(|head| {
                if head.state == S::Archived {
                    return None;
                }
                let state = if head.needs_you > 0 {
                    WorkstreamState::NeedsYou
                } else {
                    match head.state {
                        S::Doing => WorkstreamState::Working,
                        S::Waiting => WorkstreamState::Waiting,
                        S::Next => WorkstreamState::Next,
                        S::Done => WorkstreamState::Done,
                        S::Archived => return None,
                    }
                };
                let needs_rank = if head.needs_you > 0 { 0 } else { 1 };
                let state_rank = match state {
                    WorkstreamState::NeedsYou => 0,
                    WorkstreamState::Working => 1,
                    WorkstreamState::Waiting => 2,
                    WorkstreamState::Next => 3,
                    WorkstreamState::Done => 4,
                };
                Some((
                    needs_rank,
                    priority_rank(head.priority),
                    state_rank,
                    head,
                    state,
                ))
            })
            .collect();
        rows.sort_by(|(na, pa, sa, a, _), (nb, pb, sb, b, _)| {
            na.cmp(nb)
                .then(b.needs_you.cmp(&a.needs_you))
                .then(pa.cmp(pb))
                .then(sa.cmp(sb))
                .then(b.updated_at.cmp(&a.updated_at))
        });
        rows.into_iter()
            .map(|(_, _, _, head, state)| Self {
                id: head.id.to_string(),
                title: head.title.clone(),
                state,
                priority: head.priority,
                needs_you: head.needs_you,
                promises_due: head.promises_due,
                folders: head.folders.clone(),
                lead_session: head.lead_session.clone(),
                agent_state: head.agent.as_ref().map(|a| a.state),
            })
            .collect()
    }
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
            S::Blocked {
                keyring: Some(armageddon_proto::local_api::KeyringFailure::Incomplete),
                ..
            } => BridgeHealth::Failed,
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
            name: identity::bridge_display_name(bridge),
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
        // Once the Inbox is read, its summary says who is behind, counted as the empty Inbox
        // counts them; before, the bridges' own states.
        if let Some(behind) = &self.behind {
            return crate::bridges::words::health_line(behind);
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
        bridge.status = serde_json::from_value(serde_json::json!({
            "state": "blocked", "since": "2026-12-15T10:00:00Z",
            "reason": "keyring_unavailable", "keyring": "incomplete"
        }))
        .unwrap();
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

    /// Once the Inbox's summary is read, the foot counts its sources as the empty Inbox does:
    /// Splunk stale with its bridge running is behind, and the bridges' states don't say so.
    #[test]
    fn the_inbox_summary_says_who_is_behind_once_read() {
        use BridgeHealth::*;
        let read = Snapshot {
            behind: Some(vec!["Splunk".to_owned()]),
            ..with(&[("Slack", Ok), ("Splunk", Ok)])
        };
        assert_eq!(read.health_line().as_deref(), Some("Splunk is behind"));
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

#[cfg(test)]
mod sidebar_tests {
    use super::*;

    /// The daemon's heads as the sidebar shows them: needing you first, most decisions first,
    /// then the one waiting longest; then working, then waiting. Checkout needs you twice (a
    /// proposal and the Splunk ask), as PAY-42 does, and has waited since 11:15, PAY-42 since
    /// 11:18: Checkout first.
    #[test]
    fn the_sidebar_orders_by_needs_you_then_priority_then_state_then_updated_at() {
        use armageddon_proto::local_api::workstreams::WorkstreamState as S;
        let head =
            |id: &str, title: &str, state: S, priority: Priority, needs_you: u32, ts: &str| {
                WorkstreamHead {
                    id: id.parse().unwrap(),
                    title: title.into(),
                    state,
                    needs_you,
                    priority,
                    updated_at: ts.parse().unwrap(),
                    line: None,
                    agent: None,
                    lead_session: None,
                    folders: Vec::new(),
                    promises_due: 0,
                    tool_overrides_count: 0,
                }
            };
        let heads = vec![
            head(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D01",
                "Done urgent",
                S::Done,
                Priority::Urgent,
                0,
                "2026-12-15T12:00:00Z",
            ),
            head(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D02",
                "Archived",
                S::Archived,
                Priority::Urgent,
                5,
                "2026-12-15T12:00:00Z",
            ),
            head(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D03",
                "Doing normal older",
                S::Doing,
                Priority::Normal,
                0,
                "2026-12-15T10:00:00Z",
            ),
            head(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D04",
                "Doing normal newer",
                S::Doing,
                Priority::Normal,
                0,
                "2026-12-15T11:00:00Z",
            ),
            head(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D05",
                "Waiting urgent",
                S::Waiting,
                Priority::Urgent,
                0,
                "2026-12-15T09:00:00Z",
            ),
            head(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D06",
                "Needs 1 urgent",
                S::Doing,
                Priority::Urgent,
                1,
                "2026-12-15T08:00:00Z",
            ),
            head(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D07",
                "Needs 2 low",
                S::Next,
                Priority::Low,
                2,
                "2026-12-15T08:00:00Z",
            ),
        ];
        let rows = Workstream::sidebar(&heads);
        let titles: Vec<&str> = rows.iter().map(|w| w.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Needs 2 low",
                "Needs 1 urgent",
                "Waiting urgent",
                "Done urgent",
                "Doing normal newer",
                "Doing normal older",
            ]
        );
        assert_eq!(rows[0].state, WorkstreamState::NeedsYou);
        assert_eq!(rows[0].needs_you, 2);
        assert_eq!(rows[2].priority, Priority::Urgent);
        assert_eq!(rows[4].state, WorkstreamState::Working);
    }
}
