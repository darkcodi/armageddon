//! Jira's JSON, as far as the bridge reads it. Fields Jira may leave out are optional.

use armageddon_proto::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use crate::settings;

/// Jira's times, such as `2026-12-15T10:00:00.000+0000`, in UTC. RFC 3339 needs a colon in
/// the offset.
pub fn time(text: &str) -> Option<Timestamp> {
    let bytes = text.as_bytes();
    let offset = bytes.len().checked_sub(5).and_then(|at| bytes.get(at..))?;
    let jira_offset = matches!(offset.first(), Some(b'+' | b'-'))
        && offset
            .get(1..)
            .is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let parsed = if jira_offset {
        let cut = text.len() - 2;
        let (head, minutes) = (text.get(..cut)?, text.get(cut..)?);
        Timestamp::parse(&format!("{head}:{minutes}")).ok()?
    } else {
        Timestamp::parse(text).ok()?
    };
    Some(Timestamp::from(parsed.as_jiff()))
}

/// An issue key, such as `PAY-42`: it goes into API paths and refs.
pub fn is_issue_key(key: &str) -> bool {
    key.rsplit_once('-').is_some_and(|(project, number)| {
        settings::is_project_key(project)
            && !number.is_empty()
            && number.len() <= 18
            && number.bytes().all(|b| b.is_ascii_digit())
            && !number.starts_with('0')
    })
}

/// A user as Jira embeds one in another object.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRef {
    pub account_id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub account_type: Option<String>,
}

/// A status, a priority or an issue type: only its name is read.
#[derive(Clone, Debug, Deserialize)]
pub struct Named {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ProjectRef {
    pub key: String,
}

/// A project, as `GET /project/{key}` gives it.
#[derive(Clone, Debug, Deserialize)]
pub struct Project {
    #[serde(default)]
    pub archived: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ParentRef {
    pub key: String,
}

/// One page of `GET /search/jql`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchPage {
    #[serde(default)]
    pub issues: Vec<Issue>,
    #[serde(default)]
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub is_last: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Issue {
    pub key: String,
    pub fields: IssueFields,
}

#[derive(Clone, Debug, Deserialize)]
pub struct IssueFields {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub status: Option<Named>,
    #[serde(default)]
    pub priority: Option<Named>,
    #[serde(default)]
    pub issuetype: Option<Named>,
    #[serde(default)]
    pub assignee: Option<UserRef>,
    #[serde(default)]
    pub reporter: Option<UserRef>,
    #[serde(default)]
    pub creator: Option<UserRef>,
    #[serde(default)]
    pub project: Option<ProjectRef>,
    #[serde(default)]
    pub parent: Option<ParentRef>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub duedate: Option<String>,
    pub created: String,
    #[serde(default)]
    pub updated: Option<String>,
    /// A document in Atlassian Document Format.
    #[serde(default)]
    pub description: Option<Value>,
}

/// One page of an issue's changelog, oldest first.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogPage {
    #[serde(default)]
    pub start_at: u64,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub values: Vec<History>,
}

/// One edit of an issue: the fields that one person changed at once.
#[derive(Clone, Debug, Deserialize)]
pub struct History {
    pub id: String,
    #[serde(default)]
    pub author: Option<UserRef>,
    pub created: String,
    #[serde(default)]
    pub items: Vec<ChangeItem>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeItem {
    pub field: String,
    #[serde(default)]
    pub field_id: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub from_string: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub to_string: Option<String>,
}

/// One page of an issue's comments, in the order the bridge asked for.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentPage {
    #[serde(default)]
    pub start_at: u64,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub comments: Vec<Comment>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Comment {
    pub id: String,
    #[serde(default)]
    pub author: Option<UserRef>,
    /// A document in Atlassian Document Format.
    #[serde(default)]
    pub body: Option<Value>,
    pub created: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TransitionsPage {
    #[serde(default)]
    pub transitions: Vec<Transition>,
}

/// A move the person may make on an issue now.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transition {
    pub id: String,
    pub name: String,
    pub to: Named,
    #[serde(default)]
    pub has_screen: bool,
    /// The fields on the move's screen, by id.
    #[serde(default)]
    pub fields: serde_json::Map<String, Value>,
}
