//! Actions (SPEC §9.4, §9.5, §12): one outside write the user approved, its replies and its
//! outcome.
//!
//! An action keeps its `payload` and `preconditions` as the JSON they came as. That JSON is what
//! was approved, what is hashed ([`ActionRequest::payload_hash`]), and what a bridge compares when
//! a key comes again (SPEC §12.2). Typed access is a method: [`ActionRequest::standard_payload`].
//!
//! The daemon's own approved → sent → accepted states (SPEC §12.6) belong to its executor; here
//! are only the statuses that travel.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::error::{ErrorDetail, ItemError, Problem};
use crate::ids::{CommitSha, IdempotencyKey, Link, Name, OpaqueId, Ref};
use crate::jcs::{JcsError, PayloadHash};
use crate::limits::InvalidValue;
use crate::payloads::StandardPayload;
use crate::time::Timestamp;
use crate::vocab::{ActionKind, Precondition, PreconditionName};

/// `POST /v1/actions`: perform one approved action (SPEC §9.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionRequest {
    pub idempotency_key: IdempotencyKey,
    pub kind: ActionKind,
    /// Exactly as approved.
    pub payload: Value,
    /// Named conditions the outside world must still meet when acting (SPEC §12.4).
    #[serde(default)]
    pub preconditions: Preconditions,
    /// The latest moment the action may begin (SPEC §12.3).
    pub deadline: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ActionContext>,
}

impl ActionRequest {
    /// An action of a standard kind, its payload written once from `payload`.
    pub fn standard(
        idempotency_key: IdempotencyKey,
        payload: &StandardPayload,
        preconditions: Preconditions,
        deadline: Timestamp,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            idempotency_key,
            kind: payload.kind().into(),
            payload: payload.to_value()?,
            preconditions,
            deadline,
            context: None,
        })
    }

    /// The payload read as its standard kind's: `None` for a vendor or unknown kind.
    pub fn standard_payload(&self) -> Option<Result<StandardPayload, ItemError>> {
        let kind = self.kind.standard()?;
        Some(StandardPayload::parse(kind, &self.payload))
    }

    /// SHA-256 over the canonical form of `{kind, payload, preconditions}` (SPEC §12.2).
    pub fn payload_hash(&self) -> Result<PayloadHash, JcsError> {
        PayloadHash::of(
            self.kind.as_str(),
            &self.payload,
            self.preconditions.as_map(),
        )
    }
}

/// Why the daemon sent an action, for the bridge's logs. Bridges don't interpret it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<OpaqueId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<Timestamp>,
}

/// An action's preconditions, as the JSON object they came as. `null` and an omitted object are
/// `{}`. The names are checked; unknown ones are kept, since a bridge must refuse them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preconditions(Map<String, Value>);

impl Preconditions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The names, in the map's order. Each was checked when the map was built.
    pub fn names(&self) -> impl Iterator<Item = PreconditionName> + '_ {
        self.0
            .keys()
            .filter_map(|name| PreconditionName::try_from(name.as_str()).ok())
    }

    /// The names that aren't standard, or aren't among `supported`: what a bridge refuses with
    /// `unsupported_precondition` (SPEC §12.4).
    pub fn unsupported<'a>(
        &'a self,
        supported: &'a [PreconditionName],
    ) -> impl Iterator<Item = PreconditionName> + 'a {
        self.names().filter(|name| !supported.contains(name))
    }

    /// `change_head_sha`: the MR's or PR's head commit must still be this.
    pub fn change_head_sha(&self) -> Option<Result<CommitSha, ItemError>> {
        self.read(Precondition::ChangeHeadSha)
    }

    /// `ticket_status`: the ticket's status must still be this.
    pub fn ticket_status(&self) -> Option<Result<Name, ItemError>> {
        self.read(Precondition::TicketStatus)
    }

    /// `exists`: the target must still exist. Its value is `true`.
    pub fn exists(&self) -> Option<Result<bool, ItemError>> {
        self.read(Precondition::Exists)
    }

    /// `not_replied_since`: the user has posted nothing in the target thread since then.
    pub fn not_replied_since(&self) -> Option<Result<Timestamp, ItemError>> {
        self.read(Precondition::NotRepliedSince)
    }

    fn read<T: serde::de::DeserializeOwned>(
        &self,
        which: Precondition,
    ) -> Option<Result<T, ItemError>> {
        let value = self.0.get(which.as_str())?;
        Some(crate::error::from_value(value.clone()).map_err(|mut e| {
            e.field = Some(format!("preconditions.{which}"));
            e
        }))
    }

    /// Sets a standard precondition.
    pub fn set(&mut self, which: Precondition, value: Value) {
        self.0.insert(which.as_str().to_owned(), value);
    }
}

impl TryFrom<Map<String, Value>> for Preconditions {
    type Error = InvalidValue;

    fn try_from(map: Map<String, Value>) -> Result<Self, InvalidValue> {
        for name in map.keys() {
            PreconditionName::try_from(name.as_str())?;
        }
        Ok(Self(map))
    }
}

impl Serialize for Preconditions {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Preconditions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = Option::<Map<String, Value>>::deserialize(deserializer)?.unwrap_or_default();
        Self::try_from(map).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Preconditions {
    fn schema_name() -> Cow<'static, str> {
        "Preconditions".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<PreconditionName>();
        crate::serde_util::schema(json!({"type": ["object", "null"], "propertyNames": name}))
    }
}

/// A bridge's answer to `POST /v1/actions` and `GET /v1/actions/{key}` (SPEC §9.4, §9.5). An
/// error (`409`, `422`, `404`) is an [`crate::error::ErrorBody`] instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ActionReply {
    /// `202`: taken; the outcome will be pushed.
    Accepted,
    /// `200`: taken before and still in progress.
    Pending,
    /// `200`: finished before; the outcome again. Nothing is done again.
    Final { outcome: Box<ActionOutcome> },
}

/// The result of an action (SPEC §12.5), pushed as an outcome with `"type": "action"`
/// ([`crate::outcomes::Outcome`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionOutcome {
    pub idempotency_key: IdempotencyKey,
    pub status: ActionStatus,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<Receipt>,
    /// Why it failed or was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorDetail>,
}

impl ActionOutcome {
    /// The rules that span fields, with SPEC's paths. Empty when the outcome is valid.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if matches!(self.status, ActionStatus::Failed | ActionStatus::Rejected)
            && self.error.is_none()
        {
            problems.push(Problem::new(
                "error",
                "a failed or rejected action says why in error (SPEC §12.5)",
            ));
        }
        problems
    }
}

/// How an action ended (SPEC §12.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    /// Performed, once. Something happened outside.
    Succeeded,
    /// Attempted, and definitely didn't happen.
    Failed,
    /// Refused before attempting. Nothing happened.
    Rejected,
    /// The bridge can't tell whether it happened.
    Unknown,
}

impl ActionStatus {
    /// Whether this outcome may follow `previous` for the same key: only `unknown`, once, by
    /// `succeeded` or `failed` (SPEC §12.5). The daemon refuses any other with `conflict`.
    pub fn may_replace(self, previous: ActionStatus) -> bool {
        previous == Self::Unknown && matches!(self, Self::Succeeded | Self::Failed)
    }
}

/// What an action created (SPEC §12.5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Receipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<OpaqueId>,
    /// The created item, so the daemon can recognise it when it comes back as an event.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<Ref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
}

impl Receipt {
    /// For `test.echo`: `n` of `echo-<n>`, how many times the key was executed (SPEC §15.2).
    pub fn echo_executions(&self) -> Option<u64> {
        self.external_id
            .as_ref()?
            .as_str()
            .strip_prefix("echo-")?
            .parse()
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorCode, from_value};
    use crate::payloads::{MessageReply, TestEcho};
    use crate::text::ActionText;

    fn request() -> Value {
        json!({
            "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E",
            "kind": "message.reply",
            "payload": {"in": "slack:msg:C0123:1734259000.000050", "text": "On it.", "x_extra": [1, 2]},
            "preconditions": {"not_replied_since": "2026-12-15T10:00:00Z", "made_up": 1},
            "deadline": "2026-12-15T10:20:00Z"
        })
    }

    #[test]
    fn payload_and_preconditions_are_kept_exactly() {
        let action: ActionRequest = from_value(request()).unwrap();
        assert_eq!(action.payload, request()["payload"]);
        assert_eq!(serde_json::to_value(&action).unwrap(), request());
        let typed = action.standard_payload().unwrap().unwrap();
        assert!(matches!(
            typed,
            StandardPayload::MessageReply(MessageReply { .. })
        ));
        assert_eq!(
            action.preconditions.not_replied_since().unwrap().unwrap(),
            Timestamp::parse("2026-12-15T10:00:00Z").unwrap()
        );
        assert_eq!(action.preconditions.exists(), None);
    }

    #[test]
    fn unsupported_preconditions_are_named() {
        let action: ActionRequest = from_value(request()).unwrap();
        let supported = [PreconditionName::from(Precondition::NotRepliedSince)];
        let refused: Vec<String> = action
            .preconditions
            .unsupported(&supported)
            .map(String::from)
            .collect();
        assert_eq!(refused, ["made_up"]);
    }

    #[test]
    fn omitted_or_null_preconditions_are_empty_and_hash_alike() {
        let mut omitted = request();
        omitted.as_object_mut().unwrap().remove("preconditions");
        let mut null = request();
        null["preconditions"] = Value::Null;
        let mut empty = request();
        empty["preconditions"] = json!({});
        let hashes: Vec<PayloadHash> = [omitted, null, empty]
            .into_iter()
            .map(|v| {
                from_value::<ActionRequest>(v)
                    .unwrap()
                    .payload_hash()
                    .unwrap()
            })
            .collect();
        assert!(hashes.windows(2).all(|w| w[0] == w[1]));
    }

    #[test]
    fn a_precondition_name_with_a_control_character_is_invalid() {
        let mut value = request();
        value["preconditions"] = json!({"a\u{1}": true});
        let err = from_value::<ActionRequest>(value).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::InvalidField, Some("preconditions"))
        );
    }

    #[test]
    fn a_standard_action_is_built_from_its_payload() {
        let payload = StandardPayload::TestEcho(TestEcho {
            text: ActionText::try_from("hi").unwrap(),
        });
        let action = ActionRequest::standard(
            IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap(),
            &payload,
            Preconditions::new(),
            Timestamp::parse("2026-12-15T10:20:00Z").unwrap(),
        )
        .unwrap();
        assert_eq!(action.kind.as_str(), "test.echo");
        assert_eq!(action.payload, json!({"text": "hi"}));
        assert_eq!(
            action.payload_hash().unwrap().to_string(),
            "d68d434d3c43cec4cddace54d48a31edaead568015fd6df02826ea3ccc446ccb"
        );
    }

    #[test]
    fn replies_are_tagged_by_status() {
        assert_eq!(
            from_value::<ActionReply>(json!({"status": "accepted"})).unwrap(),
            ActionReply::Accepted
        );
        assert_eq!(
            serde_json::to_value(ActionReply::Pending).unwrap(),
            json!({"status": "pending"})
        );
        let reply: ActionReply = from_value(json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E",
            "status": "succeeded", "at": "2026-12-15T10:05:14Z", "receipt": {"external_id": "echo-1"}
        }}))
        .unwrap();
        let ActionReply::Final { outcome } = reply else {
            panic!("final")
        };
        assert_eq!(outcome.receipt.unwrap().echo_executions(), Some(1));
    }

    #[test]
    fn only_unknown_may_be_replaced_and_only_by_a_result() {
        use ActionStatus::*;
        for previous in [Succeeded, Failed, Rejected, Unknown] {
            for next in [Succeeded, Failed, Rejected, Unknown] {
                let allowed = previous == Unknown && matches!(next, Succeeded | Failed);
                assert_eq!(
                    next.may_replace(previous),
                    allowed,
                    "{previous:?} → {next:?}"
                );
            }
        }
    }

    #[test]
    fn a_failed_outcome_says_why() {
        let outcome: ActionOutcome = from_value(json!({
            "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E", "status": "rejected", "at": "2026-12-15T10:05:14Z"
        }))
        .unwrap();
        assert_eq!(outcome.check()[0].path, "error");
    }
}
