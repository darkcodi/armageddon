//! Pure form parsing and validation for Settings → Guidelines.

use armageddon_proto::local_api::GuidelineId;
use armageddon_proto::local_api::guidelines::{
    CreateGuideline, Guideline, GuidelineScope, MAX_GUIDELINE_NAME_CHARS, MAX_GUIDELINE_TEXT_CHARS,
    UpdateGuideline,
};
use armageddon_proto::text::short_text_problem;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Name,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FormProblem {
    pub field: Field,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftValues {
    pub scope: GuidelineScope,
    pub name: String,
    pub text: String,
    pub enabled: bool,
}

impl DraftValues {
    pub(super) fn for_scope(scope: GuidelineScope) -> Self {
        Self {
            scope,
            name: String::new(),
            text: String::new(),
            enabled: true,
        }
    }

    pub(super) fn from_guideline(g: &Guideline) -> Self {
        Self {
            scope: g.scope,
            name: g.name.clone(),
            text: g.text.clone(),
            enabled: g.enabled,
        }
    }
}

fn parse_common(v: &DraftValues) -> Result<(String, String), FormProblem> {
    let name = v.name.trim().to_owned();
    if name.is_empty() {
        return Err(FormProblem {
            field: Field::Name,
            message: "Name: enter a guideline name.".into(),
        });
    }
    if let Some(why) = short_text_problem(&name, MAX_GUIDELINE_NAME_CHARS) {
        return Err(FormProblem {
            field: Field::Name,
            message: format!("Name: {why}."),
        });
    }

    let text = v.text.trim().to_owned();
    if text.is_empty() {
        return Err(FormProblem {
            field: Field::Text,
            message: "Text: enter instructions for the agent.".into(),
        });
    }
    if text.chars().nth(MAX_GUIDELINE_TEXT_CHARS).is_some() {
        return Err(FormProblem {
            field: Field::Text,
            message: format!("Text: at most {MAX_GUIDELINE_TEXT_CHARS} characters."),
        });
    }

    Ok((name, text))
}

pub(super) fn to_create(v: &DraftValues) -> Result<CreateGuideline, FormProblem> {
    let (name, text) = parse_common(v)?;
    let req = CreateGuideline {
        scope: v.scope,
        name,
        text,
        enabled: v.enabled,
    };
    req.check().map_err(|problems| FormProblem {
        field: Field::Name,
        message: problems.into_iter().next().map_or_else(
            || "Invalid guideline.".into(),
            |p| format!("{}: {}", p.path, p.message),
        ),
    })?;
    Ok(req)
}

pub(super) fn to_update(id: GuidelineId, v: &DraftValues) -> Result<UpdateGuideline, FormProblem> {
    let (name, text) = parse_common(v)?;
    let req = UpdateGuideline {
        id,
        scope: v.scope,
        name,
        text,
        enabled: v.enabled,
    };
    req.check().map_err(|problems| FormProblem {
        field: Field::Name,
        message: problems.into_iter().next().map_or_else(
            || "Invalid guideline.".into(),
            |p| format!("{}: {}", p.path, p.message),
        ),
    })?;
    Ok(req)
}
