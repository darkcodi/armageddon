//! Plain-English guidelines for agents (Settings → Guidelines).
//!
//! Each [`Guideline`] has a [`GuidelineScope`] (`categorizer` or `general`), a `name`,
//! plain-English `text`, and an `enabled` toggle:
//!
//! - [`GuidelineScope::Categorizer`] guidelines are injected only into the Categorizer.
//! - [`GuidelineScope::General`] guidelines are injected into the Workstream Lead and Subagents,
//!   never into the Categorizer.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::text::short_text_problem;
use crate::time::Timestamp;

use super::ids::GuidelineId;
use super::proposals::done;

/// Maximum length of a guideline's name, in characters.
pub const MAX_GUIDELINE_NAME_CHARS: usize = 100;
/// Maximum length of a guideline's text, in characters.
pub const MAX_GUIDELINE_TEXT_CHARS: usize = 16_000;
/// Maximum guidelines a user may configure.
pub const MAX_GUIDELINES: usize = 100;

const fn default_true() -> bool {
    true
}

/// Which agents receive a guideline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidelineScope {
    /// Injected only into the Categorizer agent.
    Categorizer,
    /// Injected into the Workstream Lead and Subagents (never the Categorizer).
    #[default]
    General,
}

impl GuidelineScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Categorizer => "categorizer",
            Self::General => "general",
        }
    }
}

/// A configured plain-English guideline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guideline {
    pub id: GuidelineId,
    pub scope: GuidelineScope,
    pub name: String,
    pub text: String,
    pub enabled: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// `guidelines.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListGuidelines {}

/// `guidelines.list`'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuidelineList {
    pub guidelines: Vec<Guideline>,
}

/// `guidelines.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetGuideline {
    pub id: GuidelineId,
}

/// `guidelines.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateGuideline {
    #[serde(default)]
    pub scope: GuidelineScope,
    pub name: String,
    pub text: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// `guidelines.update`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateGuideline {
    pub id: GuidelineId,
    #[serde(default)]
    pub scope: GuidelineScope,
    pub name: String,
    pub text: String,
    pub enabled: bool,
}

/// `guidelines.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteGuideline {
    pub id: GuidelineId,
}

fn check_guideline_fields(name: &str, text: &str) -> Result<(), Vec<Problem>> {
    let mut problems = Vec::new();
    if let Some(why) = short_text_problem(name, MAX_GUIDELINE_NAME_CHARS) {
        problems.push(Problem::new("name", why));
    } else if name.trim().is_empty() {
        problems.push(Problem::new("name", "must not be empty"));
    }
    if text.trim().is_empty() {
        problems.push(Problem::new("text", "must not be empty"));
    } else if text.chars().nth(MAX_GUIDELINE_TEXT_CHARS).is_some() {
        problems.push(Problem::new(
            "text",
            format!("at most {MAX_GUIDELINE_TEXT_CHARS} characters"),
        ));
    }
    done(problems)
}

impl CreateGuideline {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        check_guideline_fields(&self.name, &self.text)
    }
}

impl UpdateGuideline {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        check_guideline_fields(&self.name, &self.text)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const T: &str = "2026-12-15T11:24:00Z";
    const GL: &str = "gl_01JFW000000000000000REPLY1";

    fn paths(result: Result<(), Vec<Problem>>) -> Vec<String> {
        result
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    #[test]
    fn guideline_id_checks_prefix_and_ulid() {
        assert!(GL.parse::<GuidelineId>().is_ok());
        assert!(
            "pb_01JFW000000000000000REPLY1"
                .parse::<GuidelineId>()
                .is_err()
        );
        assert!("gl_short".parse::<GuidelineId>().is_err());
    }

    #[test]
    fn create_and_update_guideline_validate_fields() {
        let mut create: CreateGuideline = serde_json::from_value(json!({
            "name": "One MR per subagent",
            "text": "Don't review more than 1 MR in each subagent."
        }))
        .unwrap();
        assert!(create.enabled);
        assert_eq!(create.scope, GuidelineScope::General);
        assert_eq!(create.check(), Ok(()));

        create.scope = GuidelineScope::Categorizer;
        create.name = "é".repeat(MAX_GUIDELINE_NAME_CHARS);
        create.text = "t".repeat(MAX_GUIDELINE_TEXT_CHARS);
        assert_eq!(create.check(), Ok(()));

        let bad = CreateGuideline {
            scope: GuidelineScope::General,
            name: "Bad\u{202e}Name".into(),
            text: "t".repeat(MAX_GUIDELINE_TEXT_CHARS + 1),
            enabled: true,
        };
        assert_eq!(paths(bad.check()), ["name", "text"]);

        let update = UpdateGuideline {
            id: GL.parse().unwrap(),
            scope: GuidelineScope::Categorizer,
            name: " ".into(),
            text: "   ".into(),
            enabled: false,
        };
        assert_eq!(paths(update.check()), ["name", "text"]);
    }

    #[test]
    fn guideline_and_list_round_trip() {
        let guideline = Guideline {
            id: GL.parse().unwrap(),
            scope: GuidelineScope::General,
            name: "One MR per subagent".into(),
            text: "Don't review more than 1 MR in each subagent.".into(),
            enabled: true,
            created_at: T.parse().unwrap(),
            updated_at: T.parse().unwrap(),
        };
        let wire = serde_json::to_value(&guideline).unwrap();
        assert_eq!(wire["scope"], "general");
        assert_eq!(
            serde_json::from_value::<Guideline>(wire).unwrap(),
            guideline
        );

        let list = GuidelineList {
            guidelines: vec![guideline],
        };
        let list_wire = serde_json::to_value(&list).unwrap();
        assert_eq!(
            serde_json::from_value::<GuidelineList>(list_wire).unwrap(),
            list
        );
    }
}
