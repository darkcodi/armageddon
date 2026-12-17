//! Projects enabled for local Coder work, independent of automatic review.
//! Both methods require Decide. A selection permits preparing an isolated
//! local fix for a failed pipeline on this account's own merge request.
//! It grants no permission to push a branch or open a merge request.
//!
//! The writer must match the current registration, watched project, confirmed
//! account and on-disk repository. Disconnect by original selection ID even
//! with the account or directory unavailable. Keep paths local to Settings.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::review::{ReviewDirectory, is_review_project};
use crate::error::Problem;
use crate::ids::ascii_grammar;
use crate::local_api::CoderMappingId;
use crate::macros::checked_string;
use crate::text::is_escaped;
use crate::{BridgeId, OpaqueId, Ref};

pub const MAX_CODER_PROJECTS: usize = 256;

checked_string! {
    /// A snapshot specific to this registration, account and set of local
    /// fix selections. Changes invalidate earlier revisions, even on re-add.
    pub struct CoderRevision;
    check = |value| {
        fn allowed(b: u8) -> bool { b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') }
        ascii_grammar(value, "coder revision", allowed, allowed, 128)
    };
    schema = {"type":"string","pattern":"^[A-Za-z0-9_-]{1,128}$"};
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetCoderProjects {
    pub bridge: BridgeId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoderProjects {
    pub bridge: BridgeId,
    pub revision: CoderRevision,
    /// The complete set, ordered by project ref, including inactive selections.
    pub projects: Vec<CoderProject>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoderProject {
    pub id: CoderMappingId,
    pub project: Ref,
    pub account: OpaqueId,
    pub directory: ReviewDirectory,
    /// Why a kept selection can no longer prepare fixes. Latched: only
    /// Disable clears it, even if the original state returns.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub problem: Option<CoderProblem>,
}

/// Live availability (a disabled bridge, no current declaration) comes
/// from the bridges list. These reasons are permanent for a selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoderProblem {
    RegistrationChanged,
    AccountChanged,
    MissingScope,
    MissingDeclaration,
}

// An explicit null must never clear a problem.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyCoderProject {
    pub bridge: BridgeId,
    pub revision: CoderRevision,
    pub change: CoderProjectChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CoderProjectChange {
    EnableLocalFixes {
        project: Ref,
        account: OpaqueId,
        directory: ReviewDirectory,
    },
    DisableLocalFixes {
        project: Ref,
        id: CoderMappingId,
    },
}

fn named(account: &OpaqueId) -> bool {
    let name = account.as_str();
    !name.trim().is_empty() && name.trim() == name && !name.chars().any(is_escaped)
}

impl CoderProjects {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut ids = BTreeSet::new();
        if self.projects.len() > MAX_CODER_PROJECTS
            || !self.projects.is_sorted_by(|a, b| a.project < b.project)
            || !self
                .projects
                .iter()
                .all(|p| is_review_project(&p.project) && named(&p.account) && ids.insert(&p.id))
        {
            return Err(vec![Problem::new(
                "projects",
                "invalid local fix selections",
            )]);
        }
        Ok(())
    }
}

impl GetCoderProjects {
    pub fn check_result(&self, result: &CoderProjects) -> Result<(), Vec<Problem>> {
        if result.bridge != self.bridge {
            return Err(vec![Problem::new("bridge", "unexpected bridge")]);
        }
        result.check()
    }
}

impl ApplyCoderProject {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let project = match &self.change {
            CoderProjectChange::EnableLocalFixes {
                project, account, ..
            } => {
                if !named(account) {
                    return Err(vec![Problem::new(
                        "change.account",
                        "expected a confirmed account",
                    )]);
                }
                project
            }
            CoderProjectChange::DisableLocalFixes { project, .. } => project,
        };
        if !is_review_project(project) {
            return Err(vec![Problem::new(
                "change.project",
                "expected a project ref",
            )]);
        }
        Ok(())
    }

    /// Compare both snapshots. On an uncertain result, reload before another change.
    pub fn check_result(
        &self,
        before: &CoderProjects,
        after: &CoderProjects,
    ) -> Result<(), Vec<Problem>> {
        self.check()?;
        let get = GetCoderProjects {
            bridge: self.bridge.clone(),
        };
        get.check_result(before)?;
        get.check_result(after)?;
        if before.revision != self.revision || after.revision == self.revision {
            return Err(vec![Problem::new("revision", "expected a fresh snapshot")]);
        }
        let valid = match &self.change {
            CoderProjectChange::EnableLocalFixes {
                project,
                account,
                directory,
            } => added(before, after, project).is_some_and(|row| {
                &row.account == account && &row.directory == directory && row.problem.is_none()
            }),
            CoderProjectChange::DisableLocalFixes { project, id } => {
                added(after, before, project).is_some_and(|row| &row.id == id)
            }
        };
        if !valid {
            return Err(vec![Problem::new(
                "projects",
                "unexpected local fix selections",
            )]);
        }
        Ok(())
    }
}

/// Both lists are bounded and strictly ordered. All other entries must be identical.
fn added<'a>(
    small: &CoderProjects,
    large: &'a CoderProjects,
    project: &Ref,
) -> Option<&'a CoderProject> {
    let other = large.projects.iter().filter(|row| &row.project != project);
    if !other.eq(&small.projects) {
        return None;
    }
    large.projects.iter().find(|row| &row.project == project)
}
