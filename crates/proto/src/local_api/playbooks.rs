//! Plain-English playbooks and their per-playbook budgets.
//!
//! A playbook uses a single unified `prompt` that tells the Lead agent when to act and what to do,
//! paired with an explicit [`PlaybookAutonomy`] level controlling whether it may only propose
//! actions/subagents or launch read-only / folder-writing subagents automatically.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::text::short_text_problem;
use crate::time::Timestamp;

use super::agents::settings::{MAX_RUN_BUDGET_MICROS, MIN_BUDGET_MICROS};
use super::ids::{ModelName, PlaybookId};
use super::proposals::done;

/// Maximum length of a playbook's name, in characters.
pub const MAX_PLAYBOOK_NAME_CHARS: usize = 100;
/// Maximum length of a playbook's unified `prompt`, in characters.
pub const MAX_PLAYBOOK_PROMPT_CHARS: usize = 16_000;
/// Default maximum runs per hour for one playbook.
pub const DEFAULT_MAX_RUNS_PER_HOUR: u32 = 3;
/// Upper bound on runs per hour for one playbook.
pub const MAX_RUNS_PER_HOUR: u32 = 100;
/// Default maximum open (in-flight or pending) runs per subject for one playbook.
pub const DEFAULT_MAX_OPEN_PER_SUBJECT: u32 = 1;
/// Upper bound on open runs per subject for one playbook.
pub const MAX_OPEN_PER_SUBJECT: u32 = 10;
/// Maximum playbooks a user may configure.
pub const MAX_PLAYBOOKS: usize = 100;

const fn default_true() -> bool {
    true
}

/// How far a playbook may act without waiting for the person to launch a subagent.
/// Outbound bridge actions and `git.push` always follow autonomy rules (I1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybookAutonomy {
    /// Draft proposals and suggest subagents; never spawn subagents automatically.
    #[default]
    ProposeOnly,
    /// May automatically spawn read-only subagents.
    AutonomousReadSubagents,
    /// May automatically spawn read-only or write-folder subagents (within granted folders).
    AutonomousWriteSubagents,
}

/// Rate and spend limits for one playbook.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookBudget {
    /// Maximum runs this playbook may start per rolling hour (1..=[`MAX_RUNS_PER_HOUR`]).
    pub max_runs_per_hour: u32,
    /// Maximum open runs or pending proposals per subject (1..=[`MAX_OPEN_PER_SUBJECT`]).
    pub max_open_per_subject: u32,
    /// Optional per-run budget cap in micro-dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_run_micros: Option<u64>,
}

impl Default for PlaybookBudget {
    fn default() -> Self {
        Self {
            max_runs_per_hour: DEFAULT_MAX_RUNS_PER_HOUR,
            max_open_per_subject: DEFAULT_MAX_OPEN_PER_SUBJECT,
            per_run_micros: None,
        }
    }
}

impl PlaybookBudget {
    pub fn check(&self, prefix: &str, problems: &mut Vec<Problem>) {
        if !(1..=MAX_RUNS_PER_HOUR).contains(&self.max_runs_per_hour) {
            problems.push(Problem::new(
                format!("{prefix}.max_runs_per_hour"),
                format!("1 to {MAX_RUNS_PER_HOUR}"),
            ));
        }
        if !(1..=MAX_OPEN_PER_SUBJECT).contains(&self.max_open_per_subject) {
            problems.push(Problem::new(
                format!("{prefix}.max_open_per_subject"),
                format!("1 to {MAX_OPEN_PER_SUBJECT}"),
            ));
        }
        if let Some(micros) = self.per_run_micros
            && !(MIN_BUDGET_MICROS..=MAX_RUN_BUDGET_MICROS).contains(&micros)
        {
            problems.push(Problem::new(
                format!("{prefix}.per_run_micros"),
                format!("{MIN_BUDGET_MICROS} to {MAX_RUN_BUDGET_MICROS} micro-dollars"),
            ));
        }
    }
}

/// A configured plain-English playbook.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playbook {
    pub id: PlaybookId,
    pub name: String,
    pub enabled: bool,
    pub prompt: String,
    #[serde(default)]
    pub autonomy: PlaybookAutonomy,
    /// Optional model override; falls back to Lead/Subagent default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelName>,
    pub budget: PlaybookBudget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A built-in starting preset the person can adopt and customize.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookPreset {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    #[serde(default)]
    pub autonomy: PlaybookAutonomy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelName>,
    pub budget: PlaybookBudget,
}

/// Five concise, system-agnostic single-prompt starting presets.
pub fn builtin_presets() -> Vec<PlaybookPreset> {
    vec![
        PlaybookPreset {
            slug: "reply".into(),
            name: "Reply drafting".into(),
            description: "Draft a reply when someone asks you a direct question or mentions you in a thread.".into(),
            prompt: "When a direct message, mention, or thread reply asks a question directed at me or requests my input, read the thread and any linked items across connected bridges. Draft a clear, concise reply in my voice citing the facts you relied on. Do not send anything automatically.".into(),
            autonomy: PlaybookAutonomy::ProposeOnly,
            model: Some(ModelName::preset("sonnet")),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "review".into(),
            name: "Code review".into(),
            description: "Review a change request when your review is requested or a watched change updates.".into(),
            prompt: "When a code change asks for my review or gets a new revision while I am assigned as a reviewer, fetch the diff and existing comments. Focus on correctness, security, edge cases, and regressions rather than style nits, and propose concise review comments or an approval draft.".into(),
            autonomy: PlaybookAutonomy::AutonomousReadSubagents,
            model: Some(ModelName::preset("opus")),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "pr-fix".into(),
            name: "PR comment fix".into(),
            description: "Investigate review comments or failing checks on your own change and propose a fix.".into(),
            prompt: "When a review comment requests changes or a check fails on an open change I own, inspect the diff, comment, and failing output. If a local folder is attached to the workstream, prepare a minimal fix and propose a git push for my review; otherwise propose a subagent launch or reply.".into(),
            autonomy: PlaybookAutonomy::ProposeOnly,
            model: Some(ModelName::preset("opus")),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "investigate".into(),
            name: "Alert investigation".into(),
            description: "Investigate a firing alert or error spike and summarize likely causes.".into(),
            prompt: "When a high-severity alert fires or a recurring error spike appears on a watched monitor, inspect the alert details, recent changes, and related logs or telemetry with read-only bridge tools. Summarize the likely root cause, affected scope, and evidence, and draft a status update if helpful.".into(),
            autonomy: PlaybookAutonomy::AutonomousReadSubagents,
            model: Some(ModelName::preset("opus")),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "commitments".into(),
            name: "Track commitments".into(),
            description: "Surface promises or follow-ups you made so they are tracked on the workstream.".into(),
            prompt: "When I send a message or comment promising to follow up, review, check, or deliver something by a given time, propose adding that promise to the workstream with the recipient, short text, and due date if stated.".into(),
            autonomy: PlaybookAutonomy::ProposeOnly,
            model: Some(ModelName::preset("haiku")),
            budget: PlaybookBudget::default(),
        },
    ]
}

/// `playbooks.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPlaybooks {}

/// `playbooks.list`'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookList {
    pub playbooks: Vec<Playbook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<PlaybookPreset>,
}

/// `playbooks.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetPlaybook {
    pub id: PlaybookId,
}

/// `playbooks.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePlaybook {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub prompt: String,
    #[serde(default)]
    pub autonomy: PlaybookAutonomy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelName>,
    #[serde(default)]
    pub budget: PlaybookBudget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
}

/// `playbooks.update`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePlaybook {
    pub id: PlaybookId,
    pub name: String,
    pub enabled: bool,
    pub prompt: String,
    #[serde(default)]
    pub autonomy: PlaybookAutonomy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelName>,
    pub budget: PlaybookBudget,
}

/// `playbooks.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletePlaybook {
    pub id: PlaybookId,
}

fn check_playbook_fields(
    name: &str,
    prompt: &str,
    budget: &PlaybookBudget,
    preset: Option<&str>,
) -> Result<(), Vec<Problem>> {
    let mut problems = Vec::new();
    if let Some(why) = short_text_problem(name, MAX_PLAYBOOK_NAME_CHARS) {
        problems.push(Problem::new("name", why));
    } else if name.trim().is_empty() {
        problems.push(Problem::new("name", "must not be empty"));
    }
    if prompt.trim().is_empty() {
        problems.push(Problem::new("prompt", "must not be empty"));
    } else if prompt.chars().nth(MAX_PLAYBOOK_PROMPT_CHARS).is_some() {
        problems.push(Problem::new(
            "prompt",
            format!("at most {MAX_PLAYBOOK_PROMPT_CHARS} characters"),
        ));
    }
    budget.check("budget", &mut problems);
    if let Some(slug) = preset {
        if let Some(why) = short_text_problem(slug, MAX_PLAYBOOK_NAME_CHARS) {
            problems.push(Problem::new("preset", why));
        } else if slug.trim().is_empty() {
            problems.push(Problem::new("preset", "must not be empty"));
        }
    }
    done(problems)
}

impl CreatePlaybook {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        check_playbook_fields(
            &self.name,
            &self.prompt,
            &self.budget,
            self.preset.as_deref(),
        )
    }
}

impl UpdatePlaybook {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        check_playbook_fields(&self.name, &self.prompt, &self.budget, None)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const T: &str = "2026-12-15T11:24:00Z";
    const PB: &str = "pb_01JFW000000000000000REPLY1";

    fn paths(result: Result<(), Vec<Problem>>) -> Vec<String> {
        result
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    #[test]
    fn playbook_id_checks_prefix_and_ulid() {
        assert!(PB.parse::<PlaybookId>().is_ok());
        assert!(
            "ws_01JFW000000000000000REPLY1"
                .parse::<PlaybookId>()
                .is_err()
        );
        assert!("pb_short".parse::<PlaybookId>().is_err());
    }

    #[test]
    fn builtin_presets_are_valid_and_system_agnostic() {
        let presets = builtin_presets();
        let slugs: Vec<&str> = presets.iter().map(|p| p.slug.as_str()).collect();
        assert_eq!(
            slugs,
            ["reply", "review", "pr-fix", "investigate", "commitments"]
        );
        for preset in &presets {
            let create = CreatePlaybook {
                name: preset.name.clone(),
                enabled: true,
                prompt: preset.prompt.clone(),
                autonomy: preset.autonomy,
                model: preset.model.clone(),
                budget: preset.budget.clone(),
                preset: Some(preset.slug.clone()),
            };
            assert_eq!(create.check(), Ok(()), "{}", preset.slug);
            let combined =
                format!("{} {} {}", preset.name, preset.description, preset.prompt).to_lowercase();
            for system in ["slack", "gitlab", "jira", "splunk", "sentry"] {
                assert!(
                    !combined.contains(system),
                    "preset {} mentions {system}",
                    preset.slug
                );
            }
        }
    }

    #[test]
    fn create_and_update_playbook_validate_fields_and_budgets() {
        let mut create: CreatePlaybook = serde_json::from_value(json!({
            "name": "Track commitments",
            "prompt": "When I promise something, propose tracking it."
        }))
        .unwrap();
        assert!(create.enabled);
        assert_eq!(create.autonomy, PlaybookAutonomy::ProposeOnly);
        assert_eq!(create.model, None);
        assert_eq!(create.budget, PlaybookBudget::default());
        assert_eq!(create.check(), Ok(()));

        create.name = "é".repeat(MAX_PLAYBOOK_NAME_CHARS);
        create.prompt = "p".repeat(MAX_PLAYBOOK_PROMPT_CHARS);
        create.model = Some("opus".parse().unwrap());
        create.budget = PlaybookBudget {
            max_runs_per_hour: MAX_RUNS_PER_HOUR,
            max_open_per_subject: MAX_OPEN_PER_SUBJECT,
            per_run_micros: Some(MAX_RUN_BUDGET_MICROS),
        };
        assert_eq!(create.check(), Ok(()));

        let bad = CreatePlaybook {
            name: "Bad\u{202e}Name".into(),
            enabled: true,
            prompt: "p".repeat(MAX_PLAYBOOK_PROMPT_CHARS + 1),
            autonomy: PlaybookAutonomy::AutonomousReadSubagents,
            model: None,
            budget: PlaybookBudget {
                max_runs_per_hour: 0,
                max_open_per_subject: MAX_OPEN_PER_SUBJECT + 1,
                per_run_micros: Some(MIN_BUDGET_MICROS - 1),
            },
            preset: Some("  ".into()),
        };
        assert_eq!(
            paths(bad.check()),
            [
                "name",
                "prompt",
                "budget.max_runs_per_hour",
                "budget.max_open_per_subject",
                "budget.per_run_micros",
                "preset",
            ]
        );

        let update = UpdatePlaybook {
            id: PB.parse().unwrap(),
            name: " ".into(),
            enabled: false,
            prompt: "   ".into(),
            autonomy: PlaybookAutonomy::AutonomousWriteSubagents,
            model: Some("sonnet".parse().unwrap()),
            budget: PlaybookBudget {
                max_runs_per_hour: MAX_RUNS_PER_HOUR + 1,
                max_open_per_subject: 0,
                per_run_micros: Some(MAX_RUN_BUDGET_MICROS + 1),
            },
        };
        assert_eq!(
            paths(update.check()),
            [
                "name",
                "prompt",
                "budget.max_runs_per_hour",
                "budget.max_open_per_subject",
                "budget.per_run_micros",
            ]
        );
    }

    #[test]
    fn playbook_and_list_round_trip() {
        let playbook = Playbook {
            id: PB.parse().unwrap(),
            name: "Track commitments".into(),
            enabled: true,
            prompt: "Surface promises I make.".into(),
            autonomy: PlaybookAutonomy::ProposeOnly,
            model: None,
            budget: PlaybookBudget::default(),
            preset: Some("commitments".into()),
            created_at: T.parse().unwrap(),
            updated_at: T.parse().unwrap(),
        };
        let wire = serde_json::to_value(&playbook).unwrap();
        assert!(wire.get("model").is_none());
        assert_eq!(wire["autonomy"], "propose_only");
        assert_eq!(serde_json::from_value::<Playbook>(wire).unwrap(), playbook);

        let list = PlaybookList {
            playbooks: vec![playbook],
            presets: builtin_presets(),
        };
        let list_wire = serde_json::to_value(&list).unwrap();
        assert_eq!(
            serde_json::from_value::<PlaybookList>(list_wire).unwrap(),
            list
        );
    }
}
