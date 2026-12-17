//! The payloads of the standard action kinds (SPEC §15.2).
//!
//! An action keeps its payload as the JSON it came as ([`crate::actions::ActionRequest`]), since
//! that is what was approved and what is hashed. These types read it, and build it.

use std::num::NonZeroU32;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::error::{ErrorCode, ItemError, from_value};
use crate::ids::{BranchName, Name, Ref, RepoPath};
use crate::serde_util::{is_default, or_default};
use crate::text::ActionText;
use crate::vocab::StandardActionKind;

/// How a text is written (SPEC §10.1, §15.2). Plain when absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextFormat {
    #[default]
    Plain,
    Markdown,
}

/// `message.reply`: a reply in the thread of `in`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageReply {
    /// The message replied to.
    pub r#in: Ref,
    pub text: ActionText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_format: Option<TextFormat>,
    /// Also post the reply to the channel.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub broadcast: bool,
}

/// `message.send`: a new message to a channel or a user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageSend {
    pub to: Ref,
    pub text: ActionText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_format: Option<TextFormat>,
}

/// `message.react`: an emoji reaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageReact {
    pub on: Ref,
    /// The emoji's name in the source, e.g. `eyes`.
    pub emoji: String,
}

/// `ticket.comment`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TicketComment {
    pub ticket: Ref,
    pub text: ActionText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_format: Option<TextFormat>,
}

/// `ticket.transition`: a move to another status, with an optional comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TicketTransition {
    pub ticket: Ref,
    pub to_status: Name,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<ActionText>,
}

/// `ticket.assign`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TicketAssign {
    pub ticket: Ref,
    pub assignee: Assignee,
}

/// Who a ticket is assigned to: a user's ref, or `"me"`, the bridge's account.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Assignee {
    Me,
    User(Ref),
}

impl Serialize for Assignee {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Me => serializer.serialize_str("me"),
            Self::User(user) => user.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Assignee {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "me" {
            return Ok(Self::Me);
        }
        Ref::try_from(text)
            .map(Self::User)
            .map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Assignee {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Assignee".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let user = generator.subschema_for::<Ref>();
        crate::serde_util::schema(serde_json::json!({"anyOf": [{"const": "me"}, user]}))
    }
}

/// `change.comment`: a comment on an MR or PR, as a reply or on a line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeComment {
    pub change: Ref,
    pub text: ActionText,
    /// The note this answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<Ref>,
    /// The line it is on, for an inline comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Position>,
}

/// A line of a diff.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Position {
    pub path: RepoPath,
    pub line: NonZeroU32,
    pub side: Side,
}

/// Which side of a diff a line is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    New,
    Old,
}

/// `change.approve`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeApprove {
    pub change: Ref,
}

/// `change.open`: a new MR or PR from a branch that is already pushed. The receipt's `ref` is
/// the new MR or PR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeOpen {
    /// The project or repository, e.g. `gitlab:project:pay/api`.
    pub project: Ref,
    pub source_branch: BranchName,
    pub target_branch: BranchName,
    pub title: ActionText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<ActionText>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub draft: bool,
}

/// `test.echo`: does nothing outside. Its receipt is `{ "external_id": "echo-<n>" }`, where `n`
/// is how many times this key was executed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TestEcho {
    pub text: ActionText,
}

/// The payload of a standard action kind, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StandardPayload {
    MessageReply(MessageReply),
    MessageSend(MessageSend),
    MessageReact(MessageReact),
    TicketComment(TicketComment),
    TicketTransition(TicketTransition),
    TicketAssign(TicketAssign),
    ChangeComment(ChangeComment),
    ChangeApprove(ChangeApprove),
    ChangeOpen(ChangeOpen),
    TestEcho(TestEcho),
}

impl StandardPayload {
    pub fn kind(&self) -> StandardActionKind {
        match self {
            Self::MessageReply(_) => StandardActionKind::MessageReply,
            Self::MessageSend(_) => StandardActionKind::MessageSend,
            Self::MessageReact(_) => StandardActionKind::MessageReact,
            Self::TicketComment(_) => StandardActionKind::TicketComment,
            Self::TicketTransition(_) => StandardActionKind::TicketTransition,
            Self::TicketAssign(_) => StandardActionKind::TicketAssign,
            Self::ChangeComment(_) => StandardActionKind::ChangeComment,
            Self::ChangeApprove(_) => StandardActionKind::ChangeApprove,
            Self::ChangeOpen(_) => StandardActionKind::ChangeOpen,
            Self::TestEcho(_) => StandardActionKind::TestEcho,
        }
    }

    /// Reads `payload` as `kind`'s. A problem is `invalid_payload`, or `too_large` past a limit,
    /// with the path below `payload`.
    pub fn parse(kind: StandardActionKind, payload: &Value) -> Result<Self, ItemError> {
        fn read<T: serde::de::DeserializeOwned>(payload: &Value) -> Result<T, ItemError> {
            from_value(payload.clone()).map_err(|mut e| {
                if e.code == ErrorCode::InvalidField {
                    e.code = ErrorCode::InvalidPayload;
                }
                e.field = Some(match e.field {
                    Some(field) => format!("payload.{field}"),
                    None => "payload".to_owned(),
                });
                e
            })
        }
        Ok(match kind {
            StandardActionKind::MessageReply => Self::MessageReply(read(payload)?),
            StandardActionKind::MessageSend => Self::MessageSend(read(payload)?),
            StandardActionKind::MessageReact => Self::MessageReact(read(payload)?),
            StandardActionKind::TicketComment => Self::TicketComment(read(payload)?),
            StandardActionKind::TicketTransition => Self::TicketTransition(read(payload)?),
            StandardActionKind::TicketAssign => Self::TicketAssign(read(payload)?),
            StandardActionKind::ChangeComment => Self::ChangeComment(read(payload)?),
            StandardActionKind::ChangeApprove => Self::ChangeApprove(read(payload)?),
            StandardActionKind::ChangeOpen => Self::ChangeOpen(read(payload)?),
            StandardActionKind::TestEcho => Self::TestEcho(read(payload)?),
        })
    }

    /// The payload as JSON, as it is sent and hashed.
    pub fn to_value(&self) -> Result<Value, serde_json::Error> {
        match self {
            Self::MessageReply(p) => serde_json::to_value(p),
            Self::MessageSend(p) => serde_json::to_value(p),
            Self::MessageReact(p) => serde_json::to_value(p),
            Self::TicketComment(p) => serde_json::to_value(p),
            Self::TicketTransition(p) => serde_json::to_value(p),
            Self::TicketAssign(p) => serde_json::to_value(p),
            Self::ChangeComment(p) => serde_json::to_value(p),
            Self::ChangeApprove(p) => serde_json::to_value(p),
            Self::ChangeOpen(p) => serde_json::to_value(p),
            Self::TestEcho(p) => serde_json::to_value(p),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_standard_kind_reads_its_payload_and_checks_preview_fields_locally() {
        use crate::local_api::proposals::check_preview_fields;
        let cases = [
            (
                StandardActionKind::MessageReply,
                json!({"in": "slack:msg:C1:1.2", "text": "hi", "text_format": "markdown", "broadcast": true}),
            ),
            (
                StandardActionKind::MessageSend,
                json!({"to": "slack:channel:C1", "text": "hi"}),
            ),
            (
                StandardActionKind::MessageReact,
                json!({"on": "slack:msg:C1:1.2", "emoji": "eyes"}),
            ),
            (
                StandardActionKind::TicketComment,
                json!({"ticket": "jira:issue:PAY-42", "text": "done", "text_format": "plain"}),
            ),
            (
                StandardActionKind::TicketTransition,
                json!({"ticket": "jira:issue:PAY-42", "to_status": "In Review", "comment": "ready"}),
            ),
            (
                StandardActionKind::TicketAssign,
                json!({"ticket": "jira:issue:PAY-42", "assignee": "me"}),
            ),
            (
                StandardActionKind::TicketAssign,
                json!({"ticket": "jira:issue:PAY-42", "assignee": "jira:user:dana"}),
            ),
            (
                StandardActionKind::ChangeComment,
                json!({"change": "gitlab:mr:pay/api!123", "text": "nit", "in_reply_to": "gitlab:note:pay/api!123:9", "position": {"path": "src/x.rs", "line": 118, "side": "new"}}),
            ),
            (
                StandardActionKind::ChangeApprove,
                json!({"change": "gitlab:mr:pay/api!123"}),
            ),
            (
                StandardActionKind::ChangeOpen,
                json!({"project": "gitlab:project:pay/api", "source_branch": "fix/retries", "target_branch": "main", "title": "Fix retries", "description": "Closes PAY-42", "draft": true}),
            ),
            (StandardActionKind::TestEcho, json!({"text": "ping"})),
        ];
        let covered: std::collections::BTreeSet<_> = cases.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(covered.len(), StandardActionKind::ALL.len());
        for (kind, payload) in cases {
            let parsed =
                StandardPayload::parse(kind, &payload).unwrap_or_else(|e| panic!("{kind}: {e}"));
            assert_eq!(parsed.kind(), kind);
            assert_eq!(parsed.to_value().unwrap(), payload, "{kind}");
            let action = kind.into();
            assert_eq!(check_preview_fields(&action, &payload), Ok(()), "{kind}");
            for value in [json!(true), Value::Null] {
                let mut extra = payload.clone();
                extra["hidden"] = value.clone();
                assert_eq!(StandardPayload::parse(kind, &extra).unwrap(), parsed);
                assert_eq!(
                    check_preview_fields(&action, &extra).unwrap_err().path,
                    "payload.hidden",
                    "{kind}"
                );
                if kind == StandardActionKind::ChangeComment {
                    let mut extra = payload.clone();
                    extra["position"]["hidden"] = value;
                    assert_eq!(StandardPayload::parse(kind, &extra).unwrap(), parsed);
                    assert_eq!(
                        check_preview_fields(&action, &extra).unwrap_err().path,
                        "payload.position.hidden"
                    );
                }
            }
        }
    }

    #[test]
    fn nulls_and_omissions_read_the_same_and_defaults_are_left_out() {
        let with_nulls = json!({"in": "slack:msg:C1:1.2", "text": "hi", "text_format": null, "broadcast": null, "zz_unknown": 1});
        let parsed = StandardPayload::parse(StandardActionKind::MessageReply, &with_nulls).unwrap();
        assert_eq!(
            parsed.to_value().unwrap(),
            json!({"in": "slack:msg:C1:1.2", "text": "hi"})
        );
    }

    #[test]
    fn a_bad_payload_names_its_field() {
        let err = StandardPayload::parse(StandardActionKind::ChangeComment, &json!({"change": "gitlab:mr:a!1", "text": "x", "position": {"path": "a", "line": 0, "side": "new"}})).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::InvalidPayload, Some("payload.position.line"))
        );
        let long = "é".repeat(crate::limits::MAX_ACTION_TEXT_CHARS + 1);
        let err = StandardPayload::parse(StandardActionKind::TestEcho, &json!({"text": long}))
            .unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::TooLarge, Some("payload.text"))
        );
        let err = StandardPayload::parse(StandardActionKind::TestEcho, &json!("text")).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("payload"));
    }
}
