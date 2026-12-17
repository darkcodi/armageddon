//! Local repositories the person connected for automatic reviews.
//! Both calls need Decide. Local directories must stay out of prompts, bridge
//! requests and diagnostics. A project ref is an identifier, never a path.
//!
//! Read the bridge between matching project snapshots. Connecting requires a
//! fresh declaration on that bridge and a local repository checked by the
//! daemon. Disconnect names the exact mapping and works even while disabled.
//! Changes advance the shared revision in the same transaction. A new source
//! never inherits a previous registration's mappings.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::local_api::autonomy::AutonomyRevision;
use crate::text::is_escaped;
use crate::{BridgeId, Ref};

use crate::local_api::ReviewMappingId;

/// A complete per-bridge snapshot stays under the local line limit.
pub const MAX_REVIEW_PROJECTS: usize = 256;

/// A directory chosen in Settings. Checking the spelling cannot establish
/// repository identity. The daemon must also check the directory on disk.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ReviewDirectory(String);

impl ReviewDirectory {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ReviewDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReviewDirectory(…)")
    }
}

impl TryFrom<String> for ReviewDirectory {
    type Error = &'static str;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        if path.len() > 4096
            || path.chars().any(|c| c.is_control() || is_escaped(c))
            || !path
                .strip_prefix('/')
                .is_some_and(|p| p.split('/').all(component))
        {
            return Err("choose an absolute local directory");
        }
        Ok(Self(path))
    }
}

fn component(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
}

/// A GitLab project can use a bridge-specific system name (SPEC §6.1).
pub fn is_review_project(project: &Ref) -> bool {
    project.ref_type() == "project"
        && project.key().split('/').all(component)
        && !project.key().contains(['!', ':', '\\'])
        && !project.key().chars().any(is_escaped)
}

/// Match the whole project and a positive decimal MR number. An event ID
/// can be a note. Only its MR subject identifies the project to review.
pub fn contains_merge_request(project: &Ref, subject: &Ref) -> bool {
    is_review_project(project)
        && subject.ref_type() == "mr"
        && project.system() == subject.system()
        && subject.key().split_once('!').is_some_and(|(name, iid)| {
            name == project.key()
                && !iid.is_empty()
                && !iid.starts_with('0')
                && iid.bytes().all(|b| b.is_ascii_digit())
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetReviewProjects {
    pub bridge: BridgeId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewProjects {
    pub bridge: BridgeId,
    pub revision: AutonomyRevision,
    /// All connections on this bridge, ordered by the exact project ref.
    pub projects: Vec<ReviewProject>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewProject {
    pub id: ReviewMappingId,
    pub project: Ref,
    pub directory: ReviewDirectory,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReviewProject {
    pub bridge: BridgeId,
    pub revision: AutonomyRevision,
    pub change: ReviewProjectChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ReviewProjectChange {
    /// Refuse to replace an existing connection.
    Connect {
        project: Ref,
        directory: ReviewDirectory,
    },
    Disconnect {
        project: Ref,
        id: ReviewMappingId,
    },
}

impl ApplyReviewProject {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let project = match &self.change {
            ReviewProjectChange::Connect { project, .. }
            | ReviewProjectChange::Disconnect { project, .. } => project,
        };
        if !is_review_project(project) {
            return Err(vec![Problem::new(
                "change.project",
                "expected a project ref",
            )]);
        }
        Ok(())
    }
}
