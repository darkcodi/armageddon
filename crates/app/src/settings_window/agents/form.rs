//! Pure form parsing, validation, and formatting for Settings → Agents (v0.3.0).

use armageddon_proto::local_api::agents::settings::{
    AgentSettings, MAX_CATEGORIZER_NOTES_CHARS, MAX_DAY_BUDGET_MICROS, MAX_ROLE_AT_ONCE,
    MAX_RUN_BUDGET_MICROS, MAX_TOTAL_AT_ONCE, MAX_TRIAGE_COOLDOWN_SECS, MAX_TRIAGE_DEBOUNCE_SECS,
    MIN_BUDGET_MICROS, MIN_TRIAGE_DEBOUNCE_SECS, PutAgentSettings,
};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum Field {
    CategorizerModel,
    TriageDebounce,
    TriageCooldown,
    TriageFastLaneCooldown,
    LeadModel,
    LeadRun,
    LeadDay,
    SubagentModel,
    SubagentAtOnce,
    SubagentRun,
    SubagentDay,
    TotalAtOnce,
    TotalDay,
}

use Field::*;

impl Field {
    pub(super) const ALL: [Field; 13] = [
        CategorizerModel,
        TriageDebounce,
        TriageCooldown,
        TriageFastLaneCooldown,
        LeadModel,
        LeadRun,
        LeadDay,
        SubagentModel,
        SubagentAtOnce,
        SubagentRun,
        SubagentDay,
        TotalAtOnce,
        TotalDay,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            CategorizerModel => "Model",
            TriageDebounce => "Debounce (s)",
            TriageCooldown => "Cooldown (s)",
            TriageFastLaneCooldown => "Fast lane cooldown (s)",
            LeadModel => "Default model",
            LeadRun => "Per run ($)",
            LeadDay => "Per day ($)",
            SubagentModel => "Default model",
            SubagentAtOnce => "Max concurrent",
            SubagentRun => "Per run ($)",
            SubagentDay => "Per day ($)",
            TotalAtOnce => "Max concurrent",
            TotalDay => "Per day ($)",
        }
    }

    pub(super) fn section(self) -> &'static str {
        match self {
            CategorizerModel | TriageDebounce | TriageCooldown | TriageFastLaneCooldown => {
                "Categorizer"
            }
            LeadModel | LeadRun | LeadDay => "Workstream Lead",
            SubagentModel | SubagentAtOnce | SubagentRun | SubagentDay => "Subagents",
            TotalAtOnce | TotalDay => "Total",
        }
    }
}

const DOLLAR: u64 = 1_000_000;

fn dollars(value: Option<u64>) -> String {
    let Some(m) = value else {
        return String::new();
    };
    let digits = format!("{:06}", m % DOLLAR);
    format!("{}.{:0<2}", m / DOLLAR, digits.trim_end_matches('0'))
}

fn amount(text: &str, max: u64) -> Result<Option<u64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
        || fraction.len() > 6
    {
        return Err("Use dollars with up to six decimal places, or leave blank.".into());
    }
    let value = whole
        .bytes()
        .chain(fraction.bytes())
        .chain(std::iter::repeat_n(b'0', 6 - fraction.len()))
        .try_fold(0u64, |n, d| {
            n.checked_mul(10)?.checked_add(u64::from(d - b'0'))
        });
    value
        .filter(|m| (MIN_BUDGET_MICROS..=max).contains(m))
        .map(Some)
        .ok_or_else(|| format!("Enter $0.01 to ${}, or leave blank.", max / DOLLAR))
}

fn count(s: &str, min: u32, max: u32) -> Result<u32, String> {
    let s = s.trim();
    s.parse::<u32>()
        .ok()
        .filter(|v| s.bytes().all(|c| c.is_ascii_digit()) && (min..=max).contains(v))
        .ok_or_else(|| format!("Enter a whole number from {min} to {max}."))
}

fn seconds(s: &str, min: u64, max: u64) -> Result<u64, String> {
    let s = s.trim();
    s.parse::<u64>()
        .ok()
        .filter(|v| s.bytes().all(|c| c.is_ascii_digit()) && (min..=max).contains(v))
        .ok_or_else(|| format!("Enter a whole number from {min} to {max} seconds."))
}

fn optional_seconds(s: &str, max: u64) -> Result<Option<u64>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<u64>()
        .ok()
        .filter(|v| s.bytes().all(|c| c.is_ascii_digit()) && *v <= max)
        .map(Some)
        .ok_or_else(|| {
            format!("Enter a whole number from 0 to {max} seconds, or leave blank to turn off.")
        })
}

pub(super) fn fields(s: &AgentSettings) -> Vec<(Field, String)> {
    vec![
        (CategorizerModel, s.categorizer.model.to_string()),
        (
            TriageDebounce,
            s.categorizer.timing.debounce_seconds.to_string(),
        ),
        (
            TriageCooldown,
            s.categorizer.timing.cooldown_seconds.to_string(),
        ),
        (
            TriageFastLaneCooldown,
            s.categorizer
                .timing
                .fast_lane_cooldown_seconds
                .map_or_else(String::new, |v| v.to_string()),
        ),
        (LeadModel, s.lead.default_model.to_string()),
        (LeadRun, dollars(s.lead.per_run_micros)),
        (LeadDay, dollars(s.lead.per_day_micros)),
        (SubagentModel, s.subagent.default_model.to_string()),
        (SubagentAtOnce, s.subagent.at_once.to_string()),
        (SubagentRun, dollars(s.subagent.per_run_micros)),
        (SubagentDay, dollars(s.subagent.per_day_micros)),
        (TotalAtOnce, s.total.at_once.to_string()),
        (TotalDay, dollars(s.total.per_day_micros)),
    ]
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Problem {
    pub field: Option<Field>,
    pub message: String,
}

pub(super) fn edited(
    mut s: AgentSettings,
    read: impl Fn(Field) -> String,
    notes: String,
) -> Result<AgentSettings, Problem> {
    if notes.chars().nth(MAX_CATEGORIZER_NOTES_CHARS).is_some() {
        return Err(Problem {
            field: None,
            message: format!(
                "Categorizer · Notes must be at most {MAX_CATEGORIZER_NOTES_CHARS} characters."
            ),
        });
    }
    s.categorizer.notes = notes;

    for field in Field::ALL {
        let value = read(field);
        let mut apply = || -> Result<(), String> {
            match field {
                CategorizerModel => {
                    s.categorizer.model = value
                        .trim()
                        .parse()
                        .map_err(|_| "Enter a model ID or alias such as sonnet.".to_string())?
                }
                TriageDebounce => {
                    s.categorizer.timing.debounce_seconds =
                        seconds(&value, MIN_TRIAGE_DEBOUNCE_SECS, MAX_TRIAGE_DEBOUNCE_SECS)?
                }
                TriageCooldown => {
                    s.categorizer.timing.cooldown_seconds =
                        seconds(&value, 0, MAX_TRIAGE_COOLDOWN_SECS)?
                }
                TriageFastLaneCooldown => {
                    s.categorizer.timing.fast_lane_cooldown_seconds =
                        optional_seconds(&value, MAX_TRIAGE_COOLDOWN_SECS)?
                }
                LeadModel => {
                    s.lead.default_model = value
                        .trim()
                        .parse()
                        .map_err(|_| "Enter a model ID or alias such as opus.".to_string())?
                }
                LeadRun => s.lead.per_run_micros = amount(&value, MAX_RUN_BUDGET_MICROS)?,
                LeadDay => s.lead.per_day_micros = amount(&value, MAX_DAY_BUDGET_MICROS)?,
                SubagentModel => {
                    s.subagent.default_model = value
                        .trim()
                        .parse()
                        .map_err(|_| "Enter a model ID or alias such as sonnet.".to_string())?
                }
                SubagentAtOnce => s.subagent.at_once = count(&value, 0, MAX_ROLE_AT_ONCE)?,
                SubagentRun => s.subagent.per_run_micros = amount(&value, MAX_RUN_BUDGET_MICROS)?,
                SubagentDay => s.subagent.per_day_micros = amount(&value, MAX_DAY_BUDGET_MICROS)?,
                TotalAtOnce => s.total.at_once = count(&value, 1, MAX_TOTAL_AT_ONCE)?,
                TotalDay => s.total.per_day_micros = amount(&value, MAX_DAY_BUDGET_MICROS)?,
            }
            Ok(())
        };
        if let Err(why) = apply() {
            return Err(Problem {
                field: Some(field),
                message: format!("{} · {}. {why}", field.section(), field.label()),
            });
        }
    }
    Ok(s)
}

pub(super) fn supported(settings: &AgentSettings) -> bool {
    PutAgentSettings {
        settings: settings.clone(),
    }
    .check()
    .is_ok()
}

pub(super) fn warning(s: &AgentSettings) -> Option<String> {
    if let Some(day) = s
        .lead
        .per_day_micros
        .into_iter()
        .chain(s.total.per_day_micros)
        .min()
        && s.lead.per_run_micros.is_none_or(|run| run > day)
    {
        return Some(format!(
            "Workstream Lead needs a per-run budget of ${} or less to start.",
            dollars(Some(day))
        ));
    }
    if s.subagent.at_once > 0
        && let Some(day) = s
            .subagent
            .per_day_micros
            .into_iter()
            .chain(s.total.per_day_micros)
            .min()
        && s.subagent.per_run_micros.is_none_or(|run| run > day)
    {
        return Some(format!(
            "Subagents need a per-run budget of ${} or less to start.",
            dollars(Some(day))
        ));
    }
    None
}
