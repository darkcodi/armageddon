//! A scenario: one bridge's story, read from TOML (`fixtures/scenarios/README.md` describes the
//! format), checked whole, and resolved into the [`Story`] the mock plays.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use armageddon_proto::hello::{Account, Scope};
use armageddon_proto::requests::ChangeDiffResult;
use armageddon_proto::vocab::{ActionKind, EventKind, Precondition, RequestKind};
use armageddon_proto::{ErrorCode, ErrorDetail, Event, Ref, ScanStatus, ScopeId, Timestamp};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::outcome::Outcome;

/// The scenarios built in, by name: `--scenario slack`.
pub const NAMES: [&str; 5] = ["slack", "jira", "gitlab", "splunk", "confluence"];

/// The built-in scenarios, compiled in so `--scenario slack` works from any folder.
const BUILT_IN: [(&str, &str); 5] = [
    (
        "slack",
        include_str!("../../../fixtures/scenarios/slack.toml"),
    ),
    (
        "jira",
        include_str!("../../../fixtures/scenarios/jira.toml"),
    ),
    (
        "gitlab",
        include_str!("../../../fixtures/scenarios/gitlab.toml"),
    ),
    (
        "splunk",
        include_str!("../../../fixtures/scenarios/splunk.toml"),
    ),
    (
        "confluence",
        include_str!("../../../fixtures/scenarios/confluence.toml"),
    ),
];

/// Why a scenario can't be played.
#[derive(Debug, thiserror::Error)]
pub enum ScenarioError {
    #[error("there is no scenario {0}: the built-in ones are {list}", list = NAMES.join(", "))]
    Unknown(String),
    #[error("{path}: {error}", path = .0.display(), error = .1)]
    Io(PathBuf, std::io::Error),
    /// The text isn't TOML, or doesn't have the scenario's shape.
    #[error("{0}")]
    Toml(String),
    /// A value at `path` the scenario can't use.
    #[error("{path}: {message}")]
    Invalid { path: String, message: String },
}

/// A value of the wrong shape, at its path: "bridge.colour: unknown field; it has name, …".
/// The path ends in the field itself; `.` is the file as a whole.
fn shape_error(path: &str, message: &str) -> ScenarioError {
    if path == "." {
        return ScenarioError::Toml(message.to_owned());
    }
    // serde's words for a field not in the struct, as every deserializer gives them.
    let fields = message
        .strip_prefix("unknown field `")
        .and_then(|rest| rest.split_once("`, "))
        .map(|(_, expected)| {
            expected
                .strip_prefix("expected one of ")
                .or_else(|| expected.strip_prefix("expected "))
                .unwrap_or(expected)
                .replace('`', "")
        });
    match fields {
        Some(names) => invalid(path, format!("unknown field; it has {names}")),
        None => invalid(path, message),
    }
}

/// FNV-1a, 64-bit: a hash that is the same in every build, for knowing a scenario's text again.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn invalid(path: impl Into<String>, message: impl Into<String>) -> ScenarioError {
    ScenarioError::Invalid {
        path: path.into(),
        message: message.into(),
    }
}

/// The settings a scenario starts with.
#[derive(Clone, Debug)]
pub(crate) struct StartingDef {
    pub(crate) revision: u64,
    pub(crate) values: serde_json::Map<String, Value>,
    pub(crate) secrets: BTreeMap<String, String>,
}

/// A checked scenario, ready to play.
#[derive(Clone, Debug)]
pub struct Scenario(pub(crate) Arc<Story>);

impl Scenario {
    /// A built-in scenario, by name (see [`NAMES`]).
    pub fn named(name: &str) -> Result<Self, ScenarioError> {
        let (_, text) = BUILT_IN
            .iter()
            .find(|(n, _)| *n == name)
            .ok_or_else(|| ScenarioError::Unknown(name.to_owned()))?;
        Self::parse_as(text, (*name).to_owned(), None)
    }

    /// A scenario in a file of its own.
    pub fn read(path: &Path) -> Result<Self, ScenarioError> {
        let text =
            std::fs::read_to_string(path).map_err(|e| ScenarioError::Io(path.to_owned(), e))?;
        // Where it is, whatever way it was named, so a state folder can say which file.
        let file = std::fs::canonicalize(path)
            .or_else(|_| std::path::absolute(path))
            .unwrap_or_else(|_| path.to_owned());
        Self::parse_as(
            &text,
            format!("file:{:016x}", fnv1a(text.as_bytes())),
            Some(file),
        )
    }

    /// `NAME` of a built-in scenario, or else the path of one.
    pub fn find(name_or_path: &str) -> Result<Self, ScenarioError> {
        if NAMES.contains(&name_or_path) {
            Self::named(name_or_path)
        } else if name_or_path.contains('/') || name_or_path.ends_with(".toml") {
            Self::read(Path::new(name_or_path))
        } else {
            Err(ScenarioError::Unknown(name_or_path.to_owned()))
        }
    }

    /// A scenario given as text. It is known by its text's hash, so a state folder keeps the
    /// story it began with.
    pub fn parse(text: &str) -> Result<Self, ScenarioError> {
        Self::parse_as(text, format!("text:{:016x}", fnv1a(text.as_bytes())), None)
    }

    fn parse_as(text: &str, id: String, file: Option<PathBuf>) -> Result<Self, ScenarioError> {
        // TOML's own mistakes keep the parser's words, lines and all; the scenario's shape is
        // checked after, so a mistake in it is told at its path.
        let table: toml::Table = text
            .parse()
            .map_err(|e: toml::de::Error| ScenarioError::Toml(e.to_string()))?;
        let raw: Raw =
            serde_path_to_error::deserialize(toml::Value::Table(table)).map_err(|e| {
                let path = e.path().to_string();
                let message = e.into_inner().message().to_owned();
                shape_error(&path, &message)
            })?;
        let mut story = Story::resolve(raw, id)?;
        story.file = file;
        Ok(Self(Arc::new(story)))
    }

    /// What the scenario is known by in a state folder: a built-in one's name, or its text's
    /// hash.
    pub fn id(&self) -> &str {
        &self.0.id
    }

    /// The file it was read from, in full; `None` for a built-in one.
    pub fn file(&self) -> Option<&Path> {
        self.0.file.as_deref()
    }

    /// The story's now: what its times are written against.
    pub fn now(&self) -> Timestamp {
        self.0.now
    }

    /// `text` as a time of the story: `HH:MM[:SS]` on its day, `-Nd HH:MM` days before, or
    /// RFC 3339.
    pub fn time(&self, text: &str) -> Result<Timestamp, String> {
        time(text, self.0.now)
    }

    /// The action kinds it declares, `test.echo` among them.
    pub fn action_kinds(&self) -> impl Iterator<Item = &str> {
        self.0.actions.iter().map(|a| a.kind.as_str())
    }

    /// The bridge's own name, as hello gives it.
    /// Whether the story holds `r#ref`: an event's id, an object's ref, or the ref of a place
    /// its events are in.
    pub fn holds(&self, r#ref: &str) -> bool {
        self.0.objects.contains_key(r#ref)
            || self.0.events.iter().any(|e| {
                e.id == r#ref
                    || e.body
                        .get("location")
                        .and_then(|l| l.get("ref"))
                        .is_some_and(|l| l == r#ref)
            })
    }

    pub fn bridge_name(&self) -> &str {
        &self.0.name
    }
}

// ---- The TOML, as written ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    now: String,
    history: Option<String>,
    bridge: RawBridge,
    settings: RawSettings,
    health: Option<RawHealth>,
    #[serde(default)]
    action: Vec<RawAction>,
    #[serde(default)]
    scope: Vec<RawScope>,
    #[serde(default)]
    people: BTreeMap<String, RawPerson>,
    #[serde(default)]
    locations: BTreeMap<String, RawLocation>,
    #[serde(default)]
    event: Vec<RawEvent>,
    #[serde(default)]
    object: Vec<RawObject>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBridge {
    name: String,
    version: String,
    system: String,
    account: Option<RawPerson>,
    event_kinds: Vec<String>,
    #[serde(default)]
    requests: Vec<RawRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRequest {
    kind: String,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettings {
    schema: Value,
    #[serde(default)]
    needs: Vec<String>,
    needs_message: Option<String>,
    /// What the bridge says of a value outside its property's `minimum` or `maximum`.
    #[serde(default)]
    out_of_range: BTreeMap<String, String>,
    /// The values whose change takes a restart (SPEC §9.3).
    #[serde(default)]
    restart_required: Vec<String>,
    /// The revision the starting settings are at (`r<revision>`); 1 when only values or secrets
    /// are given.
    revision: Option<u64>,
    /// The values it starts with on a fresh state folder.
    #[serde(default)]
    values: serde_json::Map<String, Value>,
    /// The secrets it starts with set: test values, never real ones.
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHealth {
    message: String,
    until: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    kind: String,
    label: String,
    #[serde(default)]
    preconditions: Vec<String>,
    outcome: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScope {
    id: String,
    label: String,
    kind: String,
    every: Option<String>,
    #[serde(default)]
    history: Vec<RawSegment>,
    live: Option<RawLive>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSegment {
    until: Option<String>,
    gap_until: Option<String>,
    status: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLive {
    from: String,
    until: Option<String>,
    status: String,
    error: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPerson {
    id: String,
    name: Option<String>,
    display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLocation {
    #[serde(rename = "ref")]
    r#ref: String,
    label: Option<String>,
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEvent {
    id: String,
    kind: String,
    #[serde(rename = "in")]
    scopes: Vec<String>,
    at: String,
    by: Option<String>,
    subject: Option<String>,
    subject_title: Option<String>,
    title: Option<String>,
    text: Option<String>,
    text_format: Option<String>,
    location: Option<String>,
    url: Option<String>,
    #[serde(default)]
    refs: Vec<String>,
    #[serde(default)]
    mentions_me: bool,
    #[serde(default)]
    fields: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawObject {
    #[serde(rename = "ref")]
    r#ref: String,
    scope: Option<String>,
    title: Option<String>,
    url: Option<String>,
    text: Option<String>,
    text_format: Option<String>,
    #[serde(default)]
    fields: Map<String, Value>,
    diff: Option<Value>,
}

// ---- The story, resolved ----

/// A scenario with every time, name and reference resolved, and every event checked to be a
/// valid SPEC §10 event in each of its scopes.
#[derive(Debug)]
pub(crate) struct Story {
    /// What it is known by: see [`Scenario::id`].
    pub(crate) id: String,
    /// The file it was read from, in full; `None` for a built-in one or text.
    pub(crate) file: Option<PathBuf>,
    pub(crate) now: Timestamp,
    /// How far back the first start's history begins.
    pub(crate) history: SignedDuration,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) system: String,
    pub(crate) account: Option<Account>,
    pub(crate) event_kinds: Vec<String>,
    pub(crate) requests: Vec<(String, Option<String>)>,
    pub(crate) actions: Vec<ActionDef>,
    pub(crate) schema: Value,
    pub(crate) needs: Vec<String>,
    pub(crate) needs_message: String,
    pub(crate) out_of_range: BTreeMap<String, String>,
    pub(crate) restart_required: Vec<String>,
    /// The settings it starts with on a fresh state folder: revision, values and secrets.
    pub(crate) starting: Option<StartingDef>,
    pub(crate) health: Option<HealthDef>,
    pub(crate) scopes: Vec<ScopeDef>,
    pub(crate) events: Vec<Item>,
    pub(crate) objects: BTreeMap<String, ObjectDef>,
}

#[derive(Debug)]
pub(crate) struct ActionDef {
    pub(crate) kind: String,
    pub(crate) label: String,
    pub(crate) preconditions: Vec<String>,
    pub(crate) outcome: Outcome,
}

#[derive(Debug)]
pub(crate) struct HealthDef {
    pub(crate) message: String,
    pub(crate) until: Option<Timestamp>,
}

#[derive(Debug)]
pub(crate) struct ScopeDef {
    pub(crate) scope: Scope,
    pub(crate) history: Vec<Segment>,
    pub(crate) live: Option<Live>,
}

/// A span of the first start's history, up to `until`.
#[derive(Debug)]
pub(crate) struct Segment {
    pub(crate) until: Timestamp,
    /// `None`: nothing is reported for the span (a gap).
    pub(crate) reported: Option<(ScanStatus, Option<ErrorDetail>)>,
}

/// How live scans of windows reaching into `[from, until)` end.
#[derive(Debug)]
pub(crate) struct Live {
    pub(crate) from: Timestamp,
    pub(crate) until: Option<Timestamp>,
    pub(crate) status: ScanStatus,
    pub(crate) error: ErrorDetail,
}

/// One happening: an event in each of its scopes, at a story time. Those the mock's actions
/// add are kept in its world.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) scopes: Vec<String>,
    /// When it happened, in story time.
    pub(crate) at: Timestamp,
    /// The rest of the event: everything but its times and scope.
    pub(crate) body: Map<String, Value>,
}

impl Item {
    /// The event as `scope` reports it, at real times `occurred_at` and `observed_at`.
    pub(crate) fn event(
        &self,
        scope: &str,
        occurred_at: Timestamp,
        observed_at: Timestamp,
    ) -> Result<Event, String> {
        let mut body = self.body.clone();
        body.insert("occurred_at".into(), json!(occurred_at));
        body.insert("observed_at".into(), json!(observed_at.max(occurred_at)));
        body.insert("scope".into(), json!(scope));
        serde_json::from_value(Value::Object(body)).map_err(|e| e.to_string())
    }

    pub(crate) fn subject(&self) -> &str {
        self.body
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or(&self.id)
    }

    pub(crate) fn actor_id(&self) -> Option<&str> {
        self.body.get("actor")?.get("id")?.as_str()
    }
}

/// What `object` and `change.diff` answer, and preconditions read.
#[derive(Clone, Debug)]
pub(crate) struct ObjectDef {
    pub(crate) scope: Option<String>,
    /// `ref`, `title`, `url`, `text`, `text_format` and `fields`.
    pub(crate) body: Map<String, Value>,
    pub(crate) diff: Option<Value>,
}

impl Story {
    fn resolve(raw: Raw, id: String) -> Result<Self, ScenarioError> {
        let now = Timestamp::parse(&raw.now).map_err(|e| invalid("now", e.to_string()))?;
        let history = match &raw.history {
            Some(text) => duration(text).map_err(|e| invalid("history", e))?,
            None => SignedDuration::from_hours(24),
        };
        let time = |path: &str, text: &str| time(text, now).map_err(|e| invalid(path, e));

        let bridge = &raw.bridge;
        armageddon_proto::System::try_from(bridge.system.as_str())
            .map_err(|e| invalid("bridge.system", e.to_string()))?;
        for (i, kind) in bridge.event_kinds.iter().enumerate() {
            EventKind::try_from(kind.as_str())
                .map_err(|e| invalid(format!("bridge.event_kinds[{i}]"), e.to_string()))?;
        }
        for (i, request) in bridge.requests.iter().enumerate() {
            RequestKind::try_from(request.kind.as_str())
                .map_err(|e| invalid(format!("bridge.requests[{i}].kind"), e.to_string()))?;
        }
        let account = bridge
            .account
            .as_ref()
            .map(|a| person(a).map_err(|e| invalid("bridge.account", e)))
            .transpose()?;

        let mut actions = Vec::new();
        for (i, action) in raw.action.iter().enumerate() {
            let path = format!("action[{i}]");
            let kind = ActionKind::try_from(action.kind.as_str())
                .map_err(|e| invalid(format!("{path}.kind"), e.to_string()))?;
            // Only what the mock checks; for a standard kind, only what SPEC §15.2 lists for
            // it, as the daemon checks at hello.
            for (j, name) in action.preconditions.iter().enumerate() {
                let at = || format!("{path}.preconditions[{j}]");
                let known = Precondition::ALL
                    .into_iter()
                    .find(|p| p.as_str() == name)
                    .ok_or_else(|| {
                        let names: Vec<&str> =
                            Precondition::ALL.iter().map(|p| p.as_str()).collect();
                        invalid(
                            at(),
                            format!(
                                "{name} isn't a precondition the mock checks: it checks {}",
                                names.join(", ")
                            ),
                        )
                    })?;
                if let Some(standard) = kind.standard()
                    && !standard.preconditions().contains(&known)
                {
                    let allowed: Vec<&str> = standard
                        .preconditions()
                        .iter()
                        .map(|p| p.as_str())
                        .collect();
                    let allowed = if allowed.is_empty() {
                        "none".to_owned()
                    } else {
                        allowed.join(", ")
                    };
                    return Err(invalid(
                        at(),
                        format!(
                            "SPEC §15.2 doesn't list {name} for {}: it lists {allowed}",
                            action.kind
                        ),
                    ));
                }
            }
            let outcome = match &action.outcome {
                Some(text) => text
                    .parse()
                    .map_err(|e: String| invalid(format!("{path}.outcome"), e))?,
                None => Outcome::Succeeded,
            };
            actions.push(ActionDef {
                kind: action.kind.clone(),
                label: action.label.clone(),
                preconditions: action.preconditions.clone(),
                outcome,
            });
        }

        let health = raw
            .health
            .as_ref()
            .map(|h| -> Result<HealthDef, ScenarioError> {
                Ok(HealthDef {
                    message: h.message.clone(),
                    until: h
                        .until
                        .as_deref()
                        .map(|u| time("health.until", u))
                        .transpose()?,
                })
            })
            .transpose()?;

        let mut scopes = Vec::new();
        for (i, raw_scope) in raw.scope.iter().enumerate() {
            scopes.push(scope_def(raw_scope, &format!("scope[{i}]"), now, history)?);
        }
        let known_scope = |path: String, id: &str| -> Result<(), ScenarioError> {
            if scopes.iter().any(|s| s.scope.id.as_str() == id) {
                Ok(())
            } else {
                Err(invalid(path, format!("there is no scope {id}")))
            }
        };

        let mut people = BTreeMap::new();
        for (name, raw_person) in &raw.people {
            let path = format!("people.{name}");
            people.insert(
                name.clone(),
                person(raw_person).map_err(|e| invalid(path, e))?,
            );
        }
        if let Some(account) = &account {
            people.insert("me".to_owned(), account.clone());
        }

        let mut locations = BTreeMap::new();
        for (name, location) in &raw.locations {
            let path = format!("locations.{name}");
            Ref::try_from(location.r#ref.as_str())
                .map_err(|e| invalid(format!("{path}.ref"), e.to_string()))?;
            let mut value = Map::new();
            value.insert("ref".into(), json!(location.r#ref));
            if let Some(label) = &location.label {
                value.insert("label".into(), json!(label));
            }
            if let Some(url) = &location.url {
                value.insert("url".into(), json!(url));
            }
            locations.insert(name.clone(), Value::Object(value));
        }

        let mut events = Vec::new();
        for (i, raw_event) in raw.event.iter().enumerate() {
            let path = format!("event[{i}]");
            let at = time(&format!("{path}.at"), &raw_event.at)?;
            if raw_event.scopes.is_empty() {
                return Err(invalid(format!("{path}.in"), "name at least one scope"));
            }
            for (j, scope) in raw_event.scopes.iter().enumerate() {
                known_scope(format!("{path}.in[{j}]"), scope)?;
            }
            // What hello declares is all the bridge may emit (SPEC §8.1).
            if !bridge.event_kinds.contains(&raw_event.kind) {
                return Err(invalid(
                    format!("{path}.kind"),
                    format!(
                        "{} isn't in bridge.event_kinds, the kinds the bridge may emit",
                        raw_event.kind
                    ),
                ));
            }
            let mut body = Map::new();
            body.insert("id".into(), json!(raw_event.id));
            body.insert("kind".into(), json!(raw_event.kind));
            body.insert(
                "subject".into(),
                json!(raw_event.subject.as_deref().unwrap_or(&raw_event.id)),
            );
            let mut put = |name: &str, value: &Option<String>| {
                if let Some(value) = value {
                    body.insert(name.into(), json!(value));
                }
            };
            put("subject_title", &raw_event.subject_title);
            put("title", &raw_event.title);
            put("text", &raw_event.text);
            put("text_format", &raw_event.text_format);
            put("url", &raw_event.url);
            if let Some(by) = &raw_event.by {
                let actor = people.get(by).ok_or_else(|| {
                    invalid(format!("{path}.by"), format!("there is no person {by}"))
                })?;
                let mut actor = json!(actor);
                // The account's own (SPEC §10.1).
                if by == "me" {
                    actor["is_me"] = json!(true);
                }
                body.insert("actor".into(), actor);
            }
            if let Some(name) = &raw_event.location {
                let location = locations.get(name).ok_or_else(|| {
                    invalid(
                        format!("{path}.location"),
                        format!("there is no location {name}"),
                    )
                })?;
                body.insert("location".into(), location.clone());
            }
            if raw_event.mentions_me {
                body.insert("mentions_me".into(), json!(true));
            }
            if !raw_event.refs.is_empty() {
                body.insert("refs".into(), json!(raw_event.refs));
            }
            if !raw_event.fields.is_empty() {
                body.insert("fields".into(), Value::Object(raw_event.fields.clone()));
            }
            let item = Item {
                id: raw_event.id.clone(),
                scopes: raw_event.scopes.clone(),
                at,
                body,
            };
            for scope in &item.scopes {
                item.event(scope, at, at)
                    .map_err(|e| invalid(path.clone(), format!("isn't a valid event: {e}")))?;
            }
            if events.iter().any(|e: &Item| e.id == item.id) {
                return Err(invalid(
                    format!("{path}.id"),
                    format!("{} is used twice", item.id),
                ));
            }
            events.push(item);
        }

        let mut objects = BTreeMap::new();
        for (i, raw_object) in raw.object.iter().enumerate() {
            let path = format!("object[{i}]");
            Ref::try_from(raw_object.r#ref.as_str())
                .map_err(|e| invalid(format!("{path}.ref"), e.to_string()))?;
            if let Some(scope) = &raw_object.scope {
                known_scope(format!("{path}.scope"), scope)?;
            }
            let mut body = Map::new();
            body.insert("ref".into(), json!(raw_object.r#ref));
            for (name, value) in [
                ("title", &raw_object.title),
                ("url", &raw_object.url),
                ("text", &raw_object.text),
                ("text_format", &raw_object.text_format),
            ] {
                if let Some(value) = value {
                    body.insert(name.into(), json!(value));
                }
            }
            body.insert("fields".into(), Value::Object(raw_object.fields.clone()));
            serde_json::from_value::<armageddon_proto::requests::ObjectResult>(Value::Object(
                body.clone(),
            ))
            .map_err(|e| invalid(path.clone(), format!("isn't a valid object: {e}")))?;
            if let Some(diff) = &raw_object.diff {
                let diff = serde_json::from_value::<ChangeDiffResult>(diff.clone())
                    .map_err(|e| invalid(format!("{path}.diff"), e.to_string()))?;
                // change_head_sha reads the fields; change.diff answers the diff.
                if let Some(head) = raw_object.fields.get("head_sha")
                    && head.as_str() != Some(diff.head_sha.as_str())
                {
                    return Err(invalid(
                        format!("{path}.diff.head_sha"),
                        format!("{} isn't fields.head_sha, {head}", diff.head_sha),
                    ));
                }
            }
            objects.insert(
                raw_object.r#ref.clone(),
                ObjectDef {
                    scope: raw_object.scope.clone(),
                    body,
                    diff: raw_object.diff.clone(),
                },
            );
        }

        if !raw.settings.schema.is_object() {
            return Err(invalid("settings.schema", "a JSON Schema object"));
        }
        let properties = raw
            .settings
            .schema
            .get("properties")
            .and_then(Value::as_object);
        let property = |path: String, name: &str| -> Result<(), ScenarioError> {
            if properties.is_some_and(|p| p.contains_key(name)) {
                Ok(())
            } else {
                Err(invalid(
                    path,
                    format!("settings.schema has no property {name}"),
                ))
            }
        };
        for (j, name) in raw.settings.needs.iter().enumerate() {
            property(format!("settings.needs[{j}]"), name)?;
        }
        for (j, name) in raw.settings.restart_required.iter().enumerate() {
            property(format!("settings.restart_required[{j}]"), name)?;
        }
        for name in raw.settings.out_of_range.keys() {
            property(format!("settings.out_of_range.{name}"), name)?;
        }
        for name in raw.settings.values.keys() {
            property(format!("settings.values.{name}"), name)?;
        }
        for name in raw.settings.secrets.keys() {
            property(format!("settings.secrets.{name}"), name)?;
        }
        let starting = (raw.settings.revision.is_some()
            || !raw.settings.values.is_empty()
            || !raw.settings.secrets.is_empty())
        .then(|| StartingDef {
            revision: raw.settings.revision.unwrap_or(1),
            values: raw.settings.values.clone(),
            secrets: raw.settings.secrets.clone(),
        });
        Ok(Self {
            id,
            file: None,
            now,
            history,
            name: bridge.name.clone(),
            version: bridge.version.clone(),
            system: bridge.system.clone(),
            account,
            event_kinds: bridge.event_kinds.clone(),
            requests: bridge
                .requests
                .iter()
                .map(|r| (r.kind.clone(), r.label.clone()))
                .collect(),
            actions,
            schema: raw.settings.schema,
            needs: raw.settings.needs,
            needs_message: raw
                .settings
                .needs_message
                .unwrap_or_else(|| "Needs its settings".to_owned()),
            out_of_range: raw.settings.out_of_range,
            restart_required: raw.settings.restart_required,
            starting,
            health,
            scopes,
            events,
            objects,
        })
    }
}

fn person(raw: &RawPerson) -> Result<Account, String> {
    Ok(Account {
        id: raw.id.as_str().try_into().map_err(|e| format!("id: {e}"))?,
        name: raw.name.clone(),
        display_name: raw.display_name.clone(),
    })
}

fn scope_def(
    raw: &RawScope,
    path: &str,
    now: Timestamp,
    history: SignedDuration,
) -> Result<ScopeDef, ScenarioError> {
    let id = ScopeId::try_from(raw.id.as_str())
        .map_err(|e| invalid(format!("{path}.id"), e.to_string()))?;
    let interval_seconds = raw
        .every
        .as_deref()
        .map(|every| -> Result<u32, ScenarioError> {
            let every = duration(every).map_err(|e| invalid(format!("{path}.every"), e))?;
            u32::try_from(every.as_secs())
                .ok()
                .filter(|s| *s > 0)
                .ok_or_else(|| invalid(format!("{path}.every"), "a positive interval"))
        })
        .transpose()?;
    let mut segments = Vec::new();
    let mut from = later(now, -history);
    for (i, raw_segment) in raw.history.iter().enumerate() {
        let at = format!("{path}.history[{i}]");
        let (until, reported) = match (&raw_segment.until, &raw_segment.gap_until) {
            (Some(until), None) => {
                let status = match raw_segment.status.as_deref() {
                    None | Some("complete") => ScanStatus::Complete,
                    Some("partial") => ScanStatus::Partial,
                    Some("failed") => ScanStatus::Failed,
                    Some(other) => {
                        return Err(invalid(
                            format!("{at}.status"),
                            format!("{other}: complete, partial or failed"),
                        ));
                    }
                };
                let error = match (&raw_segment.error, status) {
                    (Some(error), _) => {
                        Some(error_detail(error).map_err(|e| invalid(format!("{at}.error"), e))?)
                    }
                    (None, ScanStatus::Complete) => None,
                    (None, _) => {
                        return Err(invalid(
                            format!("{at}.error"),
                            "a span that isn't complete says why: \"code: words\"",
                        ));
                    }
                };
                (until, Some((status, error)))
            }
            (None, Some(gap_until)) if raw_segment.status.is_none() => (gap_until, None),
            _ => {
                return Err(invalid(
                    at,
                    "either `until` (with its status) or `gap_until`",
                ));
            }
        };
        let until = time(until, now).map_err(|e| invalid(format!("{at}.until"), e))?;
        if until <= from || until > now {
            return Err(invalid(
                format!("{at}.until"),
                "each span ends after the last, and by the story's now",
            ));
        }
        from = until;
        segments.push(Segment { until, reported });
    }
    if !segments.is_empty() && interval_seconds.is_none() {
        return Err(invalid(
            format!("{path}.history"),
            "only a scope with an interval is scanned",
        ));
    }
    let live = raw
        .live
        .as_ref()
        .map(|live| -> Result<Live, ScenarioError> {
            let status = match live.status.as_str() {
                "partial" => ScanStatus::Partial,
                "failed" => ScanStatus::Failed,
                other => {
                    return Err(invalid(
                        format!("{path}.live.status"),
                        format!("{other}: partial or failed"),
                    ));
                }
            };
            Ok(Live {
                from: time(&live.from, now).map_err(|e| invalid(format!("{path}.live.from"), e))?,
                until: live
                    .until
                    .as_deref()
                    .map(|u| time(u, now).map_err(|e| invalid(format!("{path}.live.until"), e)))
                    .transpose()?,
                status,
                error: error_detail(&live.error)
                    .map_err(|e| invalid(format!("{path}.live.error"), e))?,
            })
        })
        .transpose()?;
    Ok(ScopeDef {
        scope: Scope {
            id,
            label: raw.label.clone(),
            kind: raw.kind.clone(),
            interval_seconds,
        },
        history: segments,
        live,
    })
}

/// `"rate_limited: Rate-limited until 11:40"`: a §16 code, then the words.
fn error_detail(text: &str) -> Result<ErrorDetail, String> {
    let (code, words) = text
        .split_once(':')
        .ok_or_else(|| format!("{text}: write it \"code: words\""))?;
    Ok(ErrorDetail::new(error_code(code.trim())?, words.trim()))
}

/// A §16 code this crate knows, by its name.
pub(crate) fn error_code(name: &str) -> Result<ErrorCode, String> {
    let known = || {
        ErrorCode::KNOWN
            .iter()
            .map(ErrorCode::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if name.is_empty() {
        return Err(format!(
            "the SPEC §16 code is missing: it is one of {}",
            known()
        ));
    }
    match serde_json::from_value(Value::String(name.to_owned())) {
        Ok(ErrorCode::Other(_)) | Err(_) => Err(format!(
            "{name} isn't a SPEC §16 code: it is one of {}",
            known()
        )),
        Ok(code) => Ok(code),
    }
}

/// `t + by`, saturating at the ends of time.
pub(crate) fn later(t: Timestamp, by: SignedDuration) -> Timestamp {
    Timestamp::from(t.as_jiff().saturating_add(by).unwrap_or(t.as_jiff()))
}

/// `"90s"`, `"5m"`, `"2h"` or `"1d"`.
pub(crate) fn duration(text: &str) -> Result<SignedDuration, String> {
    let bad = || format!("{text}: a duration such as 90s, 5m, 2h or 1d");
    let unit = text.chars().last().ok_or_else(bad)?;
    let number: i64 = text
        .get(..text.len() - unit.len_utf8())
        .and_then(|n| n.parse().ok())
        .filter(|n| *n >= 0)
        .ok_or_else(bad)?;
    let per = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => return Err(bad()),
    };
    let seconds = number.checked_mul(per).ok_or_else(bad)?;
    Ok(SignedDuration::from_secs(seconds))
}

/// A story time: `"11:02"` on the story's day, `"-1d 15:30"` the day before, or RFC 3339.
pub(crate) fn time(text: &str, now: Timestamp) -> Result<Timestamp, String> {
    if let Ok(at) = Timestamp::parse(text) {
        return Ok(at);
    }
    let bad = || format!("{text}: a time such as 11:02, -1d 15:30 or 2026-12-15T11:02:00Z");
    let (days, clock) = match text.split_once(' ') {
        Some((days, clock)) => {
            let days: i64 = days
                .strip_prefix('-')
                .and_then(|d| d.strip_suffix('d'))
                .and_then(|d| d.parse().ok())
                .ok_or_else(bad)?;
            (days, clock)
        }
        None => (0, text),
    };
    let mut parts = clock.split(':').map(str::parse::<i8>);
    let (Some(Ok(hour)), Some(Ok(minute)), second, None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let second = match second {
        Some(Ok(s)) => s,
        None => 0,
        Some(Err(_)) => return Err(bad()),
    };
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return Err(bad());
    }
    // The story's day in UTC: whole days since 1970, so no time zone is needed.
    const DAY: i64 = 86_400;
    let day = now.as_jiff().as_second().div_euclid(DAY) - days;
    let seconds = day * DAY + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    jiff::Timestamp::from_second(seconds)
        .map(Timestamp::from)
        .map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        Timestamp::parse("2026-12-15T11:24:00Z").unwrap()
    }

    #[test]
    fn story_times_read_on_the_story_day_the_day_before_or_whole() {
        let at = |text| time(text, now()).unwrap().to_string();
        assert_eq!(at("11:02"), "2026-12-15T11:02:00Z");
        assert_eq!(at("-1d 15:30"), "2026-12-14T15:30:00Z");
        assert_eq!(at("02:10:30"), "2026-12-15T02:10:30Z");
        assert_eq!(at("2026-12-01T09:00:00Z"), "2026-12-01T09:00:00Z");
        for bad in ["11", "25:00", "-1 11:00", "x 11:00", "11:02:03:04"] {
            assert!(time(bad, now()).is_err(), "{bad}");
        }
    }

    #[test]
    fn durations_read_in_seconds_minutes_hours_and_days() {
        let secs = |text| duration(text).unwrap().as_secs();
        assert_eq!(
            (secs("90s"), secs("5m"), secs("2h"), secs("1d")),
            (90, 300, 7200, 86_400)
        );
        for bad in [
            "",
            "5",
            "m",
            "-5m",
            "5w",
            "9999999999999999d",
            "9223372036854775807m",
        ] {
            assert!(duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_built_in_scenario_reads() {
        for name in NAMES {
            if let Err(e) = Scenario::named(name) {
                panic!("{name}: {e}");
            }
        }
    }

    /// A small scenario, and `edit` applied to its text.
    fn small(edit: impl Fn(&str) -> String) -> Result<Scenario, ScenarioError> {
        let text = r##"
now = "2026-12-15T11:24:00Z"
[bridge]
name = "small"
version = "1.0.0"
system = "slack"
account = { id = "U0ZZZ", name = "zzz" }
event_kinds = ["message.channel"]
[settings]
schema = { type = "object" }
[[scope]]
id = "channel:C1"
label = "#one"
kind = "channel"
every = "1m"
history = [{ until = "11:00" }]
[people]
dana = { id = "U0DANA", name = "dana" }
[[event]]
id = "slack:msg:C1:1.0"
kind = "message.channel"
in = ["channel:C1"]
at = "10:00"
by = "dana"
text = "hello"
"##;
        Scenario::parse(&edit(text))
    }

    /// What the bridge says of itself holds: an event's kind is one it may emit, a diff is of
    /// the head the change has, and settings name properties the schema has.
    #[test]
    fn a_scenario_that_contradicts_itself_is_refused_at_its_path() {
        let refused = |from: &str, to: &str| -> String {
            small(|t| t.replacen(from, to, 1)).unwrap_err().to_string()
        };
        assert_eq!(
            refused(
                "kind = \"message.channel\"\nin",
                "kind = \"message.dm\"\nin"
            ),
            "event[0].kind: message.dm isn't in bridge.event_kinds, the kinds the bridge may emit"
        );
        let schema =
            "schema = { type = \"object\", properties = { base_url = { type = \"string\" } } }";
        small(|t| t.replacen("schema = { type = \"object\" }", schema, 1)).unwrap();
        for (key, value) in [
            ("needs", "[\"projects\"]"),
            ("restart_required", "[\"projects\"]"),
            ("out_of_range", "{ projects = \"too many\" }"),
        ] {
            let said = refused(
                "schema = { type = \"object\" }",
                &format!("{schema}\n{key} = {value}"),
            );
            assert!(said.starts_with(&format!("settings.{key}")), "{said}");
            assert!(
                said.ends_with("settings.schema has no property projects"),
                "{said}"
            );
        }
        let object = |head: &str| {
            format!(
                "[[object]]\nref = \"gitlab:mr:pay/api!1\"\nfields = {{ head_sha = \"{A}\" }}\n\
                 diff = {{ head_sha = \"{head}\", base_sha = \"{A}\", files = [] }}\n[[event]]",
                A = "a".repeat(40)
            )
        };
        small(|t| t.replacen("[[event]]", &object(&"a".repeat(40)), 1)).unwrap();
        let said = refused("[[event]]", &object(&"b".repeat(40)));
        assert!(said.starts_with("object[0].diff.head_sha: "), "{said}");
    }

    #[test]
    fn a_scenario_that_refers_to_what_isnt_there_is_refused_at_its_path() {
        small(str::to_owned).unwrap();
        let refused = |from: &str, to: &str| -> String {
            small(|t| t.replacen(from, to, 1)).unwrap_err().to_string()
        };
        assert!(refused("by = \"dana\"", "by = \"sam\"").starts_with("event[0].by: "));
        assert!(
            refused("in = [\"channel:C1\"]", "in = [\"channel:C2\"]")
                .starts_with("event[0].in[0]: ")
        );
        assert!(
            refused("id = \"slack:msg:C1:1.0\"", "id = \"not a ref\"").starts_with("event[0]: ")
        );
        assert!(refused("at = \"10:00\"", "at = \"soon\"").starts_with("event[0].at: "));
        assert!(
            refused("{ until = \"11:00\" }", "{ until = \"11:30\" }")
                .starts_with("scope[0].history[0].until: ")
        );
        assert!(
            refused(
                "{ until = \"11:00\" }",
                "{ until = \"11:00\", status = \"partial\" }"
            )
            .starts_with("scope[0].history[0].error: ")
        );
        assert!(refused("every = \"1m\"", "every = \"soon\"").starts_with("scope[0].every: "));
        assert!(refused("text = \"hello\"", "txt = \"hello\"").contains("unknown field"));
    }

    /// A field the scenario doesn't have is refused at its path, with the fields there are; a
    /// mistake in the TOML itself keeps the parser's words on their lines.
    #[test]
    fn a_mistake_in_the_shape_is_told_at_its_path() {
        let refused = |from: &str, to: &str| -> String {
            small(|t| t.replacen(from, to, 1)).unwrap_err().to_string()
        };
        assert_eq!(
            refused("[bridge]\n", "[bridge]\ncolour = \"blue\"\n"),
            "bridge.colour: unknown field; it has name, version, system, account, event_kinds, \
             requests"
        );
        let event = refused("text = \"hello\"", "txt = \"hello\"");
        assert!(
            event.starts_with("event[0].txt: unknown field; it has id, kind, in, "),
            "{event}"
        );
        assert!(
            refused("every = \"1m\"", "every = 60").starts_with("scope[0].every: "),
            "a wrong type at its path too"
        );
        let top = refused("now = ", "colour = \"blue\"\nnow = ");
        assert!(
            top.starts_with("colour: unknown field; it has now, history, "),
            "{top}"
        );
        assert_eq!(
            small(|t| t.replacen("now = \"2026-12-15T11:24:00Z\"\n", "", 1))
                .unwrap_err()
                .to_string(),
            "missing field `now`",
            "a mistake of the whole file, with no path"
        );
        let syntax = refused("now = ", "now = = ");
        assert!(syntax.contains("TOML parse error at line"), "{syntax}");
        assert!(syntax.contains('\n'), "on its lines: {syntax}");
    }

    /// The mock declares only preconditions it checks, and for a standard kind only those
    /// SPEC §15.2 lists for it (SPEC §12.4).
    #[test]
    fn a_precondition_the_mock_doesnt_check_is_refused_at_its_path() {
        let with = |kind: &str, preconditions: &str| {
            small(|t| {
                format!(
                    "{t}\n[[action]]\nkind = \"test.echo\"\nlabel = \"Echo\"\n\n\
                     [[action]]\nkind = \"{kind}\"\nlabel = \"Do\"\npreconditions = {preconditions}\n"
                )
            })
        };
        with("message.reply", r#"["exists", "not_replied_since"]"#).unwrap();
        with("x.slack.pin", r#"["exists"]"#).unwrap();
        let refused = with("message.reply", r#"["exists", "thread_open"]"#)
            .unwrap_err()
            .to_string();
        assert!(
            refused.starts_with("action[1].preconditions[1]: thread_open isn't a precondition"),
            "{refused}"
        );
        let refused = with("message.send", r#"["not_replied_since"]"#)
            .unwrap_err()
            .to_string();
        assert_eq!(
            refused,
            "action[1].preconditions[0]: SPEC §15.2 doesn't list not_replied_since for \
             message.send: it lists exists"
        );
    }
}
