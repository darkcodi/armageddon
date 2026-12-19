//! Plain-English playbooks and their per-playbook budgets (Proposal §2 & §7).
//!
//! A playbook describes *when* an event matches and *what* an agent should do when it does.
//! Leaving `do_instructions` empty makes the playbook triage-only: triage links or creates a
//! workstream or surfaces the event as `needs_you` without spawning an agent run.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::text::short_text_problem;
use crate::time::Timestamp;

use super::agents::settings::{MAX_RUN_BUDGET_MICROS, MIN_BUDGET_MICROS};
use super::ids::{ModelName, PlaybookId};
use super::proposals::done;

/// Maximum length of a playbook's name, in characters.
pub const MAX_PLAYBOOK_NAME_CHARS: usize = 100;
/// Maximum length of a playbook's `when` criteria, in characters.
pub const MAX_PLAYBOOK_WHEN_CHARS: usize = 1_000;
/// Maximum length of a playbook's `do_instructions`, in characters.
pub const MAX_PLAYBOOK_DO_CHARS: usize = 16_000;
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
    pub when: String,
    /// Instructions for the agent run. Empty means triage-only (creates/links a workstream or
    /// marks `needs_you` without spawning an agent run).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub do_instructions: String,
    pub model: ModelName,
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
    pub when: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub do_instructions: String,
    pub model: ModelName,
    pub budget: PlaybookBudget,
}

/// Five system-agnostic plain-English example presets.
pub fn builtin_presets() -> Vec<PlaybookPreset> {
    vec![
        PlaybookPreset {
            slug: "reply".into(),
            name: "Reply drafting".into(),
            description: "Draft a reply when someone asks you a direct question or mentions you in a thread.".into(),
            when: "A direct message, mention, or thread reply asks a question directed at me or requests my input.".into(),
            do_instructions: "Read the thread and any linked items across connected bridges for context. Draft a clear, concise reply in my voice using the bridge's reply action, citing any facts you relied on. Do not send anything automatically.".into(),
            model: ModelName::preset("sonnet"),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "review".into(),
            name: "Code review".into(),
            description: "Review a change request when your review is requested or a watched change updates.".into(),
            when: "A code change or merge request asks for my review, or receives a new revision while I am assigned as a reviewer.".into(),
            do_instructions: "Fetch the change diff and existing review comments from the bridge. Focus on correctness, security, edge cases, and regressions rather than style nits. Propose focused review comments or an approval draft for me to review.".into(),
            model: ModelName::preset("opus"),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "investigate".into(),
            name: "Alert investigation".into(),
            description: "Investigate a firing alert or error spike and summarize likely causes.".into(),
            when: "A high-severity alert fires or a recurring error spike appears on a watched monitor.".into(),
            do_instructions: "Inspect the alert details, recent changes, and related logs or telemetry using the available bridge read tools. Summarize the likely root cause, affected scope, and evidence, and draft a status update if appropriate.".into(),
            model: ModelName::preset("opus"),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "commitments".into(),
            name: "Track my commitments".into(),
            description: "Surface promises or follow-ups you made so they are tracked without running an agent.".into(),
            when: "I send a message or comment promising to follow up, review, check, or deliver something by a given time.".into(),
            do_instructions: String::new(),
            model: ModelName::preset("haiku"),
            budget: PlaybookBudget::default(),
        },
        PlaybookPreset {
            slug: "move-on-fix".into(),
            name: "Update linked ticket on fix".into(),
            description: "Propose updating a linked ticket's status or adding a comment when its fix lands.".into(),
            when: "A code change linked to an open ticket is merged or its checks finish passing.".into(),
            do_instructions: "Read the merged change and the linked ticket from their bridges. If the ticket is still in an earlier workflow state, propose transitioning it or posting a brief comment with the change reference.".into(),
            model: ModelName::preset("sonnet"),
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
    pub when: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub do_instructions: String,
    pub model: ModelName,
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
    pub when: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub do_instructions: String,
    pub model: ModelName,
    pub budget: PlaybookBudget,
}

/// `playbooks.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletePlaybook {
    pub id: PlaybookId,
}

fn check_playbook_fields(
    name: &str,
    when: &str,
    do_instructions: &str,
    budget: &PlaybookBudget,
    preset: Option<&str>,
) -> Result<(), Vec<Problem>> {
    let mut problems = Vec::new();
    if let Some(why) = short_text_problem(name, MAX_PLAYBOOK_NAME_CHARS) {
        problems.push(Problem::new("name", why));
    } else if name.trim().is_empty() {
        problems.push(Problem::new("name", "must not be empty"));
    }
    if when.trim().is_empty() {
        problems.push(Problem::new("when", "must not be empty"));
    } else if when.chars().nth(MAX_PLAYBOOK_WHEN_CHARS).is_some() {
        problems.push(Problem::new(
            "when",
            format!("at most {MAX_PLAYBOOK_WHEN_CHARS} characters"),
        ));
    }
    if do_instructions.chars().nth(MAX_PLAYBOOK_DO_CHARS).is_some() {
        problems.push(Problem::new(
            "do_instructions",
            format!("at most {MAX_PLAYBOOK_DO_CHARS} characters"),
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
            &self.when,
            &self.do_instructions,
            &self.budget,
            self.preset.as_deref(),
        )
    }
}

impl UpdatePlaybook {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        check_playbook_fields(
            &self.name,
            &self.when,
            &self.do_instructions,
            &self.budget,
            None,
        )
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
    fn builtin_presets_are_valid_system_agnostic_and_include_triage_only_commitments() {
        let presets = builtin_presets();
        let slugs: Vec<&str> = presets.iter().map(|p| p.slug.as_str()).collect();
        assert_eq!(
            slugs,
            [
                "reply",
                "review",
                "investigate",
                "commitments",
                "move-on-fix"
            ]
        );
        for preset in &presets {
            let create = CreatePlaybook {
                name: preset.name.clone(),
                enabled: true,
                when: preset.when.clone(),
                do_instructions: preset.do_instructions.clone(),
                model: preset.model.clone(),
                budget: preset.budget.clone(),
                preset: Some(preset.slug.clone()),
            };
            assert_eq!(create.check(), Ok(()), "{}", preset.slug);
            let combined = format!(
                "{} {} {} {}",
                preset.name, preset.description, preset.when, preset.do_instructions
            )
            .to_lowercase();
            for system in ["slack", "gitlab", "jira", "splunk", "sentry"] {
                assert!(
                    !combined.contains(system),
                    "preset {} mentions {system}",
                    preset.slug
                );
            }
        }
        let commitments = presets.iter().find(|p| p.slug == "commitments").unwrap();
        assert!(commitments.do_instructions.is_empty());
    }

    #[test]
    fn create_and_update_playbook_validate_fields_and_budgets() {
        let mut create: CreatePlaybook = serde_json::from_value(json!({
            "name": "Track my commitments",
            "when": "I promise to follow up",
            "model": "haiku"
        }))
        .unwrap();
        assert!(create.enabled);
        assert!(create.do_instructions.is_empty());
        assert_eq!(create.budget, PlaybookBudget::default());
        assert_eq!(create.check(), Ok(()));

        // Extreme valid bounds pass.
        create.name = "é".repeat(MAX_PLAYBOOK_NAME_CHARS);
        create.when = "w".repeat(MAX_PLAYBOOK_WHEN_CHARS);
        create.do_instructions = "d".repeat(MAX_PLAYBOOK_DO_CHARS);
        create.budget = PlaybookBudget {
            max_runs_per_hour: MAX_RUNS_PER_HOUR,
            max_open_per_subject: MAX_OPEN_PER_SUBJECT,
            per_run_micros: Some(MAX_RUN_BUDGET_MICROS),
        };
        assert_eq!(create.check(), Ok(()));

        // Invalid bounds report exact paths.
        let bad = CreatePlaybook {
            name: "Bad\u{202e}Name".into(),
            enabled: true,
            when: "   ".into(),
            do_instructions: "d".repeat(MAX_PLAYBOOK_DO_CHARS + 1),
            model: "opus".parse().unwrap(),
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
                "when",
                "do_instructions",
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
            when: "w".repeat(MAX_PLAYBOOK_WHEN_CHARS + 1),
            do_instructions: String::new(),
            model: "sonnet".parse().unwrap(),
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
                "when",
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
            name: "Track my commitments".into(),
            enabled: true,
            when: "I promise to follow up.".into(),
            do_instructions: String::new(),
            model: "haiku".parse().unwrap(),
            budget: PlaybookBudget::default(),
            preset: Some("commitments".into()),
            created_at: T.parse().unwrap(),
            updated_at: T.parse().unwrap(),
        };
        let wire = serde_json::to_value(&playbook).unwrap();
        assert!(wire.get("do_instructions").is_none());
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
