//! What the model sees of an event: everything a person would read to triage it, and
//! nothing the source keeps for itself.
//!
//! Left out: whether you answered it (rule 3 settles every event you answered, so none in
//! a call is), ids, links, the scope, refs, scan and request ids, and `raw`, which SPEC §10.1
//! says is "never interpreted" (sending it to a model would interpret it, at up to 256 KiB a
//! call). Of the context, only the last [`CONTEXT_KEPT`] items.

use armageddon_proto::{Fields, TextFormat, Timestamp};
use serde::{Deserialize, Serialize};

use super::TriageEvent;
use crate::prompt::{mask_fields, mask_tokens};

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

/// `te` as the model sees it, under `r#ref`, with every `armb_*` bridge token masked.
pub fn view(te: &TriageEvent, r#ref: &str) -> TriageItem {
    let e = &te.event;
    let skip = e.context.len().saturating_sub(CONTEXT_KEPT);
    let mask = |s: &str| mask_tokens(s).into_owned();
    TriageItem {
        r#ref: r#ref.to_owned(),
        kind: mask(e.kind.as_str()),
        occurred_at: e.occurred_at,
        actor: e.actor.as_ref().map(|a| ItemActor {
            name: mask(&a.name),
            display_name: a.display_name.as_deref().map(mask),
            is_bot: a.is_bot,
        }),
        mentions_me: e.mentions_me,
        location: e.location.as_ref().map(|l| mask(&l.label)),
        subject_title: e.subject_title.as_deref().map(mask),
        title: e.title.as_deref().map(mask),
        text: e.text.as_ref().map(|t| mask(t.as_str())),
        text_format: e.text_format,
        truncated: e.truncated,
        context: e
            .context
            .iter()
            .skip(skip)
            .map(|c| ItemContext {
                actor: c.actor.as_ref().map(|a| mask(&a.name)),
                text: mask(c.text.as_str()),
            })
            .collect(),
        context_omitted: skip,
        fields: mask_fields(&e.fields),
        attachments: e.attachments.iter().map(|a| mask(&a.name)).collect(),
        workstream: te.workstream.as_deref().map(mask),
    }
}
