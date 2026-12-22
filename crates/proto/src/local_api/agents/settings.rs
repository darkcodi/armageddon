//! Settings → Agents: Categorizer (model, timing, user notes), Lead (default model, budgets),
//! Subagents (default model, concurrency, budgets), and global totals.
//!
//! Money is whole micro-dollars: 380,000 is $0.38.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::serde_util::is_default;

use crate::local_api::ids::ModelName;
use crate::local_api::proposals::done;

/// How many subagents may run at once; 0 disables subagents.
pub const MAX_ROLE_AT_ONCE: u32 = 16;
/// How many sessions in total may run at once: 1 to this.
pub const MAX_TOTAL_AT_ONCE: u32 = 32;
/// The least a budget may be: $0.01.
pub const MIN_BUDGET_MICROS: u64 = 10_000;
/// The most a run's budget may be: $100.
pub const MAX_RUN_BUDGET_MICROS: u64 = 100_000_000;
/// The most a day's budget may be: $1,000.
pub const MAX_DAY_BUDGET_MICROS: u64 = 1_000_000_000;
/// Maximum length of the categorizer's persistent user notes, in characters.
pub const MAX_CATEGORIZER_NOTES_CHARS: usize = 16_000;

/// Default categorizer debounce window, in seconds.
pub const DEFAULT_TRIAGE_DEBOUNCE_SECS: u64 = 20;
/// Minimum categorizer debounce window, in seconds.
pub const MIN_TRIAGE_DEBOUNCE_SECS: u64 = 1;
/// Maximum categorizer debounce window, in seconds.
pub const MAX_TRIAGE_DEBOUNCE_SECS: u64 = 600;
/// Default categorizer cooldown between runs, in seconds.
pub const DEFAULT_TRIAGE_COOLDOWN_SECS: u64 = 300;
/// Maximum categorizer cooldown (and fast-lane cooldown), in seconds.
pub const MAX_TRIAGE_COOLDOWN_SECS: u64 = 3600;
/// Default fast-lane categorizer cooldown, in seconds.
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

/// Categorizer debounce and cooldown timing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageTiming {
    /// Debounce window before categorizing buffered events, in seconds.
    #[serde(default = "default_triage_debounce_secs")]
    pub debounce_seconds: u64,
    /// Cooldown between categorizer runs, in seconds.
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

/// Settings for the single persistent Categorizer agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategorizerSettings {
    pub model: ModelName,
    #[serde(default, skip_serializing_if = "is_default")]
    pub timing: TriageTiming,
    /// Free-form instructions appended to the categorizer's prompt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// Default settings for persistent workstream Lead sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadSettings {
    pub default_model: ModelName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_run_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_micros: Option<u64>,
}

/// Default settings and concurrency limits for spawned Subagent sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSettings {
    pub default_model: ModelName,
    /// 0 to [`MAX_ROLE_AT_ONCE`].
    pub at_once: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_run_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_micros: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TotalSettings {
    /// 1 to [`MAX_TOTAL_AT_ONCE`].
    pub at_once: u32,
    /// All agents' most over the person's local day; none unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_micros: Option<u64>,
}

/// `agents.settings_get`'s answer, and what `agents.settings_put` takes back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSettings {
    /// One more with each change.
    pub revision: u64,
    pub categorizer: CategorizerSettings,
    pub lead: LeadSettings,
    pub subagent: SubagentSettings,
    pub total: TotalSettings,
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

        if !(MIN_TRIAGE_DEBOUNCE_SECS..=MAX_TRIAGE_DEBOUNCE_SECS)
            .contains(&s.categorizer.timing.debounce_seconds)
        {
            problems.push(Problem::new(
                "settings.categorizer.timing.debounce_seconds",
                format!("{MIN_TRIAGE_DEBOUNCE_SECS} to {MAX_TRIAGE_DEBOUNCE_SECS} seconds"),
            ));
        }
        if s.categorizer.timing.cooldown_seconds > MAX_TRIAGE_COOLDOWN_SECS {
            problems.push(Problem::new(
                "settings.categorizer.timing.cooldown_seconds",
                format!("0 to {MAX_TRIAGE_COOLDOWN_SECS} seconds"),
            ));
        }
        if let Some(fast) = s.categorizer.timing.fast_lane_cooldown_seconds
            && fast > MAX_TRIAGE_COOLDOWN_SECS
        {
            problems.push(Problem::new(
                "settings.categorizer.timing.fast_lane_cooldown_seconds",
                format!("0 to {MAX_TRIAGE_COOLDOWN_SECS} seconds"),
            ));
        }
        if s.categorizer
            .notes
            .chars()
            .nth(MAX_CATEGORIZER_NOTES_CHARS)
            .is_some()
        {
            problems.push(Problem::new(
                "settings.categorizer.notes",
                format!("at most {MAX_CATEGORIZER_NOTES_CHARS} characters"),
            ));
        }

        budget(
            &mut problems,
            "settings.lead.per_run_micros",
            s.lead.per_run_micros,
            MAX_RUN_BUDGET_MICROS,
        );
        budget(
            &mut problems,
            "settings.lead.per_day_micros",
            s.lead.per_day_micros,
            MAX_DAY_BUDGET_MICROS,
        );

        if s.subagent.at_once > MAX_ROLE_AT_ONCE {
            problems.push(Problem::new(
                "settings.subagent.at_once",
                format!("0 to {MAX_ROLE_AT_ONCE}"),
            ));
        }
        budget(
            &mut problems,
            "settings.subagent.per_run_micros",
            s.subagent.per_run_micros,
            MAX_RUN_BUDGET_MICROS,
        );
        budget(
            &mut problems,
            "settings.subagent.per_day_micros",
            s.subagent.per_day_micros,
            MAX_DAY_BUDGET_MICROS,
        );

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
