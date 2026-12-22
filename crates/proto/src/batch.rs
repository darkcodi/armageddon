//! The bodies of the batch pushes and their answers (SPEC §8.2–§8.4).
//!
//! A batch is read item by item: one bad item is rejected alone, by its index, and the others go
//! on (SPEC §8.2). [`PerItem`] holds either the item or what was wrong with it, and the raw JSON.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::error::{ErrorDetail, ItemError, from_value};
use crate::events::Event;
use crate::ids::EventId;
use crate::limits::{MAX_EVENTS_PER_BATCH, MAX_OUTCOMES_PER_BATCH, MAX_SCANS_PER_BATCH};
use crate::outcomes::Outcome;
use crate::scans::ScanReport;
use crate::serde_util::{allow_null, or_default};
use crate::text::Batch;

/// One item of a batch: read, or rejected with the reason and the JSON it came as.
#[derive(Clone, Debug, PartialEq)]
pub enum PerItem<T> {
    Valid(T),
    Invalid {
        error: ItemError,
        /// The item's `id`, when it had a valid one.
        id: Option<EventId>,
        raw: Value,
    },
}

impl<T> PerItem<T> {
    pub fn valid(&self) -> Option<&T> {
        match self {
            Self::Valid(item) => Some(item),
            Self::Invalid { .. } => None,
        }
    }

    pub fn into_result(self) -> Result<T, ItemError> {
        match self {
            Self::Valid(item) => Ok(item),
            Self::Invalid { error, .. } => Err(error),
        }
    }
}

impl<T> From<T> for PerItem<T> {
    fn from(item: T) -> Self {
        Self::Valid(item)
    }
}

impl<T: Serialize> Serialize for PerItem<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Valid(item) => item.serialize(serializer),
            Self::Invalid { raw, .. } => raw.serialize(serializer),
        }
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for PerItem<T> {
    /// Never fails on the item's content; only on JSON that serde can't read at all.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(deserializer)?;
        match from_value(raw.clone()) {
            Ok(item) => Ok(Self::Valid(item)),
            Err(error) => {
                let id = raw
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|id| EventId::try_from(id).ok());
                Ok(Self::Invalid { error, id, raw })
            }
        }
    }
}

impl<T: JsonSchema> JsonSchema for PerItem<T> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        T::schema_name()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        generator.subschema_for::<T>()
    }
}

/// `POST /v1/events`: 1 to 500 events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventsPush {
    pub events: Batch<PerItem<Event>, MAX_EVENTS_PER_BATCH>,
}

/// `POST /v1/scans`: 1 to 100 scan reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScansPush {
    pub scans: Batch<PerItem<ScanReport>, MAX_SCANS_PER_BATCH>,
}

/// `POST /v1/outcomes`: 1 to 100 outcomes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OutcomesPush {
    pub outcomes: Batch<PerItem<Outcome>, MAX_OUTCOMES_PER_BATCH>,
}

/// The daemon's answer to `POST /v1/events` (SPEC §8.2). An event is delivered once it is
/// accepted, a duplicate, or updated.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsResponse {
    /// New events.
    pub accepted: u32,
    /// Already known and unchanged.
    pub duplicates: u32,
    /// Known and changed (SPEC §10.3).
    pub updated: u32,
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub rejected: Vec<Rejection>,
}

/// The daemon's answer to `POST /v1/scans` and `POST /v1/outcomes` (SPEC §8.3, §8.4).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PushResponse {
    pub accepted: u32,
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub rejected: Vec<Rejection>,
}

/// One item a batch rejected, by its index. A rejected item is a bridge bug: it must not be sent
/// again unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Rejection {
    pub index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<EventId>,
    pub error: ErrorDetail,
}

impl Rejection {
    /// The rejection of the item at `index` of a batch.
    pub fn of<T>(index: u32, item: &PerItem<T>) -> Option<Self> {
        match item {
            PerItem::Valid(_) => None,
            PerItem::Invalid { error, id, .. } => Some(Self {
                index,
                id: id.clone(),
                error: error.to_detail(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::ErrorCode;

    fn event(id: &str, occurred_at: &str) -> Value {
        json!({"id": id, "kind": "message.dm", "occurred_at": occurred_at, "scope": "dms", "subject": id})
    }

    #[test]
    fn one_bad_event_is_rejected_alone() {
        let body = json!({"events": [
            event("slack:msg:D1:1.1", "2026-12-15T10:00:00Z"),
            event("slack:msg:C0123:1734259200.000100", "not RFC 3339"),
            event("slack:msg:D1:1.3", "2026-12-15T10:00:02Z"),
        ]});
        let push: EventsPush = from_value(body.clone()).unwrap();
        let rejections: Vec<Rejection> = push
            .events
            .iter()
            .enumerate()
            .filter_map(|(i, item)| Rejection::of(u32::try_from(i).unwrap(), item))
            .collect();
        assert_eq!(rejections.len(), 1);
        let rejection = &rejections[0];
        assert_eq!(rejection.index, 1);
        assert_eq!(
            rejection.id.as_ref().map(|id| id.as_str()),
            Some("slack:msg:C0123:1734259200.000100")
        );
        assert_eq!(
            (
                rejection.error.code.clone(),
                rejection.error.field.as_deref()
            ),
            (ErrorCode::InvalidField, Some("occurred_at"))
        );
        assert!(push.events[0].valid().is_some() && push.events[2].valid().is_some());
        // An invalid item writes back as it came.
        assert_eq!(serde_json::to_value(&push).unwrap(), body);
    }

    #[test]
    fn an_oversized_event_is_too_large_alone() {
        let mut big = event("slack:msg:D1:1.1", "2026-12-15T10:00:00Z");
        big["text"] = json!("a".repeat(64 * 1024 + 1));
        let push: EventsPush =
            from_value(json!({"events": [big, event("slack:msg:D1:1.2", "2026-12-15T10:00:00Z")]}))
                .unwrap();
        let PerItem::Invalid { error, .. } = &push.events[0] else {
            panic!("invalid")
        };
        assert_eq!(
            (error.code.clone(), error.field.as_deref()),
            (ErrorCode::TooLarge, Some("text"))
        );
        assert!(push.events[1].valid().is_some());
    }

    #[test]
    fn a_batch_past_its_limit_or_empty_fails_whole() {
        let events: Vec<Value> = (0..501)
            .map(|i| event(&format!("slack:msg:D1:{i}"), "2026-12-15T10:00:00Z"))
            .collect();
        let err = from_value::<EventsPush>(json!({"events": events})).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::TooLarge, Some("events"))
        );
        let err = from_value::<EventsPush>(json!({"events": []})).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::InvalidField, Some("events"))
        );
        let err = from_value::<ScansPush>(json!({"scans": vec![json!({}); 101]})).unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
    }

    #[test]
    fn outcomes_of_both_types_share_a_batch() {
        let push: OutcomesPush = from_value(json!({"outcomes": [
            {"type": "action", "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E", "status": "succeeded", "at": "2026-12-15T10:05:14Z"},
            {"type": "request", "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q", "status": "completed", "at": "2026-12-15T10:07:30Z", "events": 14},
            {"type": "something_new"}
        ]}))
        .unwrap();
        assert!(matches!(push.outcomes[0].valid(), Some(Outcome::Action(_))));
        assert!(matches!(
            push.outcomes[1].valid(),
            Some(Outcome::Request(_))
        ));
        assert!(push.outcomes[2].valid().is_none());
    }
}
