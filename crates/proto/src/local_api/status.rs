//! `status`: the daemon at a glance, for `armctl status` and the app's health line.

use serde::{Deserialize, Serialize};

use crate::time::Timestamp;

/// `status`'s params: none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetStatus {}

/// `first_run.done`: first run is over. Before the service is installed there is no daemon,
/// so the app decides alone; after it, the app shows first run while
/// [`Status::first_run_done_at`] is absent. Doing it again changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishFirstRun {}

/// `status`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub daemon_version: String,
    pub api_version: u32,
    /// When the daemon started; the app works out how long ago.
    pub started_at: Timestamp,
    /// The data folder (plan §3.2), for display.
    pub data_dir: String,
    /// The API socket's path, for display.
    pub socket: String,
    /// The port bridges push to (SPEC §8).
    pub port: u16,
    pub bridges: BridgeCounts,
    /// Every scope of every bridge, by health.
    pub scopes: ScopeCounts,
    /// The events stored.
    pub events: u64,
    /// When first run was done (`first_run.done`); absent until then, and the app shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_run_done_at: Option<Timestamp>,
}

/// How many bridges are in each state ([`super::bridges::BridgeStatus`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeCounts {
    pub total: u32,
    pub starting: u32,
    pub ok: u32,
    pub degraded: u32,
    pub needs_settings: u32,
    pub error: u32,
    pub stopped: u32,
    pub unreachable: u32,
    pub exited: u32,
    pub blocked: u32,
    pub removing: u32,
}

/// How many scopes are in each health ([`super::coverage::ScopeHealth`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeCounts {
    pub fresh: u32,
    pub stale: u32,
    pub broken: u32,
    pub archived: u32,
}
