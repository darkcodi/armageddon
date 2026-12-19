//! What the model sees of an event, its enabled playbooks, and its related open work (§6).
//!
//! Left out: raw bridge metadata (`raw`), links, internal scan/request ids, and any `armb_*`
//! bridge tokens (masked everywhere). Of the context, only the last [`CONTEXT_KEPT`] items.

use armageddon_proto::ids::BridgeId;
use armageddon_proto::local_api::ids::{PlaybookId, ProposalId, SessionId, WorkstreamId};
use armageddon_proto::{Fields, TextFormat, Timestamp};
use serde::{Deserialize, Serialize};

use super::TriageEvent;
use crate::prompt::{mask_fields, mask_tokens};

/// How many context items, the latest, the model sees.
pub const CONTEXT_KEPT: usize = 5;

/// One enabled plain-English playbook shown to Stage-1 triage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriagePlaybook {
    pub id: PlaybookId,
    pub name: String,
    pub when: String,
}

/// An open workstream related to an event, shown to triage and Stage-2 runs (§6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenWorkstream {
    pub id: WorkstreamId,
    pub title: String,
    pub state: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_note: Option<String>,
}

/// An in-progress or recently open agent run related to an event (§6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenRun {
    pub id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamId>,
    pub state: String,
    pub started_at: Timestamp,
}

/// A pending proposal related to an event (§6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenProposal {
    pub id: ProposalId,
    pub bridge: BridgeId,
    pub kind: String,
    pub state: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamId>,
}

/// Open workstreams, runs, and proposals visible to triage and Stage-2 runs (§6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenWork {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workstreams: Vec<OpenWorkstream>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<OpenRun>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<OpenProposal>,
}

impl OpenWork {
    pub fn is_empty(&self) -> bool {
        self.workstreams.is_empty() && self.runs.is_empty() && self.proposals.is_empty()
    }
}

/// The data block of a triage call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageData {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub playbooks: Vec<TriagePlaybook>,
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
    /// Related open workstreams, in-flight runs, and pending proposals.
    #[serde(default, skip_serializing_if = "OpenWork::is_empty")]
    pub open_work: OpenWork,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemActor {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_bot: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_me: bool,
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

pub(crate) fn mask_playbook(pb: &TriagePlaybook) -> TriagePlaybook {
    TriagePlaybook {
        id: pb.id.clone(),
        name: mask_tokens(&pb.name).into_owned(),
        when: mask_tokens(&pb.when).into_owned(),
    }
}

pub(crate) fn mask_open_work(ow: &OpenWork) -> OpenWork {
    let mask = |s: &str| mask_tokens(s).into_owned();
    OpenWork {
        workstreams: ow
            .workstreams
            .iter()
            .map(|w| OpenWorkstream {
                id: w.id.clone(),
                title: mask(&w.title),
                state: mask(&w.state),
                goal: mask(&w.goal),
                latest_note: w.latest_note.as_deref().map(mask),
            })
            .collect(),
        runs: ow
            .runs
            .iter()
            .map(|r| OpenRun {
                id: r.id.clone(),
                playbook: r.playbook.as_deref().map(mask),
                workstream: r.workstream.clone(),
                state: mask(&r.state),
                started_at: r.started_at,
            })
            .collect(),
        proposals: ow
            .proposals
            .iter()
            .map(|p| OpenProposal {
                id: p.id.clone(),
                bridge: p.bridge.clone(),
                kind: mask(&p.kind),
                state: mask(&p.state),
                summary: mask(&p.summary),
                workstream: p.workstream.clone(),
            })
            .collect(),
    }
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
            is_me: a.is_me,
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
        open_work: mask_open_work(&te.open_work),
    }
}
