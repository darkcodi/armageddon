//! What the model sees of an event: everything a person would read to triage it, and
//! nothing the source keeps for itself.
//!
//! Left out: ids, links, the scope, refs, scan and request ids, and `raw`, which SPEC §10.1
//! says is "never interpreted" (sending it to a model would interpret it, at up to 256 KiB a
//! call). Of the context, only the last [`CONTEXT_KEPT`] items.

use armageddon_proto::{Fields, TextFormat, Timestamp};
use serde::{Deserialize, Serialize};

use super::TriageEvent;

/// How many context items, the latest, the model sees.
pub const CONTEXT_KEPT: usize = 5;

/// The data block of a triage call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageData {
    pub events: Vec<TriageItem>,
}

/// One event, as the model sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageItem {
    /// Ours, for this call: `e1`, `e2`…
    #[serde(rename = "ref")]
    pub r#ref: String,
    pub kind: String,
    pub occurred_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<ItemActor>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mentions_me: bool,
    /// The channel, project or queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_format: Option<TextFormat>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<ItemContext>,
    /// Older context items left out.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub context_omitted: usize,
    #[serde(default, skip_serializing_if = "Fields::is_empty")]
    pub fields: Fields,
    /// The attachments' names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// The title of the workstream it was matched to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<String>,
    /// You replied in its subject after it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub answered: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemActor {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_bot: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    pub text: String,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// `te` as the model sees it, under `r#ref`.
pub fn view(te: &TriageEvent, r#ref: &str) -> TriageItem {
    let e = &te.event;
    let skip = e.context.len().saturating_sub(CONTEXT_KEPT);
    TriageItem {
        r#ref: r#ref.to_owned(),
        kind: e.kind.as_str().to_owned(),
        occurred_at: e.occurred_at,
        actor: e.actor.as_ref().map(|a| ItemActor {
            name: a.name.clone(),
            display_name: a.display_name.clone(),
            is_bot: a.is_bot,
        }),
        mentions_me: e.mentions_me,
        location: e.location.as_ref().map(|l| l.label.clone()),
        subject_title: e.subject_title.clone(),
        title: e.title.clone(),
        text: e.text.as_ref().map(|t| t.as_str().to_owned()),
        text_format: e.text_format,
        truncated: e.truncated,
        context: e
            .context
            .iter()
            .skip(skip)
            .map(|c| ItemContext {
                actor: c.actor.as_ref().map(|a| a.name.clone()),
                text: c.text.as_str().to_owned(),
            })
            .collect(),
        context_omitted: skip,
        fields: e.fields.clone(),
        attachments: e.attachments.iter().map(|a| a.name.clone()).collect(),
        workstream: te.workstream.clone(),
        answered: te.answered,
    }
}
