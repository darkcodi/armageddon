//! Settings → Agents: each role's model and how many of it run at once, the limit for all
//! roles together, and budgets only where the person sets one (none by default, 16 Dec).
//!
//! Money is whole micro-dollars: 380,000 is $0.38.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::BridgeId;
use crate::error::Problem;
use crate::serde_util::is_default;

use crate::local_api::ids::ModelName;
use crate::local_api::proposals::{AgentRole, done};

/// How many of one role may run at once; 0 turns the role off.
pub const MAX_ROLE_AT_ONCE: u32 = 16;
/// How many of all roles may run at once: 1 to this.
pub const MAX_TOTAL_AT_ONCE: u32 = 32;
/// The least a budget may be: $0.01.
pub const MIN_BUDGET_MICROS: u64 = 10_000;
/// The most a run's budget may be: $100.
pub const MAX_RUN_BUDGET_MICROS: u64 = 100_000_000;
/// The most a day's budget may be: $1,000.
pub const MAX_DAY_BUDGET_MICROS: u64 = 1_000_000_000;

/// Default triage debounce window, in seconds.
pub const DEFAULT_TRIAGE_DEBOUNCE_SECS: u64 = 20;
/// Minimum triage debounce window, in seconds.
pub const MIN_TRIAGE_DEBOUNCE_SECS: u64 = 1;
/// Maximum triage debounce window, in seconds.
pub const MAX_TRIAGE_DEBOUNCE_SECS: u64 = 600;
/// Default triage cooldown between runs, in seconds.
pub const DEFAULT_TRIAGE_COOLDOWN_SECS: u64 = 300;
/// Maximum triage cooldown (and fast-lane cooldown), in seconds.
pub const MAX_TRIAGE_COOLDOWN_SECS: u64 = 3600;
/// Default fast-lane triage cooldown, in seconds.
pub const DEFAULT_TRIAGE_FAST_LANE_COOLDOWN_SECS: u64 = 30;

const fn default_triage_debounce_secs() -> u64 {
    DEFAULT_TRIAGE_DEBOUNCE_SECS
}

const fn default_triage_cooldown_secs() -> u64 {
    DEFAULT_TRIAGE_COOLDOWN_SECS
}

const fn default_triage_fast_lane_cooldown_secs() -> Option<u64> {
    Some(DEFAULT_TRIAGE_FAST_LANE_COOLDOWN_SECS)
}

/// Triage debounce and cooldown timing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageTiming {
    /// Debounce window before triaging buffered events, in seconds.
    #[serde(default = "default_triage_debounce_secs")]
    pub debounce_seconds: u64,
    /// Cooldown between triage runs, in seconds.
    #[serde(default = "default_triage_cooldown_secs")]
    pub cooldown_seconds: u64,
    /// Shorter cooldown for fast-lane events, in seconds; `None` disables the fast lane.
    /// Serialized as `null` when `None` so it round-trips distinctly from an omitted field.
    #[serde(default = "default_triage_fast_lane_cooldown_secs")]
    pub fast_lane_cooldown_seconds: Option<u64>,
}

impl Default for TriageTiming {
    fn default() -> Self {
        Self {
            debounce_seconds: DEFAULT_TRIAGE_DEBOUNCE_SECS,
            cooldown_seconds: DEFAULT_TRIAGE_COOLDOWN_SECS,
            fast_lane_cooldown_seconds: Some(DEFAULT_TRIAGE_FAST_LANE_COOLDOWN_SECS),
        }
    }
}

/// `agents.settings_get`'s answer, and what `agents.settings_put` takes back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSettings {
    /// One more with each change.
    pub revision: u32,
    /// Each role once, in [`AgentRole::ALL`]'s order.
    pub roles: Vec<RoleSettings>,
    pub total: TotalSettings,
    /// Ask the person before an investigator reads these bridges. Other bridges allow
    /// all investigator reads, including searches. Sorted by bridge id on output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub investigator_ask: Vec<BridgeId>,
    /// Triage debounce and cooldown timing.
    #[serde(default, skip_serializing_if = "is_default")]
    pub triage_timing: TriageTiming,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSettings {
    pub role: AgentRole,
    pub model: ModelName,
    /// 0 to [`MAX_ROLE_AT_ONCE`].
    pub at_once: u32,
    /// Each run's most (`--max-budget-usd`); none unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_run_micros: Option<u64>,
    /// The role's most over the person's local day; none unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_micros: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TotalSettings {
    /// 1 to [`MAX_TOTAL_AT_ONCE`].
    pub at_once: u32,
    /// All roles' most over the person's local day; none unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_micros: Option<u64>,
}

/// `agents.settings_get`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAgentSettings {}

/// `agents.settings_put`: the settings whole, at the revision they were read at. `conflict`
/// when the revision moved on; answers the settings at their new revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutAgentSettings {
    pub settings: AgentSettings,
}

impl PutAgentSettings {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        let s = &self.settings;
        if s.roles.len() > AgentRole::ALL.len() {
            return Err(vec![Problem::new("settings.roles", "each role once")]);
        }
        let mut seen = BTreeSet::new();
        if s.investigator_ask.iter().any(|id| !seen.insert(id)) {
            problems.push(Problem::new(
                "settings.investigator_ask",
                "each bridge once",
            ));
        }
        for (i, role) in s.roles.iter().enumerate() {
            let at = format!("settings.roles.{i}");
            if s.roles[..i].iter().any(|r| r.role == role.role) {
                problems.push(Problem::new(format!("{at}.role"), "each role once"));
            }
            if role.at_once > MAX_ROLE_AT_ONCE {
                problems.push(Problem::new(
                    format!("{at}.at_once"),
                    format!("0 to {MAX_ROLE_AT_ONCE}"),
                ));
            }
            budget(
                &mut problems,
                &format!("{at}.per_run_micros"),
                role.per_run_micros,
                MAX_RUN_BUDGET_MICROS,
            );
            budget(
                &mut problems,
                &format!("{at}.per_day_micros"),
                role.per_day_micros,
                MAX_DAY_BUDGET_MICROS,
            );
        }
        for role in AgentRole::ALL {
            if !s.roles.iter().any(|r| r.role == role) {
                problems.push(Problem::new(
                    "settings.roles",
                    format!("each role once: {} is missing", role.as_str()),
                ));
            }
        }
        if !(1..=MAX_TOTAL_AT_ONCE).contains(&s.total.at_once) {
            problems.push(Problem::new(
                "settings.total.at_once",
                format!("1 to {MAX_TOTAL_AT_ONCE}"),
            ));
        }
        budget(
            &mut problems,
            "settings.total.per_day_micros",
            s.total.per_day_micros,
            MAX_DAY_BUDGET_MICROS,
        );
        if !(MIN_TRIAGE_DEBOUNCE_SECS..=MAX_TRIAGE_DEBOUNCE_SECS)
            .contains(&s.triage_timing.debounce_seconds)
        {
            problems.push(Problem::new(
                "settings.triage_timing.debounce_seconds",
                format!("{MIN_TRIAGE_DEBOUNCE_SECS} to {MAX_TRIAGE_DEBOUNCE_SECS} seconds"),
            ));
        }
        if s.triage_timing.cooldown_seconds > MAX_TRIAGE_COOLDOWN_SECS {
            problems.push(Problem::new(
                "settings.triage_timing.cooldown_seconds",
                format!("0 to {MAX_TRIAGE_COOLDOWN_SECS} seconds"),
            ));
        }
        if let Some(fast) = s.triage_timing.fast_lane_cooldown_seconds
            && fast > MAX_TRIAGE_COOLDOWN_SECS
        {
            problems.push(Problem::new(
                "settings.triage_timing.fast_lane_cooldown_seconds",
                format!("0 to {MAX_TRIAGE_COOLDOWN_SECS} seconds"),
            ));
        }
        done(problems)
    }
}

fn budget(problems: &mut Vec<Problem>, at: &str, micros: Option<u64>, most: u64) {
    if let Some(m) = micros
        && !(MIN_BUDGET_MICROS..=most).contains(&m)
    {
        problems.push(Problem::new(
            at,
            format!("{MIN_BUDGET_MICROS} to {most} micro-dollars"),
        ));
    }
}
