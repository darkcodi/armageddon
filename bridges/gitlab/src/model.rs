//! GitLab's JSON, as far as the bridge reads it. Fields GitLab may leave out are optional.

use serde::Deserialize;

/// A user as GitLab embeds one in another object.
#[derive(Clone, Debug, Deserialize)]
pub struct UserRef {
    pub id: u64,
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct References {
    #[serde(default)]
    pub full: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MergeRequest {
    pub iid: u64,
    pub project_id: u64,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
    #[serde(default)]
    pub merge_user: Option<UserRef>,
    #[serde(default)]
    pub merged_by: Option<UserRef>,
    #[serde(default)]
    pub closed_by: Option<UserRef>,
    pub author: UserRef,
    #[serde(default)]
    pub reviewers: Vec<UserRef>,
    pub source_branch: String,
    pub target_branch: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub sha: Option<String>,
    pub web_url: String,
    #[serde(default)]
    pub references: References,
    /// Only in the answer for one MR.
    #[serde(default)]
    pub head_pipeline: Option<HeadPipeline>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HeadPipeline {
    pub id: u64,
    pub status: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Approvals {
    #[serde(default)]
    pub approved_by: Vec<Approval>,
    #[serde(default)]
    pub approvals_required: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Approval {
    pub user: UserRef,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Discussion {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub notes: Vec<Note>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Note {
    pub id: u64,
    #[serde(default)]
    pub body: String,
    pub author: UserRef,
    pub created_at: String,
    #[serde(default)]
    pub system: bool,
    #[serde(default)]
    pub resolvable: bool,
    #[serde(default)]
    pub resolved: bool,
    #[serde(default)]
    pub position: Option<Position>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Position {
    #[serde(default)]
    pub new_path: Option<String>,
    #[serde(default)]
    pub old_path: Option<String>,
    #[serde(default)]
    pub new_line: Option<u64>,
    #[serde(default)]
    pub old_line: Option<u64>,
}

/// One version of an MR's diff: GitLab makes one for each push.
#[derive(Clone, Debug, Deserialize)]
pub struct Version {
    pub id: u64,
    pub head_commit_sha: String,
    pub created_at: String,
}

/// One version with its diff: a head, a base and the files, read together.
#[derive(Clone, Debug, Deserialize)]
pub struct VersionDetail {
    pub head_commit_sha: String,
    pub base_commit_sha: String,
    pub start_commit_sha: String,
    #[serde(default)]
    pub diffs: Vec<FileDiff>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct FileDiff {
    pub old_path: String,
    pub new_path: String,
    #[serde(default)]
    pub diff: String,
    #[serde(default)]
    pub new_file: bool,
    #[serde(default)]
    pub renamed_file: bool,
    #[serde(default)]
    pub deleted_file: bool,
}

/// A pipeline as GitLab lists it.
#[derive(Clone, Debug, Deserialize)]
pub struct PipelineSummary {
    pub id: u64,
    pub status: String,
    #[serde(default)]
    pub created_at: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Pipeline {
    pub id: u64,
    pub sha: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub status: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    pub web_url: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Job {
    pub name: String,
}
