//! Settings → Agents: each role's model and how many of it run at once, the limit for all
//! roles together, and budgets only where the person sets one (none by default, 16 Dec).
//!
//! Money is whole micro-dollars: 380,000 is $0.38.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::BridgeId;
use crate::error::Problem;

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
