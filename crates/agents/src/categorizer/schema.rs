//! Structured output schema for the Categorizer agent.
//!
//! Zero playbooks appear anywhere in this schema: the Categorizer only routes incoming events
//! into existing workstreams, pending workstream proposals, new workstream proposals, or discards
//! them as noise.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::local_api::workstreams::Priority;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum length of a Categorizer `why` explanation, in characters.
pub const MAX_WHY_CHARS: usize = 200;

/// What the Categorizer decides for one incoming event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CategorizeAction {
    /// Link the event to 1..N existing active workstreams (`workstream_ids`).
    Link,
    /// Attach the event to a pending `WorkstreamProposal` (existing id or in-batch temp key
    /// such as `"new_1"`), or propose a new workstream with title/goal/priority/folders.
    ProposeWorkstream,
    /// Noise, irrelevant, or requires no workstream.
    Discard,
}

/// One event's categorization verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CategorizeVerdict {
    /// The event's ref from the input batch: `"e1"`, `"e2"`, ...
    pub event: String,
    pub action: CategorizeAction,
    /// Existing active workstream ids (`ws_...`); 1..N required for `link`.
    #[serde(default)]
    pub workstream_ids: Vec<String>,
    /// Existing pending `WorkstreamProposalId` (`wsp_...`) or in-batch temp key (`"new_1"`).
    #[serde(default)]
    pub proposal_key: Option<String>,
    #[serde(default)]
    pub proposal_title: Option<String>,
    #[serde(default)]
    pub proposal_goal: Option<String>,
    #[serde(default)]
    #[schemars(schema_with = "priority_schema")]
    pub proposal_priority: Option<Priority>,
    /// Optional absolute local directory paths starting with `/` (never bare repository names or
    /// relative paths); omit or leave empty when no absolute path is known.
    #[serde(default)]
    pub proposal_folders: Vec<String>,
    /// Short plain-English explanation (at most 200 characters).
    pub why: String,
}

/// Schema helper for proto's `Priority` enum (which does not derive `JsonSchema`).
fn priority_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["string", "null"],
        "enum": ["urgent", "high", "normal", "low", null]
    })
}

/// The Categorizer's structured answer for one burst of events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CategorizeAnswer {
    pub verdicts: Vec<CategorizeVerdict>,
}

/// Why a model's [`CategorizeAnswer`] was rejected during validation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnswerError {
    #[error("verdict count {got} doesn't match event count {expected}")]
    WrongCount { expected: usize, got: usize },
    #[error("unknown event ref {0:?}")]
    UnknownEvent(String),
    #[error("duplicate verdict for event {0:?}")]
    DuplicateEvent(String),
    #[error("missing verdict for event {0:?}")]
    MissingEvent(String),
    #[error("event {event}: `link` requires at least one known workstream id")]
    EmptyLink { event: String },
    #[error("event {event}: unknown workstream id {id:?}")]
    UnknownWorkstream { event: String, id: String },
    #[error("event {event}: `propose_workstream` requires `proposal_key`")]
    MissingProposalKey { event: String },
    #[error("event {event}: new proposal {key:?} requires a non-empty `proposal_title`")]
    MissingProposalTitle { event: String, key: String },
    #[error("event {event}: `why` must be 1 to {MAX_WHY_CHARS} characters")]
    BadWhy { event: String },
}

/// Validates a [`CategorizeAnswer`] against the input batch refs, known active workstream ids,
/// and existing pending `WorkstreamProposalId`s.
///
/// Allows both cross-batch attachment (using an existing pending `wsp_...` id) and in-batch
/// grouping (multiple events sharing a new temp key like `"new_1"`, where the first defines
/// `proposal_title` and subsequent events may omit it).
pub fn validate(
    answer: &CategorizeAnswer,
    expected_events: usize,
    known_workstreams: &BTreeSet<String>,
    existing_proposals: &BTreeSet<String>,
) -> Result<(), AnswerError> {
    if answer.verdicts.len() != expected_events {
        return Err(AnswerError::WrongCount {
            expected: expected_events,
            got: answer.verdicts.len(),
        });
    }
    let expected_refs: BTreeSet<String> = (1..=expected_events).map(|i| format!("e{i}")).collect();
    let mut seen = BTreeSet::new();
    // Track in-batch new proposal keys and whether at least one verdict gave a title.
    let mut in_batch_titles: BTreeMap<&str, bool> = BTreeMap::new();

    for v in &answer.verdicts {
        if !expected_refs.contains(&v.event) {
            return Err(AnswerError::UnknownEvent(v.event.clone()));
        }
        if !seen.insert(v.event.clone()) {
            return Err(AnswerError::DuplicateEvent(v.event.clone()));
        }
        let why_len = v.why.trim().chars().count();
        if why_len == 0 || v.why.chars().count() > MAX_WHY_CHARS {
            return Err(AnswerError::BadWhy {
                event: v.event.clone(),
            });
        }
        match v.action {
            CategorizeAction::Link => {
                if v.workstream_ids.is_empty() {
                    return Err(AnswerError::EmptyLink {
                        event: v.event.clone(),
                    });
                }
                for id in &v.workstream_ids {
                    if !known_workstreams.contains(id) {
                        return Err(AnswerError::UnknownWorkstream {
                            event: v.event.clone(),
                            id: id.clone(),
                        });
                    }
                }
            }
            CategorizeAction::ProposeWorkstream => {
                let Some(key) = v
                    .proposal_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                else {
                    return Err(AnswerError::MissingProposalKey {
                        event: v.event.clone(),
                    });
                };
                if !existing_proposals.contains(key) {
                    let has_title = v
                        .proposal_title
                        .as_deref()
                        .is_some_and(|t| !t.trim().is_empty());
                    let entry = in_batch_titles.entry(key).or_insert(false);
                    *entry |= has_title;
                }
            }
            CategorizeAction::Discard => {}
        }
    }

    for r in &expected_refs {
        if !seen.contains(r) {
            return Err(AnswerError::MissingEvent(r.clone()));
        }
    }

    for (key, has_title) in in_batch_titles {
        if !has_title {
            return Err(AnswerError::MissingProposalTitle {
                event: key.to_owned(),
                key: key.to_owned(),
            });
        }
    }

    Ok(())
}
