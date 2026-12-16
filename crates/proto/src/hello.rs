//! The hello and the bridge's state (SPEC §7.4, §8.1, §8.5, §9.1).

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::error::Problem;
use crate::ids::{BridgeId, LoopbackUrl, OpaqueId, ProtocolVersion, ScopeId, System};
use crate::limits::{DEFAULT_MAX_IN_FLIGHT, MAX_SCOPES};
use crate::serde_util::{allow_null, is_default, or_default};
use crate::text::Bounded;
use crate::time::Timestamp;
use crate::vocab::{
    ActionKind, EventKind, PreconditionName, RequestKind, StandardActionKind, StandardRequestKind,
};

/// `POST /v1/hello`: who the bridge is and what it can do (SPEC §8.1). Each hello replaces the
/// previous one entirely (SPEC §7.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Hello {
    pub protocol: ProtocolVersion,
    pub bridge: BridgeInfo,
    /// Where the bridge serves SPEC §9: loopback only.
    pub base_url: LoopbackUrl,
    /// The ref system this bridge speaks for.
    pub system: System,
    pub state: BridgeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Who actions are performed as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// What the bridge watches; at most 200.
    pub scopes: Bounded<Scope, MAX_SCOPES>,
    /// The kinds it may emit.
    pub event_kinds: Vec<EventKind>,
    /// The actions it performs. `test.echo` must be one (SPEC §8.1).
    pub action_kinds: Vec<ActionKindDecl>,
    /// The requests it answers. `test.ping` must be one.
    pub request_kinds: Vec<RequestKindDecl>,
    /// The bridge's settings as a JSON Schema (SPEC §14). Absent: nothing the app can edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<HelloLimits>,
}

impl Hello {
    /// How many daemon calls the bridge accepts at once.
    pub fn max_in_flight(&self) -> u32 {
        self.limits
            .as_ref()
            .and_then(|l| l.max_in_flight)
            .unwrap_or(DEFAULT_MAX_IN_FLIGHT)
    }

    /// The rules that span fields, each with SPEC's path, for `422 invalid_hello` (SPEC §8.1).
    /// Empty when the hello is valid. Whether `settings_schema` and each `payload_schema` are
    /// valid JSON Schemas is the daemon's to check.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();

        let mut scope_ids = BTreeSet::new();
        for (i, scope) in self.scopes.iter().enumerate() {
            if !scope_ids.insert(&scope.id) {
                problems.push(Problem::new(
                    format!("scopes[{i}].id"),
                    format!("{} is declared twice", scope.id),
                ));
            }
        }

        if !self
            .action_kinds
            .iter()
            .any(|a| a.kind == StandardActionKind::TestEcho)
        {
            problems.push(Problem::new(
                "action_kinds",
                "test.echo must be declared (SPEC §15.2)",
            ));
        }
        if !self
            .request_kinds
            .iter()
            .any(|r| r.kind == StandardRequestKind::TestPing)
        {
            problems.push(Problem::new(
                "request_kinds",
                "test.ping must be declared (SPEC §13.4)",
            ));
        }

        let mut action_kinds = BTreeSet::new();
        for (i, declared) in self.action_kinds.iter().enumerate() {
            if !action_kinds.insert(&declared.kind) {
                problems.push(Problem::new(
                    format!("action_kinds[{i}].kind"),
                    format!("{} is declared twice", declared.kind),
                ));
            }
            if declared.kind.vendor().is_some() && declared.payload_schema.is_none() {
                problems.push(Problem::new(
                    format!("action_kinds[{i}].payload_schema"),
                    "a vendor action kind declares its payload_schema (SPEC §15.4)",
                ));
            }
            if let Some(standard) = declared.kind.standard() {
                for (j, name) in declared.preconditions.iter().enumerate() {
                    let supported = name
                        .known()
                        .is_some_and(|known| standard.preconditions().contains(&known));
                    if !supported {
                        problems.push(Problem::new(
                            format!("action_kinds[{i}].preconditions[{j}]"),
                            format!("{standard} has no precondition {name} (SPEC §15.2)"),
                        ));
                    }
                }
            }
        }

        let mut request_kinds = BTreeSet::new();
        for (i, declared) in self.request_kinds.iter().enumerate() {
            if !request_kinds.insert(&declared.kind) {
                problems.push(Problem::new(
                    format!("request_kinds[{i}].kind"),
                    format!("{} is declared twice", declared.kind),
                ));
            }
        }

        if self
            .settings_schema
            .as_ref()
            .is_some_and(|s| !s.is_object())
        {
            problems.push(Problem::new(
                "settings_schema",
                "a settings schema is a JSON object (SPEC §14)",
            ));
        }
        if let Some(schema) = &self.settings_schema {
            for place in crate::settings::SettingsSchema::hidden_secrets(schema) {
                let path = if place.is_empty() {
                    "settings_schema".to_owned()
                } else {
                    format!("settings_schema.{place}")
                };
                problems.push(Problem::new(
                    path,
                    "format: secret only where SPEC §14's form reaches it, a field of the form or \
                     of a plain group: nothing could keep this one out of values",
                ));
            }
        }
        problems
    }
}

/// The bridge, for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BridgeInfo {
    pub name: String,
    pub version: String,
}

/// Who actions are performed as: the source's user id, handle and display name. The app shows
/// it on every card, and the daemon uses it to recognise the user's own activity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Account {
    pub id: OpaqueId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// One thing a bridge watches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Scope {
    pub id: ScopeId,
    pub label: String,
    /// Free-form: `channel`, `search`, `project`, `queue`, …
    pub kind: String,
    /// How often it is scanned. `null` means on events only, which is never counted as stale.
    #[serde(default)]
    pub interval_seconds: Option<u32>,
}

/// An action kind a bridge performs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionKindDecl {
    pub kind: ActionKind,
    pub label: String,
    /// A JSON Schema for the payload; `null` for a standard kind, whose schema is SPEC's.
    #[serde(default)]
    pub payload_schema: Option<Value>,
    /// The preconditions the bridge checks for this kind (SPEC §12.4).
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub preconditions: Vec<PreconditionName>,
}

/// A request kind a bridge answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestKindDecl {
    pub kind: RequestKind,
    /// A few words the app shows for what the bridge answers: "Search pages".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_schema: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HelloLimits {
    /// How many daemon calls the bridge accepts at once; 4 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_flight: Option<u32>,
}

/// The daemon's answer to a hello (SPEC §8.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HelloResponse {
    /// The version the daemon speaks. A bridge relies on nothing newer.
    pub protocol: ProtocolVersion,
    pub daemon: DaemonInfo,
    pub bridge_id: BridgeId,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DaemonInfo {
    pub version: String,
}

/// Something the daemon accepted but wants the bridge to know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Warning {
    pub code: WarningCode,
    pub message: String,
}

/// A warning's code. New codes may appear; an unknown one is kept as it came.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WarningCode {
    /// The bridge declared an event kind the daemon doesn't know (SPEC §15.5).
    UnknownEventKind,
    Other(String),
}

impl WarningCode {
    pub fn as_str(&self) -> &str {
        match self {
            Self::UnknownEventKind => "unknown_event_kind",
            Self::Other(code) => code,
        }
    }
}

impl Serialize for WarningCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for WarningCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let code = Cow::<str>::deserialize(deserializer)?;
        Ok(match code.as_ref() {
            "unknown_event_kind" => Self::UnknownEventKind,
            other => Self::Other(other.to_owned()),
        })
    }
}

impl JsonSchema for WarningCode {
    fn schema_name() -> Cow<'static, str> {
        "WarningCode".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        crate::serde_util::schema(json!({"type": "string", "examples": ["unknown_event_kind"]}))
    }
}

/// A bridge's own state, in hello, status and health (SPEC §7.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BridgeState {
    /// Working.
    Ok,
    /// Working partly; `message` says what.
    Degraded,
    /// Cannot work until the user sets something; `message` says what.
    NeedsSettings,
    /// Cannot work; `message` says why.
    Error,
}

impl fmt::Display for BridgeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::NeedsSettings => "needs_settings",
            Self::Error => "error",
        })
    }
}

/// `POST /v1/status`: a one-line state change (SPEC §8.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatusPush {
    pub state: BridgeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// When the condition is expected to end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

/// `GET /v1/health` (SPEC §9.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Health {
    pub state: BridgeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorCode, from_value};

    fn hello() -> Value {
        json!({
            "protocol": "1.0",
            "bridge": {"name": "Mock", "version": "0.1.0"},
            "base_url": "http://127.0.0.1:47900",
            "system": "slack",
            "state": "needs_settings",
            "scopes": [],
            "event_kinds": ["message.dm"],
            "action_kinds": [{"kind": "test.echo", "label": "Test", "preconditions": []}],
            "request_kinds": [{"kind": "test.ping"}]
        })
    }

    /// A request kind's label is kept, and one without a label is written without the key, as
    /// it came.
    #[test]
    fn a_request_kind_label_is_kept_and_an_absent_one_is_not_written() {
        let mut value = hello();
        value["request_kinds"] = json!([
            {"kind": "search", "label": "Search pages"},
            {"kind": "test.ping"}
        ]);
        let parsed: Hello = from_value(value.clone()).unwrap();
        assert_eq!(
            parsed.request_kinds[0].label.as_deref(),
            Some("Search pages")
        );
        assert_eq!(parsed.request_kinds[1].label, None);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["request_kinds"],
            value["request_kinds"]
        );
        // The facts the local API shows carry it.
        let facts =
            crate::local_api::HelloFacts::from_hello(&parsed, jiff::Timestamp::UNIX_EPOCH.into());
        assert_eq!(
            facts.request_kinds[0].label.as_deref(),
            Some("Search pages")
        );
        assert_eq!(facts.request_kinds[1].label, None);
    }

    #[test]
    fn a_minimal_hello_is_valid() {
        let parsed: Hello = from_value(hello()).unwrap();
        assert!(parsed.check().is_empty(), "{:?}", parsed.check());
        assert_eq!(parsed.max_in_flight(), 4);
    }

    #[test]
    fn every_problem_is_listed_with_its_path() {
        let mut value = hello();
        value["scopes"] = json!([
            {"id": "a", "label": "A", "kind": "channel", "interval_seconds": 300},
            {"id": "a", "label": "A again", "kind": "channel", "interval_seconds": null}
        ]);
        value["action_kinds"] = json!([
            {"kind": "message.reply", "label": "Reply", "preconditions": ["exists", "ticket_status", "made_up"]},
            {"kind": "x.slack.pin", "label": "Pin"},
            {"kind": "x.slack.pin", "label": "Pin", "payload_schema": {"type": "object"}}
        ]);
        value["request_kinds"] = json!([{"kind": "scan"}, {"kind": "scan"}]);
        value["settings_schema"] = json!("not a schema");
        let problems: Vec<String> = from_value::<Hello>(value)
            .unwrap()
            .check()
            .into_iter()
            .map(|p| p.path)
            .collect();
        assert_eq!(
            problems,
            [
                "scopes[1].id",
                "action_kinds",
                "request_kinds",
                "action_kinds[0].preconditions[1]",
                "action_kinds[0].preconditions[2]",
                "action_kinds[1].payload_schema",
                "action_kinds[2].kind",
                "request_kinds[1].kind",
                "settings_schema",
            ]
        );
    }

    #[test]
    fn a_secret_the_form_cant_reach_is_refused_at_its_place() {
        let mut value = hello();
        value["settings_schema"] = json!({"type": "object", "properties": {
            "token": {"type": "string", "format": "secret"},
            "servers": {"type": "array", "items": {"type": "object", "properties": {
                "token": {"type": "string", "format": "secret"}
            }}}
        }});
        let problems: Vec<String> = from_value::<Hello>(value)
            .unwrap()
            .check()
            .into_iter()
            .map(|p| p.path)
            .collect();
        assert_eq!(
            problems,
            ["settings_schema.properties.servers.items.properties.token"]
        );
    }

    #[test]
    fn a_non_loopback_base_url_is_refused_while_reading() {
        let mut value = hello();
        value["base_url"] = json!("https://bridges.acme.dev/confluence");
        let err = from_value::<Hello>(value).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::InvalidField, Some("base_url"))
        );
    }

    #[test]
    fn more_than_200_scopes_is_too_large() {
        let mut value = hello();
        let scopes: Vec<Value> = (0..201)
            .map(|i| json!({"id": format!("s{i}"), "label": "s", "kind": "k"}))
            .collect();
        value["scopes"] = json!(scopes);
        let err = from_value::<Hello>(value).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::TooLarge, Some("scopes"))
        );
    }

    #[test]
    fn unknown_warning_codes_survive() {
        let response: HelloResponse = from_value(json!({
            "protocol": "1.2", "daemon": {"version": "0.1.0"}, "bridge_id": "slack",
            "warnings": [{"code": "window_clamped", "message": "m"}]
        }))
        .unwrap();
        assert_eq!(
            response.warnings[0].code,
            WarningCode::Other("window_clamped".into())
        );
    }
}
