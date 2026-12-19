//! Preserve the exact revision, role identities and micro-dollar amounts from the daemon.

use armageddon_proto::local_api::agents::settings::{
    AgentSettings, MAX_DAY_BUDGET_MICROS, MAX_ROLE_AT_ONCE, MAX_RUN_BUDGET_MICROS,
    MAX_TOTAL_AT_ONCE, MAX_TRIAGE_COOLDOWN_SECS, MAX_TRIAGE_DEBOUNCE_SECS, MIN_BUDGET_MICROS,
    MIN_TRIAGE_DEBOUNCE_SECS, PutAgentSettings,
};
use armageddon_proto::local_api::proposals::AgentRole;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum Field {
    Model(usize),
    AtOnce(Option<usize>),
    Run(usize),
    Day(Option<usize>),
    TriageDebounce,
    TriageCooldown,
    TriageFastLaneCooldown,
}

use Field::*;

impl Field {
    pub(super) fn budget(self) -> bool {
        matches!(self, Run(_) | Day(_))
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Model(_) => "Model",
            AtOnce(_) => "At once",
            Run(_) => "Per run ($)",
            Day(_) => "Per day ($)",
            TriageDebounce => "Debounce (s)",
            TriageCooldown => "Cooldown (s)",
            TriageFastLaneCooldown => "Fast lane cooldown (s)",
        }
    }
}

pub(super) fn name(role: AgentRole) -> &'static str {
    use AgentRole::*;
    match role {
        Triage => "Triage",
        Summarize => "Summarizer",
        Drafter => "Drafter",
        Assistant => "Assistant",
        Investigator => "Investigator",
        Reviewer => "Reviewer",
        Coder => "Coder",
    }
}

const DOLLAR: u64 = 1_000_000;

fn dollars(value: Option<u64>) -> String {
    let Some(m) = value else { return String::new() };
    let digits = format!("{:06}", m % DOLLAR);
    format!("{}.{:0<2}", m / DOLLAR, digits.trim_end_matches('0'))
}

fn amount(text: &str, max: u64) -> Result<Option<u64>, String> {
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

pub(super) fn fields(s: &AgentSettings) -> Vec<(Field, String)> {
    let mut values = vec![
        (AtOnce(None), s.total.at_once.to_string()),
        (Day(None), dollars(s.total.per_day_micros)),
        (TriageDebounce, s.triage_timing.debounce_seconds.to_string()),
        (TriageCooldown, s.triage_timing.cooldown_seconds.to_string()),
        (
            TriageFastLaneCooldown,
            s.triage_timing
                .fast_lane_cooldown_seconds
                .map_or_else(String::new, |v| v.to_string()),
        ),
    ];
    for (i, r) in s.roles.iter().enumerate() {
        values.extend([
            (Model(i), r.model.to_string()),
            (AtOnce(Some(i)), r.at_once.to_string()),
            (Run(i), dollars(r.per_run_micros)),
            (Day(Some(i)), dollars(r.per_day_micros)),
        ]);
    }
    values
}

fn count(s: &str, min: u32, max: u32) -> Result<u32, String> {
    s.parse::<u32>()
        .ok()
        .filter(|v| s.bytes().all(|c| c.is_ascii_digit()) && (min..=max).contains(v))
        .ok_or_else(|| format!("Enter a whole number from {min} to {max}."))
}

fn seconds(s: &str, min: u64, max: u64) -> Result<u64, String> {
    s.parse::<u64>()
        .ok()
        .filter(|v| s.bytes().all(|c| c.is_ascii_digit()) && (min..=max).contains(v))
        .ok_or_else(|| format!("Enter a whole number from {min} to {max} seconds."))
}

fn optional_seconds(s: &str, max: u64) -> Result<Option<u64>, String> {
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

#[derive(Debug)]
pub(super) struct Problem {
    pub field: Field,
    pub message: String,
}

/// Parse the controls into the complete form. The caller supplies the current bridge selection.
pub(super) fn edited(
    mut s: AgentSettings,
    read: impl Fn(Field) -> String,
) -> Result<AgentSettings, Problem> {
    let roles = (0..s.roles.len()).flat_map(|i| [Model(i), AtOnce(Some(i)), Run(i), Day(Some(i))]);
    for field in [
        AtOnce(None),
        Day(None),
        TriageDebounce,
        TriageCooldown,
        TriageFastLaneCooldown,
    ]
    .into_iter()
    .chain(roles)
    {
        let value = read(field);
        let mut apply = || -> Result<(), String> {
            match field {
                AtOnce(None) => s.total.at_once = count(&value, 1, MAX_TOTAL_AT_ONCE)?,
                AtOnce(Some(i)) => s.roles[i].at_once = count(&value, 0, MAX_ROLE_AT_ONCE)?,
                Model(i) => {
                    s.roles[i].model = value
                        .parse()
                        .map_err(|_| "Enter a model ID or alias such as opus.".to_string())?
                }
                Run(i) => s.roles[i].per_run_micros = amount(&value, MAX_RUN_BUDGET_MICROS)?,
                Day(Some(i)) => s.roles[i].per_day_micros = amount(&value, MAX_DAY_BUDGET_MICROS)?,
                Day(None) => s.total.per_day_micros = amount(&value, MAX_DAY_BUDGET_MICROS)?,
                TriageDebounce => {
                    s.triage_timing.debounce_seconds =
                        seconds(&value, MIN_TRIAGE_DEBOUNCE_SECS, MAX_TRIAGE_DEBOUNCE_SECS)?
                }
                TriageCooldown => {
                    s.triage_timing.cooldown_seconds = seconds(&value, 0, MAX_TRIAGE_COOLDOWN_SECS)?
                }
                TriageFastLaneCooldown => {
                    s.triage_timing.fast_lane_cooldown_seconds =
                        optional_seconds(&value, MAX_TRIAGE_COOLDOWN_SECS)?
                }
            }
            Ok(())
        };
        if let Err(why) = apply() {
            let label = match field {
                AtOnce(None) | Day(None) => "All roles",
                TriageDebounce | TriageCooldown | TriageFastLaneCooldown => "Triage timing",
                Model(i) | AtOnce(Some(i)) | Run(i) | Day(Some(i)) => name(s.roles[i].role),
            };
            return Err(Problem {
                field,
                message: format!("{label} · {}. {why}", field.label()),
            });
        }
    }
    Ok(s)
}

/// Never try to repair or replace roles that this version cannot represent.
pub(super) fn supported(settings: &AgentSettings) -> bool {
    PutAgentSettings {
        settings: settings.clone(),
    }
    .check()
    .is_ok()
}

pub(super) fn warning(s: &AgentSettings) -> Option<String> {
    for r in &s.roles {
        if r.at_once == 0 {
            continue;
        }
        let Some(day) = r
            .per_day_micros
            .into_iter()
            .chain(s.total.per_day_micros)
            .min()
        else {
            continue;
        };
        if r.per_run_micros.is_none_or(|run| run > day) {
            return Some(format!(
                "{} needs a per-run budget of ${} or less to start.",
                name(r.role),
                dollars(Some(day))
            ));
        }
    }
    None
}
