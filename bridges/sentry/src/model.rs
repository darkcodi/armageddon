//! Sentry's JSON, as far as the bridge reads it. Fields Sentry may leave out are optional.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::client::User;

#[derive(Clone, Debug, Deserialize)]
pub struct ProjectRef {
    pub id: String,
    pub slug: String,
}

/// An issue as the issue list gives it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub id: String,
    pub short_id: String,
    pub title: String,
    #[serde(default)]
    pub culprit: Option<String>,
    pub permalink: String,
    #[serde(default)]
    pub level: Option<String>,
    pub status: String,
    #[serde(default)]
    pub substatus: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    /// Sentry sends it as a text.
    #[serde(default, deserialize_with = "count")]
    pub count: Option<u64>,
    #[serde(default, deserialize_with = "count")]
    pub user_count: Option<u64>,
    #[serde(default)]
    pub first_seen: Option<String>,
    #[serde(default)]
    pub last_seen: Option<String>,
    pub project: ProjectRef,
    #[serde(default)]
    pub assigned_to: Option<Assignee>,
    #[serde(default)]
    pub is_unhandled: Option<bool>,
    #[serde(default)]
    pub num_comments: Option<u64>,
    /// Only in the answer for one issue.
    #[serde(default)]
    pub first_release: Option<Release>,
    #[serde(default)]
    pub last_release: Option<Release>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub version: String,
}

/// Who an issue is assigned to: a user or a team.
#[derive(Clone, Debug, Deserialize)]
pub struct Assignee {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// One change to an issue: a comment, a status or assignee change, a regression.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default, rename = "sentry_app")]
    pub sentry_app: Option<App>,
    #[serde(default)]
    pub data: Value,
    pub date_created: String,
}

impl Activity {
    pub fn text(&self, key: &str) -> Option<&str> {
        self.data
            .get(key)?
            .as_str()
            .filter(|t| !t.trim().is_empty())
    }
}

/// An integration that acts on issues.
#[derive(Clone, Debug, Deserialize)]
pub struct App {
    pub slug: String,
    #[serde(default)]
    pub name: String,
}

/// One event of an issue: what happened, with its exception and stack trace.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueEvent {
    #[serde(default, rename = "eventID")]
    pub event_id: Option<String>,
    #[serde(default)]
    pub date_created: Option<String>,
    #[serde(default)]
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub tags: Vec<Tag>,
}

impl IssueEvent {
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.key == key)
            .map(|t| t.value.as_str())
    }
}

/// A part of an event: an exception, a message, breadcrumbs, a request and more.
#[derive(Clone, Debug, Deserialize)]
pub struct Entry {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Tag {
    pub key: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Activities {
    #[serde(default)]
    pub activity: Vec<Activity>,
}

fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Count {
        Number(u64),
        Text(String),
    }
    Ok(match Option::<Count>::deserialize(deserializer)? {
        Some(Count::Number(n)) => Some(n),
        Some(Count::Text(text)) => text.trim().parse().ok(),
        None => None,
    })
}
