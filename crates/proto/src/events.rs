//! Events (SPEC §10): the envelope, and the well-known `fields` of SPEC §15.1.

use std::borrow::Cow;
use std::collections::BTreeMap;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value, json};

use crate::error::Problem;
use crate::ids::{EventId, Link, Name, OpaqueId, Ref, RequestId, ScanId, ScopeId};
use crate::limits::{
    InvalidValue, MAX_ATTACHMENTS, MAX_CONTEXT_ITEMS, MAX_FIELD_LIST_ITEMS, MAX_FIELDS, MAX_REFS,
};
use crate::payloads::{Side, TextFormat};
use crate::serde_util::{allow_null, is_default, or_default};
use crate::text::{Bounded, ContextText, FieldString, Raw, Text};
use crate::time::Timestamp;
use crate::vocab::EventKind;

/// One happening in an outside system (SPEC §10.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    /// Stable, and derived from the source's own data (SPEC §6.2).
    pub id: EventId,
    pub kind: EventKind,
    /// When it happened, by the source's clock.
    pub occurred_at: Timestamp,
    /// When the bridge saw it; the time of receipt when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Timestamp>,
    /// The declared scope it was found through. Required unless `request_id` is set or the event
    /// is a tombstone (SPEC §10.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeId>,
    /// The item this event belongs to: the thread root, the issue, the MR, the alert.
    pub subject: Ref,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_title: Option<String>,
    /// A one-line summary, where the text alone doesn't say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The content as the source has it, at most 64 KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_format: Option<TextFormat>,
    /// Who did it; absent for system happenings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub mentions_me: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    /// A link to this happening itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
    /// Up to 20 preceding items needed to understand this one, oldest first.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub context: Bounded<ContextItem, MAX_CONTEXT_ITEMS>,
    /// Up to 50 refs to other things this mentions.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub refs: Bounded<Ref, MAX_REFS>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub fields: Fields,
    /// Up to 20 references to files; no content in v1.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub attachments: Bounded<Attachment, MAX_ATTACHMENTS>,
    /// The scan run that found it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_id: Option<ScanId>,
    /// The request it answers (SPEC §13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    /// When the source says it was last edited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<Timestamp>,
    /// A tombstone: the happening was deleted at the source (SPEC §10.3).
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub deleted: bool,
    /// `text` was cut to fit.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub truncated: bool,
    /// The source's own record, at most 256 KiB. Stored and searchable, never interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Raw>,
}

impl Event {
    /// The rules that span fields, with SPEC's paths. Empty when the event is valid.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if self.scope.is_none() && self.request_id.is_none() && !self.deleted {
            problems.push(Problem::new(
                "scope",
                "scope is required unless request_id is set or the event is deleted (SPEC §10.1)",
            ));
        }
        problems
    }
}

/// Who did something (SPEC §10.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Actor {
    /// The source's user id.
    pub id: OpaqueId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The actor is the bridge's `account`: the user.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub is_me: bool,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub is_bot: bool,
}

/// Where something happened: a channel, project or queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Location {
    pub label: String,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<Ref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
}

/// One item before an event, to understand it by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextItem {
    /// At most 8 KiB.
    pub text: ContextText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<EventId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
}

/// A reference to a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Attachment {
    pub name: String,
    pub url: Link,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// In bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// An event's structured attributes: up to 50 keys, each a string, number, boolean or list of
/// strings (SPEC §10.1, §18). The well-known keys of SPEC §15.1 are read by [`Fields::ticket`]
/// and its siblings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fields(BTreeMap<Name, FieldValue>);

/// One value of [`Fields`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldValue {
    String(FieldString),
    Number(Number),
    Bool(bool),
    List(Bounded<FieldString, MAX_FIELD_LIST_ITEMS>),
}

impl Fields {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&FieldValue> {
        self.0.get(key)
    }

    /// Sets a key, unless that would make more than 50.
    pub fn insert(&mut self, key: Name, value: FieldValue) -> Result<(), InvalidValue> {
        if self.0.len() >= MAX_FIELDS && !self.0.contains_key(&key) {
            return Err(InvalidValue::too_large(
                "fields",
                self.0.len() + 1,
                MAX_FIELDS,
                "keys",
            ));
        }
        self.0.insert(key, value);
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Name, &FieldValue)> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Serialize for Fields {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldsVisitor;

        impl<'de> serde::de::Visitor<'de> for FieldsVisitor {
            type Value = Fields;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of event fields")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                let mut map = BTreeMap::new();
                let mut seen = 0usize;
                while let Some(key) = access.next_key::<Name>()? {
                    seen += 1;
                    if seen > MAX_FIELDS {
                        return Err(serde::de::Error::custom(InvalidValue::too_large(
                            "fields",
                            MAX_FIELDS + 1,
                            MAX_FIELDS,
                            "keys",
                        )));
                    }
                    let value = access.next_value::<FieldValue>()?;
                    map.insert(key, value);
                }
                Ok(Fields(map))
            }
        }

        deserializer.deserialize_map(FieldsVisitor)
    }
}

impl JsonSchema for Fields {
    fn schema_name() -> Cow<'static, str> {
        "Fields".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let value = generator.subschema_for::<FieldValue>();
        crate::serde_util::schema(json!({
            "type": "object",
            "additionalProperties": value,
            "maxProperties": MAX_FIELDS
        }))
    }
}

impl Serialize for FieldValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::String(text) => text.serialize(serializer),
            Self::Number(number) => number.serialize(serializer),
            Self::Bool(flag) => flag.serialize(serializer),
            Self::List(items) => items.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for FieldValue {
    /// Read by hand rather than as an untagged enum, so a string over its limit says
    /// `too_large` instead of "matched no variant".
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        match Value::deserialize(deserializer)? {
            Value::String(text) => FieldString::try_from(text)
                .map(Self::String)
                .map_err(D::Error::custom),
            Value::Number(number) => Ok(Self::Number(number)),
            Value::Bool(flag) => Ok(Self::Bool(flag)),
            list @ Value::Array(_) => crate::error::from_value(list)
                .map(Self::List)
                .map_err(|e| D::Error::custom(e.message)),
            Value::Null | Value::Object(_) => Err(D::Error::custom(
                "a field is a string, a number, a boolean or a list of strings",
            )),
        }
    }
}

impl JsonSchema for FieldValue {
    fn schema_name() -> Cow<'static, str> {
        "FieldValue".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let string = generator.subschema_for::<FieldString>();
        let list = generator.subschema_for::<Bounded<FieldString, MAX_FIELD_LIST_ITEMS>>();
        crate::serde_util::schema(json!({
            "anyOf": [string, {"type": "number"}, {"type": "boolean"}, list]
        }))
    }
}

/// A well-known field holding the wrong type (SPEC §15.1: when a bridge sends one, it must mean
/// what SPEC says).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the field {field} must be {expected}")]
pub struct FieldProblem {
    pub field: &'static str,
    pub expected: &'static str,
}

impl Fields {
    fn string(&self, field: &'static str) -> Result<Option<FieldString>, FieldProblem> {
        match self.get(field) {
            None => Ok(None),
            Some(FieldValue::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(FieldProblem {
                field,
                expected: "a string",
            }),
        }
    }

    fn list(&self, field: &'static str) -> Result<Vec<FieldString>, FieldProblem> {
        match self.get(field) {
            None => Ok(Vec::new()),
            Some(FieldValue::List(items)) => Ok(items.to_vec()),
            Some(_) => Err(FieldProblem {
                field,
                expected: "a list of strings",
            }),
        }
    }

    fn number(&self, field: &'static str) -> Result<Option<Number>, FieldProblem> {
        match self.get(field) {
            None => Ok(None),
            Some(FieldValue::Number(number)) => Ok(Some(number.clone())),
            Some(_) => Err(FieldProblem {
                field,
                expected: "a number",
            }),
        }
    }

    fn count(&self, field: &'static str) -> Result<Option<u64>, FieldProblem> {
        let problem = FieldProblem {
            field,
            expected: "a whole number, 0 or more",
        };
        self.number(field)
            .map_err(|_| problem.clone())?
            .map(|n| n.as_u64().ok_or(problem))
            .transpose()
    }

    fn flag(&self, field: &'static str) -> Result<Option<bool>, FieldProblem> {
        match self.get(field) {
            None => Ok(None),
            Some(FieldValue::Bool(flag)) => Ok(Some(*flag)),
            Some(_) => Err(FieldProblem {
                field,
                expected: "a boolean",
            }),
        }
    }

    fn one_of<T: Copy>(
        &self,
        field: &'static str,
        expected: &'static str,
        values: &[(&str, T)],
    ) -> Result<Option<T>, FieldProblem> {
        let Some(text) = self
            .string(field)
            .map_err(|_| FieldProblem { field, expected })?
        else {
            return Ok(None);
        };
        values
            .iter()
            .find(|(name, _)| *name == text.as_str())
            .map(|(_, value)| Some(*value))
            .ok_or(FieldProblem { field, expected })
    }

    /// The well-known fields of ticket events.
    pub fn ticket(&self) -> Result<TicketFields, FieldProblem> {
        Ok(TicketFields {
            status: self.string("status")?,
            priority: self.string("priority")?,
            issue_type: self.string("issue_type")?,
            assignee: self.string("assignee")?,
            reporter: self.string("reporter")?,
            project: self.string("project")?,
            summary: self.string("summary")?,
            labels: self.list("labels")?,
            due: self.string("due")?,
            previous_assignee: self.string("previous_assignee")?,
            from_status: self.string("from_status")?,
            to_status: self.string("to_status")?,
            changed: self.list("changed")?,
        })
    }

    /// The well-known fields of change events (merge and pull requests).
    pub fn change(&self) -> Result<ChangeFields, FieldProblem> {
        Ok(ChangeFields {
            state: self.one_of(
                "state",
                "opened, merged or closed",
                &[
                    ("opened", ChangeState::Opened),
                    ("merged", ChangeState::Merged),
                    ("closed", ChangeState::Closed),
                ],
            )?,
            draft: self.flag("draft")?,
            source_branch: self.string("source_branch")?,
            target_branch: self.string("target_branch")?,
            head_sha: self.string("head_sha")?,
            author: self.string("author")?,
            reviewers: self.list("reviewers")?,
            approvals: self.count("approvals")?,
            approvals_required: self.count("approvals_required")?,
            path: self.string("path")?,
            line: self.count("line")?,
            side: self.one_of(
                "side",
                "new or old",
                &[("new", Side::New), ("old", Side::Old)],
            )?,
            resolved: self.flag("resolved")?,
            pipeline_status: self.string("pipeline_status")?,
        })
    }

    /// The well-known fields of message events.
    pub fn message(&self) -> Result<MessageFields, FieldProblem> {
        let problem = FieldProblem {
            field: "reactions",
            expected: "a list of name:count, each count a whole number, 1 or more",
        };
        let reactions = self
            .list("reactions")
            .map_err(|_| problem.clone())?
            .iter()
            .map(|entry| Reaction::parse(entry.as_str()).ok_or(problem.clone()))
            .collect::<Result<_, _>>()?;
        Ok(MessageFields { reactions })
    }

    /// The well-known fields of pipeline and deployment events.
    pub fn pipeline(&self) -> Result<PipelineFields, FieldProblem> {
        Ok(PipelineFields {
            status: self.string("status")?,
            r#ref: self.string("ref")?,
            sha: self.string("sha")?,
            failed_jobs: self.list("failed_jobs")?,
            environment: self.string("environment")?,
            version: self.string("version")?,
        })
    }

    /// The well-known fields of alert and query events.
    pub fn operations(&self) -> Result<OperationsFields, FieldProblem> {
        Ok(OperationsFields {
            severity: self.one_of(
                "severity",
                "critical, high, medium, low or info",
                &[
                    ("critical", Severity::Critical),
                    ("high", Severity::High),
                    ("medium", Severity::Medium),
                    ("low", Severity::Low),
                    ("info", Severity::Info),
                ],
            )?,
            alert_name: self.string("alert_name")?,
            count: self.number("count")?,
            value: self.number("value")?,
            threshold: self.number("threshold")?,
            query: self.string("query")?,
        })
    }
}

/// Ticket fields (SPEC §15.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketFields {
    pub status: Option<FieldString>,
    pub priority: Option<FieldString>,
    pub issue_type: Option<FieldString>,
    pub assignee: Option<FieldString>,
    pub reporter: Option<FieldString>,
    pub project: Option<FieldString>,
    pub summary: Option<FieldString>,
    pub labels: Vec<FieldString>,
    /// A date.
    pub due: Option<FieldString>,
    /// `ticket.assigned`.
    pub previous_assignee: Option<FieldString>,
    /// `ticket.transitioned`.
    pub from_status: Option<FieldString>,
    pub to_status: Option<FieldString>,
    /// `ticket.updated`: the names of the fields that changed.
    pub changed: Vec<FieldString>,
}

/// Change fields (SPEC §15.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeFields {
    pub state: Option<ChangeState>,
    pub draft: Option<bool>,
    pub source_branch: Option<FieldString>,
    pub target_branch: Option<FieldString>,
    pub head_sha: Option<FieldString>,
    pub author: Option<FieldString>,
    pub reviewers: Vec<FieldString>,
    pub approvals: Option<u64>,
    pub approvals_required: Option<u64>,
    /// `change.commented`, for inline notes.
    pub path: Option<FieldString>,
    pub line: Option<u64>,
    /// `old` for a removed line: `path` and `line` are those of the old file.
    pub side: Option<Side>,
    pub resolved: Option<bool>,
    /// The head pipeline's status, in the source's own word, as a pipeline's `status` gives it
    /// (GitLab: `success`, `failed`, `running`…).
    pub pipeline_status: Option<FieldString>,
}

/// Message fields (SPEC §15.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageFields {
    /// The reactions on the message, as the source counts them.
    pub reactions: Vec<Reaction>,
}

/// One reaction: `name:count` in `reactions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    /// The name `message.react`'s `emoji` takes: `eyes`.
    pub name: String,
    /// At least 1.
    pub count: u64,
}

impl Reaction {
    /// `name:count`, split at the last colon: the name may hold colons, the count is a whole
    /// number, 1 or more, written without a sign or leading zeros.
    pub fn parse(entry: &str) -> Option<Self> {
        let (name, count) = entry.rsplit_once(':')?;
        let digits = !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit());
        if name.is_empty() || !digits || count.starts_with('0') {
            return None;
        }
        Some(Self {
            name: name.to_owned(),
            count: count.parse().ok()?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeState {
    Opened,
    Merged,
    Closed,
}

/// Pipeline and deployment fields (SPEC §15.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipelineFields {
    pub status: Option<FieldString>,
    /// The branch or tag.
    pub r#ref: Option<FieldString>,
    pub sha: Option<FieldString>,
    pub failed_jobs: Vec<FieldString>,
    pub environment: Option<FieldString>,
    pub version: Option<FieldString>,
}

/// Alert and query fields (SPEC §15.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OperationsFields {
    pub severity: Option<Severity>,
    pub alert_name: Option<FieldString>,
    pub count: Option<Number>,
    pub value: Option<Number>,
    pub threshold: Option<Number>,
    pub query: Option<FieldString>,
}

/// SPEC §15.1's `severity`, most severe first. On the wire as its word: `critical`, `high`…
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    Info,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorCode, from_value};

    fn minimal() -> Value {
        json!({
            "id": "slack:msg:C1:1.2",
            "kind": "message.channel",
            "occurred_at": "2026-12-15T10:00:00Z",
            "scope": "channel:C1",
            "subject": "slack:msg:C1:1.2"
        })
    }

    #[test]
    fn a_minimal_event_reads_and_writes_back_without_defaults() {
        let event: Event = from_value(minimal()).unwrap();
        assert!(event.check().is_empty());
        assert_eq!(serde_json::to_value(&event).unwrap(), minimal());
    }

    #[test]
    fn nulls_mean_absent() {
        let mut value = minimal();
        for key in [
            "observed_at",
            "subject_title",
            "title",
            "text",
            "text_format",
            "actor",
            "mentions_me",
            "location",
            "url",
            "context",
            "refs",
            "fields",
            "attachments",
            "scan_id",
            "request_id",
            "edited_at",
            "deleted",
            "truncated",
            "raw",
        ] {
            value[key] = Value::Null;
        }
        let event: Event = from_value(value).unwrap();
        assert_eq!(event, from_value::<Event>(minimal()).unwrap());
    }

    #[test]
    fn scope_is_required_unless_answering_a_request_or_deleted() {
        let mut value = minimal();
        value["scope"] = Value::Null;
        let event: Event = from_value(value.clone()).unwrap();
        assert_eq!(event.check()[0].path, "scope");
        value["request_id"] = json!("req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q");
        assert!(
            from_value::<Event>(value.clone())
                .unwrap()
                .check()
                .is_empty()
        );
        value["request_id"] = Value::Null;
        value["deleted"] = json!(true);
        assert!(from_value::<Event>(value).unwrap().check().is_empty());
    }

    #[test]
    fn each_limit_is_too_large_alone() {
        let over = |key: &str, value: Value| {
            let mut event = minimal();
            event[key] = value;
            let err = from_value::<Event>(event).unwrap_err();
            assert_eq!(err.code, ErrorCode::TooLarge, "{key}: {err}");
            err.field
        };
        assert_eq!(
            over("text", json!("a".repeat(64 * 1024 + 1))),
            Some("text".into())
        );
        assert_eq!(over("refs", json!(vec!["a:b:c"; 51])), Some("refs".into()));
        assert_eq!(
            over(
                "attachments",
                json!(vec![json!({"name": "a", "url": "u"}); 21])
            ),
            Some("attachments".into())
        );
        assert_eq!(
            over("context", json!(vec![json!({"text": "t"}); 21])),
            Some("context".into())
        );
        assert_eq!(
            over("context", json!([{"text": "a".repeat(8 * 1024 + 1)}])),
            Some("context[0].text".into())
        );
        assert_eq!(
            over("raw", json!("a".repeat(256 * 1024))),
            Some("raw".into())
        );
        let many: serde_json::Map<String, Value> =
            (0..51).map(|i| (format!("k{i}"), json!(1))).collect();
        assert_eq!(over("fields", Value::Object(many)), Some("fields".into()));
        assert_eq!(
            over("fields", json!({"s": "a".repeat(4 * 1024 + 1)})),
            Some("fields.s".into())
        );
        assert_eq!(
            over("fields", json!({"l": vec!["a"; 101]})),
            Some("fields.l".into())
        );
        assert_eq!(
            over("fields", json!({"l": ["a".repeat(4097)]})),
            Some("fields.l".into())
        );
    }

    #[test]
    fn malformed_fields_are_invalid() {
        for (key, value) in [
            ("kind", json!("Message.DM")),
            ("occurred_at", json!("not RFC 3339")),
            ("fields", json!({"o": {"a": 1}})),
            ("fields", json!({"n": null})),
            ("fields", json!({"l": [1]})),
            ("actor", json!({"id": "U1"})),
        ] {
            let mut event = minimal();
            event[key] = value;
            let err = from_value::<Event>(event).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidField, "{key}: {err}");
        }
    }

    #[test]
    fn well_known_fields_read_strictly() {
        let fields: Fields = serde_json::from_value(json!({
            "status": "Done", "labels": ["a", "b"], "from_status": "In Review", "to_status": "Done",
            "state": "merged", "approvals": 2, "draft": false, "line": 118, "side": "old",
            "severity": "high", "value": 0.97, "threshold": 0.9, "count": 3
        }))
        .unwrap();
        let ticket = fields.ticket().unwrap();
        assert_eq!(
            ticket.to_status.as_ref().map(FieldString::as_str),
            Some("Done")
        );
        assert_eq!(ticket.labels.len(), 2);
        let change = fields.change().unwrap();
        assert_eq!(
            (change.state, change.approvals, change.line, change.draft),
            (Some(ChangeState::Merged), Some(2), Some(118), Some(false))
        );
        assert_eq!(change.side, Some(Side::Old));
        assert_eq!(fields.operations().unwrap().severity, Some(Severity::High));

        let wrong: Fields = serde_json::from_value(
            json!({"labels": "a", "state": "draft", "approvals": -1, "severity": "urgent"}),
        )
        .unwrap();
        assert_eq!(wrong.ticket().unwrap_err().field, "labels");
        assert_eq!(wrong.change().unwrap_err().field, "state");
        assert_eq!(wrong.operations().unwrap_err().field, "severity");
        let negative: Fields = serde_json::from_value(json!({"approvals": -1})).unwrap();
        assert_eq!(negative.change().unwrap_err().field, "approvals");
    }

    /// `pipeline_status` is the source's word, a string; `reactions` are `name:count`, split
    /// at the last colon, each count 1 or more.
    #[test]
    fn a_changes_pipeline_and_a_messages_reactions_read_strictly() {
        let fields: Fields = serde_json::from_value(json!({
            "pipeline_status": "success", "reactions": ["rocket:3", "eyes:1", "a:b:12"]
        }))
        .unwrap();
        assert_eq!(
            fields
                .change()
                .unwrap()
                .pipeline_status
                .as_ref()
                .map(FieldString::as_str),
            Some("success")
        );
        let reactions: Vec<(String, u64)> = fields
            .message()
            .unwrap()
            .reactions
            .into_iter()
            .map(|r| (r.name, r.count))
            .collect();
        assert_eq!(
            reactions,
            [("rocket".into(), 3), ("eyes".into(), 1), ("a:b".into(), 12)]
        );
        assert_eq!(Fields::new().message().unwrap(), MessageFields::default());

        let pipeline: Fields = serde_json::from_value(json!({"pipeline_status": 1})).unwrap();
        assert_eq!(pipeline.change().unwrap_err().field, "pipeline_status");
        for wrong in [
            json!("eyes"),
            json!(["eyes"]),
            json!([":3"]),
            json!(["eyes:"]),
            json!(["eyes:0"]),
            json!(["eyes:03"]),
            json!(["eyes:-1"]),
            json!(["eyes:+1"]),
            json!(["eyes:1.5"]),
            json!(["eyes:99999999999999999999"]),
        ] {
            let fields: Fields = serde_json::from_value(json!({"reactions": wrong})).unwrap();
            assert_eq!(fields.message().unwrap_err().field, "reactions", "{wrong}");
        }
    }

    #[test]
    fn fields_insert_stops_at_fifty() {
        let mut fields = Fields::new();
        for i in 0..MAX_FIELDS {
            fields
                .insert(
                    Name::try_from(format!("k{i}")).unwrap(),
                    FieldValue::Bool(true),
                )
                .unwrap();
        }
        assert!(
            fields
                .insert(Name::try_from("k0").unwrap(), FieldValue::Bool(false))
                .is_ok()
        );
        assert!(
            fields
                .insert(Name::try_from("new").unwrap(), FieldValue::Bool(false))
                .unwrap_err()
                .is_too_large()
        );
    }

    #[test]
    fn fields_deserialize_stops_streaming_at_max_fields_plus_one() {
        use std::cell::Cell;
        use std::rc::Rc;

        use serde::de::{self, IntoDeserializer, MapAccess};

        struct CountingMap {
            total: usize,
            keys_pulled: Rc<Cell<usize>>,
            values_pulled: Rc<Cell<usize>>,
        }

        impl<'de> MapAccess<'de> for CountingMap {
            type Error = de::value::Error;

            fn next_key_seed<K: de::DeserializeSeed<'de>>(
                &mut self,
                seed: K,
            ) -> Result<Option<K::Value>, Self::Error> {
                let i = self.keys_pulled.get();
                if i >= self.total {
                    return Ok(None);
                }
                self.keys_pulled.set(i + 1);
                seed.deserialize(format!("k{i}").into_deserializer())
                    .map(Some)
            }

            fn next_value_seed<V: de::DeserializeSeed<'de>>(
                &mut self,
                seed: V,
            ) -> Result<V::Value, Self::Error> {
                let i = self.values_pulled.get();
                self.values_pulled.set(i + 1);
                seed.deserialize(true.into_deserializer())
            }
        }

        struct CountingDe(CountingMap);

        impl<'de> Deserializer<'de> for CountingDe {
            type Error = de::value::Error;

            fn deserialize_any<V: de::Visitor<'de>>(
                self,
                visitor: V,
            ) -> Result<V::Value, Self::Error> {
                visitor.visit_map(self.0)
            }

            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
                bytes byte_buf option unit unit_struct newtype_struct seq tuple
                tuple_struct map struct enum identifier ignored_any
            }
        }

        let keys_pulled = Rc::new(Cell::new(0));
        let values_pulled = Rc::new(Cell::new(0));
        let err = Fields::deserialize(CountingDe(CountingMap {
            total: 10_000,
            keys_pulled: keys_pulled.clone(),
            values_pulled: values_pulled.clone(),
        }))
        .unwrap_err();
        assert!(
            crate::limits::is_too_large_message(&err.to_string()),
            "{err}"
        );
        assert_eq!(keys_pulled.get(), MAX_FIELDS + 1);
        assert_eq!(values_pulled.get(), MAX_FIELDS);
    }
}
