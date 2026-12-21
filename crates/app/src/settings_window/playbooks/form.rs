//! Pure form parsing, validation, and formatting for Settings → Playbooks.

use armageddon_proto::local_api::ModelName;
use armageddon_proto::local_api::PlaybookId;
use armageddon_proto::local_api::agents::settings::{MAX_RUN_BUDGET_MICROS, MIN_BUDGET_MICROS};
use armageddon_proto::local_api::playbooks::{
    CreatePlaybook, DEFAULT_MAX_OPEN_PER_SUBJECT, DEFAULT_MAX_RUNS_PER_HOUR, MAX_OPEN_PER_SUBJECT,
    MAX_PLAYBOOK_NAME_CHARS, MAX_PLAYBOOK_PROMPT_CHARS, MAX_RUNS_PER_HOUR, Playbook,
    PlaybookAutonomy, PlaybookBudget, PlaybookPreset, UpdatePlaybook,
};
use armageddon_proto::text::short_text_problem;

const DOLLAR: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Name,
    Prompt,
    Model,
    MaxRunsPerHour,
    MaxOpenPerSubject,
    PerRunDollars,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FormProblem {
    pub field: Field,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftValues {
    pub name: String,
    pub prompt: String,
    pub autonomy: PlaybookAutonomy,
    pub model: String,
    pub max_runs_per_hour: String,
    pub max_open_per_subject: String,
    pub per_run_dollars: String,
    pub enabled: bool,
    pub preset: Option<String>,
}

impl Default for DraftValues {
    fn default() -> Self {
        Self {
            name: String::new(),
            prompt: String::new(),
            autonomy: PlaybookAutonomy::ProposeOnly,
            model: String::new(),
            max_runs_per_hour: DEFAULT_MAX_RUNS_PER_HOUR.to_string(),
            max_open_per_subject: DEFAULT_MAX_OPEN_PER_SUBJECT.to_string(),
            per_run_dollars: String::new(),
            enabled: true,
            preset: None,
        }
    }
}

impl DraftValues {
    pub(super) fn from_playbook(pb: &Playbook) -> Self {
        Self {
            name: pb.name.clone(),
            prompt: pb.prompt.clone(),
            autonomy: pb.autonomy,
            model: pb
                .model
                .as_ref()
                .map_or_else(String::new, ToString::to_string),
            max_runs_per_hour: pb.budget.max_runs_per_hour.to_string(),
            max_open_per_subject: pb.budget.max_open_per_subject.to_string(),
            per_run_dollars: format_dollars(pb.budget.per_run_micros),
            enabled: pb.enabled,
            preset: pb.preset.clone(),
        }
    }

    pub(super) fn from_preset(preset: &PlaybookPreset) -> Self {
        Self {
            name: preset.name.clone(),
            prompt: preset.prompt.clone(),
            autonomy: preset.autonomy,
            model: preset
                .model
                .as_ref()
                .map_or_else(String::new, ToString::to_string),
            max_runs_per_hour: preset.budget.max_runs_per_hour.to_string(),
            max_open_per_subject: preset.budget.max_open_per_subject.to_string(),
            per_run_dollars: format_dollars(preset.budget.per_run_micros),
            enabled: true,
            preset: Some(preset.slug.clone()),
        }
    }
}

pub(super) fn autonomy_label(autonomy: PlaybookAutonomy) -> &'static str {
    match autonomy {
        PlaybookAutonomy::ProposeOnly => "Propose only",
        PlaybookAutonomy::AutonomousReadSubagents => "Auto read subagents",
        PlaybookAutonomy::AutonomousWriteSubagents => "Auto write subagents",
    }
}

pub(super) fn format_dollars(value: Option<u64>) -> String {
    let Some(m) = value else {
        return String::new();
    };
    let digits = format!("{:06}", m % DOLLAR);
    format!("{}.{:0<2}", m / DOLLAR, digits.trim_end_matches('0'))
}

pub(super) fn budget_summary(budget: &PlaybookBudget) -> String {
    let mut parts = vec![
        format!("{}/hr", budget.max_runs_per_hour),
        format!("{} open", budget.max_open_per_subject),
    ];
    if let Some(micros) = budget.per_run_micros {
        parts.push(format!("${}/run", format_dollars(Some(micros))));
    }
    parts.join(" · ")
}

fn parse_u32(raw: &str, min: u32, max: u32, field: Field, label: &str) -> Result<u32, FormProblem> {
    let trimmed = raw.trim();
    trimmed
        .parse::<u32>()
        .ok()
        .filter(|v| trimmed.bytes().all(|c| c.is_ascii_digit()) && (min..=max).contains(v))
        .ok_or_else(|| FormProblem {
            field,
            message: format!("{label}: enter a whole number from {min} to {max}."),
        })
}

fn parse_dollars(raw: &str) -> Result<Option<u64>, FormProblem> {
    let text = raw.trim();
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
        return Err(FormProblem {
            field: Field::PerRunDollars,
            message: "Max $ / run: use dollars with up to six decimal places, or leave blank."
                .into(),
        });
    }
    let value = whole
        .bytes()
        .chain(fraction.bytes())
        .chain(std::iter::repeat_n(b'0', 6 - fraction.len()))
        .try_fold(0u64, |n, d| {
            n.checked_mul(10)?.checked_add(u64::from(d - b'0'))
        });
    value
        .filter(|m| (MIN_BUDGET_MICROS..=MAX_RUN_BUDGET_MICROS).contains(m))
        .map(Some)
        .ok_or_else(|| FormProblem {
            field: Field::PerRunDollars,
            message: format!(
                "Max $ / run: enter $0.01 to ${}, or leave blank.",
                MAX_RUN_BUDGET_MICROS / DOLLAR
            ),
        })
}

fn parse_common(
    v: &DraftValues,
) -> Result<
    (
        String,
        String,
        PlaybookAutonomy,
        Option<ModelName>,
        PlaybookBudget,
    ),
    FormProblem,
> {
    let name = v.name.trim().to_owned();
    if name.is_empty() {
        return Err(FormProblem {
            field: Field::Name,
            message: "Name: enter a playbook name.".into(),
        });
    }
    if let Some(why) = short_text_problem(&name, MAX_PLAYBOOK_NAME_CHARS) {
        return Err(FormProblem {
            field: Field::Name,
            message: format!("Name: {why}."),
        });
    }

    let prompt = v.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err(FormProblem {
            field: Field::Prompt,
            message: "Prompt: describe when to act and what to do.".into(),
        });
    }
    if prompt.chars().nth(MAX_PLAYBOOK_PROMPT_CHARS).is_some() {
        return Err(FormProblem {
            field: Field::Prompt,
            message: format!("Prompt: at most {MAX_PLAYBOOK_PROMPT_CHARS} characters."),
        });
    }

    let model = if v.model.trim().is_empty() {
        None
    } else {
        Some(v.model.trim().parse().map_err(|_| FormProblem {
            field: Field::Model,
            message: "Model: enter a model ID or alias such as opus, sonnet, or haiku, or leave blank.".into(),
        })?)
    };

    let max_runs_per_hour = parse_u32(
        &v.max_runs_per_hour,
        1,
        MAX_RUNS_PER_HOUR,
        Field::MaxRunsPerHour,
        "Max runs / hour",
    )?;
    let max_open_per_subject = parse_u32(
        &v.max_open_per_subject,
        1,
        MAX_OPEN_PER_SUBJECT,
        Field::MaxOpenPerSubject,
        "Max open / subject",
    )?;
    let per_run_micros = parse_dollars(&v.per_run_dollars)?;

    Ok((
        name,
        prompt,
        v.autonomy,
        model,
        PlaybookBudget {
            max_runs_per_hour,
            max_open_per_subject,
            per_run_micros,
        },
    ))
}

pub(super) fn to_create(v: &DraftValues) -> Result<CreatePlaybook, FormProblem> {
    let (name, prompt, autonomy, model, budget) = parse_common(v)?;
    let req = CreatePlaybook {
        name,
        enabled: v.enabled,
        prompt,
        autonomy,
        model,
        budget,
        preset: v.preset.clone(),
    };
    req.check().map_err(|problems| FormProblem {
        field: Field::Name,
        message: problems.into_iter().next().map_or_else(
            || "Invalid playbook.".into(),
            |p| format!("{}: {}", p.path, p.message),
        ),
    })?;
    Ok(req)
}

pub(super) fn to_update(id: PlaybookId, v: &DraftValues) -> Result<UpdatePlaybook, FormProblem> {
    let (name, prompt, autonomy, model, budget) = parse_common(v)?;
    let req = UpdatePlaybook {
        id,
        name,
        enabled: v.enabled,
        prompt,
        autonomy,
        model,
        budget,
    };
    req.check().map_err(|problems| FormProblem {
        field: Field::Name,
        message: problems.into_iter().next().map_or_else(
            || "Invalid playbook.".into(),
            |p| format!("{}: {}", p.path, p.message),
        ),
    })?;
    Ok(req)
}
