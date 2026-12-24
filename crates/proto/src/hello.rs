//! The hello and the bridge's state (SPEC §7.4, §8.1, §8.5, §9.1).

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::error::Problem;
use crate::ids::{BridgeId, LoopbackUrl, OpaqueId, ProtocolVersion, ScopeId, System};
use crate::limits::{
    DEFAULT_HISTORY_SECONDS, DEFAULT_MAX_IN_FLIGHT, MAX_HELLO_SCHEMA_BYTES, MAX_KINDS,
    MAX_LABEL_CHARS, MAX_MESSAGE_CHARS, MAX_PRECONDITIONS, MAX_SCOPES,
};
use crate::serde_util::{allow_null, is_default, or_default};
use crate::text::{Bounded, cleaned_message, cleaned_version, short_text_problem};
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
    /// At most 300 characters, none of them one that hides or reorders text (SPEC §8.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 300))]
    pub message: Option<String>,
    /// Who actions are performed as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// What the bridge watches; at most 200.
    pub scopes: Bounded<Scope, MAX_SCOPES>,
    /// The kinds it may emit; at most 100.
    pub event_kinds: Bounded<EventKind, MAX_KINDS>,
    /// The actions it performs; at most 100. `test.echo` must be one (SPEC §8.1).
    pub action_kinds: Bounded<ActionKindDecl, MAX_KINDS>,
    /// The requests it answers; at most 100. `test.ping` must be one.
    pub request_kinds: Bounded<RequestKindDecl, MAX_KINDS>,
    /// Open precondition declarations the bridge can evaluate (SPEC §8.1, §12.4); at most 100.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Bounded::is_empty"
    )]
    #[schemars(transform = allow_null)]
    pub preconditions: Bounded<PreconditionDecl, MAX_KINDS>,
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

    /// The longest window one `history` request takes, in seconds (SPEC §11.5). `None` when the
    /// bridge doesn't declare `history`: it can't import the past.
    pub fn history_seconds(&self) -> Option<u32> {
        self.request_kinds
            .iter()
            .any(|r| r.kind == StandardRequestKind::History)
            .then(|| {
                self.limits
                    .as_ref()
                    .and_then(|l| l.history_seconds)
                    .filter(|seconds| *seconds > 0)
                    .unwrap_or(DEFAULT_HISTORY_SECONDS)
            })
    }

    /// Each schema the hello carries, with its path: settings, then each action kind's payload,
    /// then each request kind's params and result.
    pub fn schemas(&self) -> Vec<(String, &Value)> {
        let mut out = Vec::new();
        if let Some(schema) = &self.settings_schema {
            out.push(("settings_schema".to_owned(), schema));
        }
        for (i, a) in self.action_kinds.iter().enumerate() {
            if let Some(schema) = &a.payload_schema {
                out.push((format!("action_kinds[{i}].payload_schema"), schema));
            }
        }
        for (i, r) in self.request_kinds.iter().enumerate() {
            if let Some(schema) = &r.params_schema {
                out.push((format!("request_kinds[{i}].params_schema"), schema));
            }
            if let Some(schema) = &r.result_schema {
                out.push((format!("request_kinds[{i}].result_schema"), schema));
            }
        }
        for (i, p) in self.preconditions.iter().enumerate() {
            if let Some(schema) = &p.params {
                out.push((format!("preconditions[{i}].params"), schema));
            }
        }
        out
    }

    /// The size of the hello's schemas together, as compact JSON.
    pub fn schema_bytes(&self) -> usize {
        self.schemas().iter().map(|(_, s)| json_bytes(s)).sum()
    }

    /// Over [`MAX_HELLO_SCHEMA_BYTES`]: one problem, at the schema that passes the bound.
    fn schema_size_problem(&self) -> Option<Problem> {
        let total = self.schema_bytes();
        if total <= MAX_HELLO_SCHEMA_BYTES {
            return None;
        }
        let mut sum = 0;
        let at = self
            .schemas()
            .into_iter()
            .find(|(_, s)| {
                sum += json_bytes(s);
                sum > MAX_HELLO_SCHEMA_BYTES
            })
            .map_or_else(|| "settings_schema".to_owned(), |(path, _)| path);
        Some(Problem::new(
            at,
            format!(
                "the hello's schemas hold {total} bytes together; at most \
                 {MAX_HELLO_SCHEMA_BYTES}, since compiling one takes up to about 175 times its \
                 size in memory (SPEC §8.1)"
            ),
        ))
    }

    /// The texts the app shows, each at most its bound and with nothing that hides or reorders
    /// what is shown (SPEC §8.1).
    fn text_problems(&self) -> Vec<Problem> {
        let mut texts: Vec<(String, &str, usize)> = vec![
            ("bridge.name".to_owned(), &self.bridge.name, MAX_LABEL_CHARS),
            (
                "bridge.version".to_owned(),
                &self.bridge.version,
                MAX_LABEL_CHARS,
            ),
        ];
        if let Some(message) = &self.message {
            texts.push(("message".to_owned(), message, MAX_MESSAGE_CHARS));
        }
        if let Some(account) = &self.account {
            if let Some(name) = &account.name {
                texts.push(("account.name".to_owned(), name, MAX_LABEL_CHARS));
            }
            if let Some(name) = &account.display_name {
                texts.push(("account.display_name".to_owned(), name, MAX_LABEL_CHARS));
            }
        }
        for (i, scope) in self.scopes.iter().enumerate() {
            texts.push((format!("scopes[{i}].label"), &scope.label, MAX_LABEL_CHARS));
            texts.push((format!("scopes[{i}].kind"), &scope.kind, MAX_LABEL_CHARS));
        }
        for (i, a) in self.action_kinds.iter().enumerate() {
            texts.push((
                format!("action_kinds[{i}].label"),
                &a.label,
                MAX_LABEL_CHARS,
            ));
            if let Some(description) = &a.description {
                texts.push((
                    format!("action_kinds[{i}].description"),
                    description,
                    MAX_MESSAGE_CHARS,
                ));
            }
        }
        for (i, r) in self.request_kinds.iter().enumerate() {
            if let Some(label) = &r.label {
                texts.push((format!("request_kinds[{i}].label"), label, MAX_LABEL_CHARS));
            }
            if let Some(description) = &r.description {
                texts.push((
                    format!("request_kinds[{i}].description"),
                    description,
                    MAX_MESSAGE_CHARS,
                ));
            }
        }
        texts
            .into_iter()
            .filter_map(|(path, text, max)| {
                short_text_problem(text, max).map(|why| Problem::new(path, why))
            })
            .collect()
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
            if let Some(local) = declared.kind.local() {
                problems.push(Problem::new(
                    format!("action_kinds[{i}].kind"),
                    format!("{local} is the daemon's own action, never a bridge's (SPEC §15.2)"),
                ));
            }
            if declared.kind.vendor().is_some() && declared.payload_schema.is_none() {
                problems.push(Problem::new(
                    format!("action_kinds[{i}].payload_schema"),
                    "a vendor action kind declares its payload_schema (SPEC §15.4)",
                ));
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

        let prefix = format!("{}.", self.system.as_str());
        let mut precondition_names = BTreeSet::new();
        for (i, decl) in self.preconditions.iter().enumerate() {
            if !precondition_names.insert(&decl.name) {
                problems.push(Problem::new(
                    format!("preconditions[{i}].name"),
                    format!("{} is declared twice", decl.name),
                ));
            }
            let valid_prefixed = decl
                .name
                .as_str()
                .strip_prefix(&prefix)
                .is_some_and(is_valid_precondition_suffix);
            if !valid_prefixed {
                problems.push(Problem::new(
                    format!("preconditions[{i}].name"),
                    format!("must start with `{prefix}` followed by [a-z][a-z0-9_.-]* (SPEC §8.1)"),
                ));
            }
            if let Some(why) = short_text_problem(&decl.about, MAX_MESSAGE_CHARS) {
                problems.push(Problem::new(format!("preconditions[{i}].about"), why));
            } else if decl.about.trim().is_empty() {
                problems.push(Problem::new(
                    format!("preconditions[{i}].about"),
                    "must not be empty",
                ));
            }
            for (j, kind) in decl.for_actions.iter().enumerate() {
                if !action_kinds.contains(kind) {
                    problems.push(Problem::new(
                        format!("preconditions[{i}].for[{j}]"),
                        format!("{kind} is not declared in action_kinds (SPEC §8.1)"),
                    ));
                }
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
        problems.extend(self.bridge.check());
        problems.extend(self.text_problems());
        problems.extend(self.schema_size_problem());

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

/// The size of `value` as compact JSON, counted without building it.
fn json_bytes(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Writing a `Value` to a writer that never fails can't fail.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// Maximum length of a bridge's optional display name or icon slug, in characters.
pub const MAX_BRIDGE_META_CHARS: usize = 64;

/// The bridge, for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BridgeInfo {
    #[schemars(length(max = 100))]
    pub name: String,
    #[schemars(length(max = 100))]
    pub version: String,
    /// Optional human-facing display name (e.g. `"GitLab"`, `"Slack"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64))]
    pub display_name: Option<String>,
    /// Optional Lucide icon slug matching `^[a-z][a-z0-9-]*$` (e.g. `"git-merge"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64))]
    pub icon: Option<String>,
}

impl BridgeInfo {
    /// Checks optional display metadata, returning problems rooted at `bridge.*`.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if let Some(display_name) = &self.display_name {
            if let Some(why) = short_text_problem(display_name, MAX_BRIDGE_META_CHARS) {
                problems.push(Problem::new("bridge.display_name", why));
            } else if display_name.trim().is_empty() {
                problems.push(Problem::new("bridge.display_name", "must not be empty"));
            }
        }
        if let Some(icon) = &self.icon
            && !is_valid_icon_slug(icon)
        {
            problems.push(Problem::new(
                "bridge.icon",
                format!(
                    "must be 1 to {MAX_BRIDGE_META_CHARS} ASCII characters matching \
                     ^[a-z][a-z0-9-]*$"
                ),
            ));
        }
        problems
    }
}

fn is_valid_icon_slug(icon: &str) -> bool {
    let bytes = icon.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_BRIDGE_META_CHARS {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Who actions are performed as: the source's user id, handle and display name. The app shows
/// it on every card, and the daemon uses it to recognise the user's own activity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Account {
    pub id: OpaqueId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 100))]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 100))]
    pub display_name: Option<String>,
}

/// One thing a bridge watches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Scope {
    pub id: ScopeId,
    #[schemars(length(max = 100))]
    pub label: String,
    /// Free-form: `channel`, `search`, `project`, `queue`, …
    #[schemars(length(max = 100))]
    pub kind: String,
    /// How often it is scanned. `null` means on events only, which is never counted as stale.
    #[serde(default)]
    pub interval_seconds: Option<u32>,
}

/// An action kind a bridge performs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionKindDecl {
    pub kind: ActionKind,
    #[schemars(length(max = 100))]
    pub label: String,
    /// Optional description of what this action does, for agents and the UI (at most 300 chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 300))]
    pub description: Option<String>,
    /// A JSON Schema for the payload; `null` for a standard kind, whose schema is SPEC's.
    #[serde(default)]
    pub payload_schema: Option<Value>,
    /// The preconditions the bridge checks for this kind (SPEC §12.4); at most 20.
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub preconditions: Bounded<PreconditionName, MAX_PRECONDITIONS>,
}

/// A request kind a bridge answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestKindDecl {
    pub kind: RequestKind,
    /// A few words the app shows for what the bridge answers: "Search pages".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 100))]
    pub label: Option<String>,
    /// Optional description of what this request reads, for agents and the UI (at most 300 chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 300))]
    pub description: Option<String>,
    /// Whether this request may read sensitive or high-volume data and warrants asking the person
    /// before an agent invokes it.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_schema: Option<Value>,
}

/// An open precondition a bridge declares and evaluates (SPEC §8.1, §12.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreconditionDecl {
    /// System-prefixed precondition name (`<system>.<slug>`, e.g. `gitlab.head_sha`).
    pub name: PreconditionName,
    /// Action kinds this precondition applies to. Empty is allowed for cross-bridge preconditions.
    #[serde(
        default,
        rename = "for",
        deserialize_with = "or_default",
        skip_serializing_if = "Bounded::is_empty"
    )]
    #[schemars(transform = allow_null)]
    pub for_actions: Bounded<ActionKind, MAX_KINDS>,
    /// Optional JSON Schema or parameter shape description for this precondition's value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// Human-readable sentence shown on approval cards (at most 300 characters).
    #[schemars(length(max = 300))]
    pub about: String,
    /// When true, the daemon attaches this precondition automatically and agents cannot remove it.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(with = "Option<bool>")]
    pub default: bool,
}

fn is_valid_precondition_suffix(suffix: &str) -> bool {
    let bytes = suffix.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HelloLimits {
    /// How many daemon calls the bridge accepts at once; 4 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_flight: Option<u32>,
    /// The longest window that one `history` request takes, in seconds; a day when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_seconds: Option<u32>,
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
    /// Kept as at most 300 characters, without those that hide or reorder text: the daemon
    /// cleans and cuts it as it reads it (SPEC §8.5).
    #[serde(
        default,
        deserialize_with = "cleaned_message",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(length(max = 300))]
    pub message: Option<String>,
    /// When the condition is expected to end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

/// `GET /v1/health` (SPEC §9.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Health {
    pub state: BridgeState,
    /// Cleaned and cut to 300 characters as it is read, as status's is (SPEC §9.1).
    #[serde(
        default,
        deserialize_with = "cleaned_message",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(length(max = 300))]
    pub message: Option<String>,
    /// Cleaned and cut to 100 characters as it is read.
    #[serde(
        default,
        deserialize_with = "cleaned_version",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(length(max = 100))]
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
    fn history_seconds_are_those_of_a_bridge_that_declares_history() {
        let read = |kinds: Value, limits: Value| {
            let mut value = hello();
            value["request_kinds"] = kinds;
            value["limits"] = limits;
            from_value::<Hello>(value).unwrap().history_seconds()
        };
        let without = json!([{"kind": "scan"}, {"kind": "test.ping"}]);
        let with = json!([{"kind": "history"}, {"kind": "test.ping"}]);
        assert_eq!(read(without, json!({"history_seconds": 60})), None);
        assert_eq!(
            read(with.clone(), json!({"history_seconds": 604_800})),
            Some(604_800)
        );
        assert_eq!(
            read(with.clone(), json!({"max_in_flight": 2})),
            Some(86_400)
        );
        assert_eq!(read(with, Value::Null), Some(86_400));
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
                "action_kinds[1].payload_schema",
                "action_kinds[2].kind",
                "request_kinds[1].kind",
                "settings_schema",
            ]
        );
    }

    /// Publishing a branch is the daemon's own action: a bridge declaring it is refused, even
    /// with a schema, and no other kind is touched.
    #[test]
    fn a_bridge_never_declares_git_push() {
        let mut value = hello();
        value["action_kinds"] = json!([
            {"kind": "test.echo", "label": "Test"},
            {"kind": "git.push", "label": "Push", "payload_schema": {"type": "object"}},
            {"kind": "change.open", "label": "Open", "preconditions": ["exists"]}
        ]);
        let problems = from_value::<Hello>(value).unwrap().check();
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["action_kinds[1].kind"]);
        assert!(problems[0].message.contains("git.push"));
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

    fn problems(value: Value) -> Vec<(String, String)> {
        from_value::<Hello>(value)
            .unwrap()
            .check()
            .into_iter()
            .map(|p| (p.path, p.message))
            .collect()
    }

    #[test]
    fn each_short_text_is_bounded_and_shows_nothing_hidden_at_its_path() {
        let paths = [
            "bridge.name",
            "bridge.version",
            "account.name",
            "account.display_name",
            "scopes[0].label",
            "scopes[0].kind",
            "action_kinds[0].label",
            "request_kinds[0].label",
        ];
        let with = |text: &str| {
            let mut value = hello();
            value["bridge"] = json!({"name": text, "version": text});
            value["account"] = json!({"id": "U1", "name": text, "display_name": text});
            value["scopes"] = json!([{"id": "a", "label": text, "kind": text}]);
            value["action_kinds"][0]["label"] = json!(text);
            value["request_kinds"][0]["label"] = json!(text);
            value
        };
        assert_eq!(problems(with(&"é".repeat(100))), []);
        let over = problems(with(&"é".repeat(101)));
        assert_eq!(over.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), paths);
        assert!(
            over.iter().all(|p| p.1 == "101 characters; at most 100"),
            "{over:?}"
        );
        for hidden in [
            "\u{202e}",
            "\u{2028}",
            "\u{2029}",
            "\u{200b}",
            "\u{7}",
            "\u{e0041}",
        ] {
            let found = problems(with(&format!("Pay{hidden}ments")));
            assert_eq!(found.len(), paths.len(), "{hidden:?}: {found:?}");
            assert!(
                found.iter().all(|p| p.1.starts_with("holds U+")),
                "{found:?}"
            );
        }
    }

    #[test]
    fn hello_s_message_is_bounded_at_300_and_refused_past_it() {
        let mut value = hello();
        value["message"] = json!("m".repeat(300));
        assert_eq!(problems(value.clone()), []);
        value["message"] = json!("m".repeat(301));
        assert_eq!(
            problems(value.clone()),
            [(
                "message".to_owned(),
                "301 characters; at most 300".to_owned()
            )]
        );
        value["message"] = json!("Set the \u{202e}token");
        assert_eq!(problems(value)[0].0, "message");
    }

    #[test]
    fn each_list_of_kinds_holds_at_most_100_and_preconditions_20() {
        for (field, item) in [
            ("event_kinds", json!("message.dm")),
            ("action_kinds", json!({"kind": "test.echo", "label": "T"})),
            ("request_kinds", json!({"kind": "test.ping"})),
        ] {
            let mut value = hello();
            value[field] = json!(vec![item.clone(); 100]);
            assert!(from_value::<Hello>(value.clone()).is_ok(), "{field}");
            value[field] = json!(vec![item; 101]);
            let err = from_value::<Hello>(value).unwrap_err();
            assert_eq!(
                (err.code, err.field.as_deref()),
                (ErrorCode::TooLarge, Some(field))
            );
        }
        let mut value = hello();
        value["action_kinds"][0]["preconditions"] = json!(vec!["thread_exists"; 20]);
        assert!(from_value::<Hello>(value.clone()).is_ok());
        value["action_kinds"][0]["preconditions"] = json!(vec!["thread_exists"; 21]);
        let err = from_value::<Hello>(value).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::TooLarge, Some("action_kinds[0].preconditions"))
        );
    }

    /// A hello whose schemas come to `bytes` exactly: a settings schema of string properties,
    /// and a payload schema whose title makes up the rest.
    fn with_schemas(bytes: usize) -> Value {
        let properties: serde_json::Map<String, Value> = (0..8000)
            .map(|i| (format!("p{i:05}"), json!({"type": "string"})))
            .collect();
        let settings = json!({"type": "object", "properties": properties});
        let empty = json!({"type": "object", "title": ""});
        let pad = bytes - json_bytes(&settings) - json_bytes(&empty);
        let mut value = hello();
        value["settings_schema"] = settings;
        value["action_kinds"][0]["payload_schema"] =
            json!({"type": "object", "title": "x".repeat(pad)});
        value
    }

    #[test]
    fn the_schemas_together_are_bounded_at_256_kib_and_named_where_they_pass_it() {
        let at = from_value::<Hello>(with_schemas(MAX_HELLO_SCHEMA_BYTES)).unwrap();
        assert_eq!(at.schema_bytes(), MAX_HELLO_SCHEMA_BYTES);
        assert_eq!(at.check(), []);
        let past = from_value::<Hello>(with_schemas(MAX_HELLO_SCHEMA_BYTES + 1)).unwrap();
        assert_eq!(past.schema_bytes(), MAX_HELLO_SCHEMA_BYTES + 1);
        let found: Vec<_> = past
            .check()
            .into_iter()
            .map(|p| (p.path, p.message))
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "action_kinds[0].payload_schema");
        assert!(
            found[0]
                .1
                .starts_with("the hello's schemas hold 262145 bytes together; at most 262144"),
            "{found:?}"
        );
    }

    #[test]
    fn a_runtime_message_is_cleaned_as_it_is_read() {
        let raw = format!("Rate-limited \u{202e}{}", "z".repeat(400));
        let value = json!({"state": "degraded", "message": raw});
        let status: StatusPush = from_value(value.clone()).unwrap();
        let health: Health = from_value(value).unwrap();
        for message in [status.message.unwrap(), health.message.unwrap()] {
            assert_eq!(message.chars().count(), 300);
            assert!(message.starts_with("Rate-limited zz") && message.ends_with("z…"));
        }
        let health: Health =
            from_value(json!({"state": "ok", "version": format!("1.{}\u{2028}", "9".repeat(200))}))
                .unwrap();
        assert_eq!(health.version.unwrap().chars().count(), 100);
        let kept: Health = from_value(json!({"state": "ok", "message": "m".repeat(300)})).unwrap();
        assert_eq!(kept.message.unwrap(), "m".repeat(300));
    }

    mod cleaned_texts {
        use proptest::prelude::*;

        use super::*;
        use crate::text::{ESCAPED, cleaned};

        /// A character of each class SPEC §8.1 refuses, each range of [`ESCAPED`] reached;
        /// line breaks; and the ordinary text they sit in: letters, spaces, CJK, an emoji, a
        /// combining mark and "…".
        fn a_char() -> impl Strategy<Value = char> {
            let refused = (0..ESCAPED.len()).prop_flat_map(|i| {
                let (lo, hi) = ESCAPED[i];
                (lo..=hi).prop_filter_map("a scalar value", char::from_u32)
            });
            prop_oneof![
                3 => refused,
                1 => prop::sample::select(vec![
                    '\n', '\r', '\t', '\u{85}', '\u{2028}', '\u{2029}', '\u{202e}', '\u{2066}',
                    '\u{200b}', '\u{feff}', '\u{e0041}',
                ]),
                4 => prop::sample::select(vec![
                    'a', 'Z', '7', ' ', ' ', '#', '-', '…', '日', '本', '🦀', '\u{301}', 'é', '\u{3000}',
                ]),
                1 => any::<char>(),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(2048))]

            /// What the SDK cleans a remote's text into is never what the daemon refuses: a
            /// scope's label and the account's names, cleaned to 100 characters, pass
            /// [`Hello::check`] itself.
            #[test]
            fn a_cleaned_label_always_passes_the_hellos_check(
                chars in prop::collection::vec(a_char(), 0..320),
            ) {
                let raw: String = chars.into_iter().collect();
                let text = cleaned(&raw, MAX_LABEL_CHARS);
                let mut value = hello();
                value["scopes"] = json!([{"id": "c", "label": text, "kind": "channel"}]);
                value["account"] = json!({"id": "u", "name": text, "display_name": text});
                let parsed: Hello = crate::error::from_value(value).unwrap();
                let problems = parsed.check();
                prop_assert!(problems.is_empty(), "{raw:?} cleaned to {text:?}: {problems:?}");
            }
        }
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

    #[test]
    fn bridge_display_name_and_icon_are_optional_validated_and_exposed_in_hello_facts() {
        // Legacy hello without display_name/icon stays valid and omits both keys.
        let legacy: Hello = from_value(hello()).unwrap();
        assert_eq!(legacy.bridge.display_name, None);
        assert_eq!(legacy.bridge.icon, None);
        assert!(legacy.check().is_empty());
        let legacy_wire = serde_json::to_value(&legacy).unwrap();
        assert!(legacy_wire["bridge"].get("display_name").is_none());
        assert!(legacy_wire["bridge"].get("icon").is_none());
        let legacy_facts =
            crate::local_api::HelloFacts::from_hello(&legacy, jiff::Timestamp::UNIX_EPOCH.into());
        assert_eq!(legacy_facts.display_name, None);
        assert_eq!(legacy_facts.icon, None);

        // Valid display_name and icon round-trip and propagate into HelloFacts.
        let mut rich = hello();
        rich["bridge"]["display_name"] = json!("GitLab");
        rich["bridge"]["icon"] = json!("git-merge");
        let parsed: Hello = from_value(rich.clone()).unwrap();
        assert!(parsed.check().is_empty());
        assert_eq!(parsed.bridge.display_name.as_deref(), Some("GitLab"));
        assert_eq!(parsed.bridge.icon.as_deref(), Some("git-merge"));
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["bridge"],
            rich["bridge"]
        );
        let facts =
            crate::local_api::HelloFacts::from_hello(&parsed, jiff::Timestamp::UNIX_EPOCH.into());
        assert_eq!(facts.display_name.as_deref(), Some("GitLab"));
        assert_eq!(facts.icon.as_deref(), Some("git-merge"));

        // Max-length display_name (64 chars) and icon (64 ASCII chars) pass.
        let mut at_max = hello();
        at_max["bridge"]["display_name"] = json!("é".repeat(MAX_BRIDGE_META_CHARS));
        at_max["bridge"]["icon"] = json!(format!("a{}", "-0".repeat(31)) + "z");
        assert_eq!(
            at_max["bridge"]["icon"].as_str().unwrap().len(),
            MAX_BRIDGE_META_CHARS
        );
        assert!(from_value::<Hello>(at_max).unwrap().check().is_empty());

        // Invalid display_name cases: empty, whitespace-only, >64 chars, control/bidi/line-break.
        for bad_name in [
            "".to_owned(),
            "   ".to_owned(),
            "é".repeat(MAX_BRIDGE_META_CHARS + 1),
            "Git\nLab".to_owned(),
            "Git\u{202e}Lab".to_owned(),
            "Git\u{200b}Lab".to_owned(),
            "Git\u{0007}Lab".to_owned(),
        ] {
            let mut value = hello();
            value["bridge"]["display_name"] = json!(bad_name);
            let found: Vec<String> = from_value::<Hello>(value)
                .unwrap()
                .check()
                .into_iter()
                .map(|p| p.path)
                .collect();
            assert_eq!(found, ["bridge.display_name"], "{bad_name:?}");
        }

        // Invalid icon slugs: empty, uppercase, leading digit/dash, underscore, space, >64, non-ASCII.
        for bad_icon in [
            "".to_owned(),
            "Git-merge".to_owned(),
            "1icon".to_owned(),
            "-icon".to_owned(),
            "git_merge".to_owned(),
            "git merge".to_owned(),
            "a".repeat(MAX_BRIDGE_META_CHARS + 1),
            "café".to_owned(),
        ] {
            let mut value = hello();
            value["bridge"]["icon"] = json!(bad_icon);
            let found: Vec<String> = from_value::<Hello>(value)
                .unwrap()
                .check()
                .into_iter()
                .map(|p| p.path)
                .collect();
            assert_eq!(found, ["bridge.icon"], "{bad_icon:?}");
        }
    }

    #[test]
    fn action_and_request_descriptions_and_sensitive_flag_validate_and_propagate() {
        let mut value = hello();
        value["action_kinds"] = json!([{
            "kind": "test.echo",
            "label": "Test",
            "description": "Echo back a test payload.",
            "payload_schema": {"type": "object"},
            "preconditions": []
        }]);
        value["request_kinds"] = json!([
            {
                "kind": "search",
                "label": "Search logs with SPL",
                "description": "Run an SPL search over a time window",
                "sensitive": true,
                "params_schema": {"type": "object"}
            },
            {"kind": "test.ping"}
        ]);
        let parsed: Hello = from_value(value.clone()).unwrap();
        assert!(parsed.check().is_empty());
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["request_kinds"],
            value["request_kinds"]
        );

        let facts =
            crate::local_api::HelloFacts::from_hello(&parsed, jiff::Timestamp::UNIX_EPOCH.into());
        assert_eq!(
            facts.action_kinds[0].description.as_deref(),
            Some("Echo back a test payload.")
        );
        assert_eq!(
            facts.action_kinds[0].payload_schema,
            Some(json!({"type": "object"}))
        );
        assert_eq!(
            facts.request_kinds[0].description.as_deref(),
            Some("Run an SPL search over a time window")
        );
        assert!(facts.request_kinds[0].sensitive);
        assert_eq!(
            facts.request_kinds[0].params_schema,
            Some(json!({"type": "object"}))
        );
        assert!(!facts.request_kinds[1].sensitive);
        assert_eq!(facts.request_kinds[1].description, None);

        // Over-long or unsafe descriptions are rejected at their exact paths.
        let mut bad = value;
        bad["action_kinds"][0]["description"] = json!("a".repeat(MAX_MESSAGE_CHARS + 1));
        bad["request_kinds"][0]["description"] = json!("Run \u{202e}SPL");
        let found: Vec<String> = from_value::<Hello>(bad)
            .unwrap()
            .check()
            .into_iter()
            .map(|p| p.path)
            .collect();
        assert_eq!(
            found,
            [
                "action_kinds[0].description",
                "request_kinds[0].description"
            ]
        );
    }

    #[test]
    fn open_precondition_declarations_validate_and_propagate_to_hello_facts() {
        let mut value = hello();
        value["action_kinds"] = json!([
            {
                "kind": "message.reply",
                "label": "Reply",
                "preconditions": ["exists", "slack.thread_quiet_since"]
            },
            {"kind": "test.echo", "label": "Test", "preconditions": []}
        ]);
        value["preconditions"] = json!([
            {
                "name": "slack.exists",
                "for": ["message.reply"],
                "about": "The target message still exists.",
                "default": true
            },
            {
                "name": "slack.thread_quiet_since",
                "params": {"type": "object", "properties": {"since": {"type": "string"}}},
                "about": "No new replies in this thread since drafting."
            }
        ]);
        let parsed: Hello = from_value(value.clone()).unwrap();
        assert!(parsed.check().is_empty(), "{:?}", parsed.check());
        assert_eq!(parsed.preconditions.len(), 2);
        assert!(parsed.preconditions[0].default);
        assert!(!parsed.preconditions[1].default);
        assert!(parsed.preconditions[1].for_actions.is_empty());

        let facts =
            crate::local_api::HelloFacts::from_hello(&parsed, jiff::Timestamp::UNIX_EPOCH.into());
        assert_eq!(facts.preconditions, parsed.preconditions.to_vec());

        // Invalid declarations: bad prefix, duplicate name, empty/unsafe about, unknown action in `for`.
        let mut bad = value;
        bad["preconditions"] = json!([
            {
                "name": "gitlab.head_sha",
                "for": ["ticket.comment"],
                "about": "   "
            },
            {
                "name": "slack.ok",
                "about": "Valid first"
            },
            {
                "name": "slack.ok",
                "about": "Bad\u{202e}about"
            },
            {
                "name": "slack.BadCap",
                "about": "Bad suffix"
            }
        ]);
        let found: Vec<String> = from_value::<Hello>(bad)
            .unwrap()
            .check()
            .into_iter()
            .map(|p| p.path)
            .collect();
        assert_eq!(
            found,
            [
                "preconditions[0].name",
                "preconditions[0].about",
                "preconditions[0].for[0]",
                "preconditions[2].name",
                "preconditions[2].about",
                "preconditions[3].name",
            ]
        );

        // `params` counts toward `MAX_HELLO_SCHEMA_BYTES`.
        let mut huge = hello();
        huge["preconditions"] = json!([{
            "name": "slack.huge",
            "params": {"type": "object", "title": "x".repeat(MAX_HELLO_SCHEMA_BYTES + 1)},
            "about": "Huge schema"
        }]);
        let found: Vec<String> = from_value::<Hello>(huge)
            .unwrap()
            .check()
            .into_iter()
            .map(|p| p.path)
            .collect();
        assert_eq!(found, ["preconditions[0].params"]);
    }
}
