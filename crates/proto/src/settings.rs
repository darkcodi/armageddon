//! Settings (SPEC §9.2, §9.3, §14): the bodies of `GET` and `PUT /v1/settings`, and the form a
//! bridge's settings schema describes.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value, json};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::ids::{Name, Revision};
use crate::serde_util::{allow_null, is_default, or_default};

/// `GET /v1/settings`: the current values, secrets withheld (SPEC §9.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsGet {
    pub revision: Revision,
    /// Every value but the secrets.
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub values: BTreeMap<Name, Value>,
    /// The secrets that have a value.
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub secrets_set: Vec<Name>,
}

/// `PUT /v1/settings`: replace the settings (SPEC §9.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsPut {
    /// The revision these values were edited from. Another current revision is `409 conflict`.
    pub base_revision: Revision,
    /// The complete set of non-secret values. One left out goes back to its default.
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub values: BTreeMap<Name, Value>,
    /// Only the secrets named change: a string sets one, `null` clears it.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub secrets: BTreeMap<Name, Option<Secret>>,
}

/// The answer to `PUT /v1/settings`. The bridge then sends hello again (SPEC §7.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsPutReply {
    pub revision: Revision,
    /// The new values take effect only after the bridge restarts, which the user starts.
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(with = "Option<bool>")]
    pub restart_required: bool,
}

/// A secret setting's value. It travels once, in `PUT /v1/settings`, is never written to a
/// log (`Debug` shows `Secret(***)`, no `Display`, SPEC §4, §19), and is wiped on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// The value, for the one place that stores or uses it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Zeroize for Secret {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl ZeroizeOnDrop for Secret {}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

impl JsonSchema for Secret {
    fn schema_name() -> Cow<'static, str> {
        "Secret".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        crate::serde_util::schema(json!({"type": "string", "writeOnly": true}))
    }
}

/// The form a settings schema describes, as the app renders it (SPEC §14).
///
/// Reading never fails. Only SPEC's subset becomes a field; anything else (`oneOf`, `$ref`,
/// conditionals, arrays of objects, a missing `type`) becomes [`SettingKind::Raw`], which the app
/// shows as a JSON editor. The bridge's own validation on `PUT` is always the authority.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsSchema {
    pub root: SettingNode,
}

/// One field or group of the form.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingNode {
    /// `title`: the label.
    pub title: Option<String>,
    /// `description`: the help text.
    pub description: Option<String>,
    pub default: Option<Value>,
    /// `examples`: the first is the placeholder.
    pub examples: Vec<Value>,
    /// `x-order`: where the field goes among its siblings.
    pub order: Option<i64>,
    /// `readOnly`: shown, not editable.
    pub read_only: bool,
    /// `x-unit`: a short unit shown after a number field, e.g. "per minute" (SPEC §14, F3).
    pub unit: Option<String>,
    pub kind: SettingKind,
}

/// What a node renders as (SPEC §14's table).
#[derive(Clone, Debug, PartialEq)]
pub enum SettingKind {
    /// A form or group; nesting renders as sections.
    Object {
        properties: Vec<Property>,
    },
    /// A text field, text area, URL field, password field or dropdown.
    String(StringSetting),
    /// A number field that takes whole numbers.
    Integer(NumberRange),
    Number(NumberRange),
    /// A switch.
    Boolean,
    /// An editable list, or a multi-select when it has choices.
    StringList(ListSetting),
    /// Outside the subset: a raw JSON editor for this field.
    Raw(Value),
}

/// A property of an object, in form order: by `x-order`, then the rest by name.
#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    pub name: String,
    pub required: bool,
    pub node: SettingNode,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StringSetting {
    pub format: StringFormat,
    /// `enum`, with the labels of `x-enum-labels`: a dropdown.
    pub choices: Vec<Choice>,
    pub min_length: Option<u64>,
    pub max_length: Option<u64>,
    pub pattern: Option<String>,
}

/// A string's `format`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StringFormat {
    /// No format: a one-line text field.
    #[default]
    Text,
    /// `multiline`: a text area.
    Multiline,
    /// `uri`: a URL field.
    Uri,
    /// `secret`: a write-only password field, never in `values` (SPEC §9.2).
    Secret,
    /// Any other format, rendered as a text field.
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NumberRange {
    pub minimum: Option<Number>,
    pub maximum: Option<Number>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListSetting {
    /// `items.enum`: a multi-select.
    pub choices: Vec<Choice>,
    pub unique: bool,
    pub min_items: Option<u64>,
    pub max_items: Option<u64>,
}

/// Keywords that put a node outside SPEC §14's subset.
const OUTSIDE_THE_SUBSET: [&str; 9] = [
    "oneOf",
    "anyOf",
    "allOf",
    "not",
    "$ref",
    "$dynamicRef",
    "if",
    "then",
    "else",
];

impl SettingsSchema {
    /// Reads a bridge's `settings_schema`.
    pub fn read(schema: &Value) -> Self {
        Self {
            root: SettingNode::read(schema),
        }
    }

    /// The dotted paths of the secret fields: `api_token`, or `auth.token` in a group. A name
    /// may hold a dot itself (`smtp.password`), so a path is for words only: to find a secret
    /// in values, [`secret_places`](Self::secret_places).
    pub fn secret_paths(&self) -> Vec<String> {
        self.secret_places()
            .iter()
            .map(|place| place.join("."))
            .collect()
    }

    /// Where each secret field is, as its names from the top: `["auth", "token"]` in a group,
    /// `["smtp.password"]` for a top-level name with a dot.
    pub fn secret_places(&self) -> Vec<Vec<String>> {
        let mut places = Vec::new();
        self.root.collect_secrets(&mut Vec::new(), &mut places);
        places
    }

    /// Whether any part of the form is outside the subset.
    pub fn has_raw(&self) -> bool {
        self.root.has_raw()
    }

    /// Each `format: "secret"` in `schema` that the subset doesn't reach, by its place in the
    /// schema (`properties.servers.items.properties.token`): under an array's items, a `oneOf`,
    /// a `$ref`'s target, an object's `additionalProperties`, or a field that isn't a plain
    /// string. Neither [`secret_paths`](Self::secret_paths) nor a bridge's PUT finds such a
    /// secret, so nothing can keep it out of `values`, and a hello declaring one is refused
    /// (SPEC §14). Data (`const`, `enum`, `default`, `examples`) isn't read. In sorted order.
    pub fn hidden_secrets(schema: &Value) -> Vec<String> {
        let mut reached = Vec::new();
        Self::read(schema)
            .root
            .collect_secret_places("", &mut reached);
        let mut hidden = Vec::new();
        find_secrets(schema, "", &mut |place| {
            if !reached.iter().any(|r| r == place) {
                hidden.push(place.to_owned());
            }
        });
        // In one order whether or not serde_json keeps a schema's keys in theirs.
        hidden.sort();
        hidden
    }
}

/// The keywords whose values are data, not schemas.
const DATA_KEYWORDS: [&str; 5] = ["const", "enum", "default", "examples", "x-enum-labels"];

/// The keywords whose values map names to schemas: every entry is a schema, whatever its name.
const SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];

/// Calls `found` with the place of every schema object in `value` whose `format` is `secret`.
fn find_secrets(value: &Value, place: &str, found: &mut impl FnMut(&str)) {
    find_in(value, place, false, found);
}

/// `value` is a schema, or with `map` an object whose every value is one.
fn find_in(value: &Value, place: &str, map: bool, found: &mut impl FnMut(&str)) {
    let below = |key: &str| {
        if place.is_empty() {
            key.to_owned()
        } else {
            format!("{place}.{key}")
        }
    };
    match value {
        Value::Object(object) if map => {
            for (name, schema) in object {
                find_in(schema, &below(name), false, found);
            }
        }
        Value::Object(object) => {
            if object.get("format").and_then(Value::as_str) == Some("secret") {
                found(place);
            }
            for (key, inner) in object {
                if !DATA_KEYWORDS.contains(&key.as_str()) {
                    find_in(
                        inner,
                        &below(key),
                        SCHEMA_MAPS.contains(&key.as_str()),
                        found,
                    );
                }
            }
        }
        Value::Array(items) => {
            for (i, inner) in items.iter().enumerate() {
                find_in(inner, &format!("{place}[{i}]"), false, found);
            }
        }
        _ => {}
    }
}

impl SettingNode {
    fn read(schema: &Value) -> Self {
        let empty = Map::new();
        let object = schema.as_object().unwrap_or(&empty);
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            title: text("title"),
            description: text("description"),
            default: object.get("default").cloned(),
            examples: object
                .get("examples")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            order: object.get("x-order").and_then(Value::as_i64),
            read_only: object
                .get("readOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            unit: text("x-unit"),
            kind: SettingKind::read(schema, object)
                .unwrap_or_else(|| SettingKind::Raw(schema.clone())),
        }
    }

    fn collect_secrets(&self, place: &mut Vec<String>, places: &mut Vec<Vec<String>>) {
        match &self.kind {
            SettingKind::Object { properties } => {
                for property in properties {
                    place.push(property.name.clone());
                    property.node.collect_secrets(place, places);
                    place.pop();
                }
            }
            SettingKind::String(StringSetting {
                format: StringFormat::Secret,
                ..
            }) => places.push(place.clone()),
            _ => {}
        }
    }

    /// The schema places of the secret fields the subset reaches: `properties.auth.properties.token`.
    fn collect_secret_places(&self, place: &str, places: &mut Vec<String>) {
        match &self.kind {
            SettingKind::Object { properties } => {
                for property in properties {
                    let below = if place.is_empty() {
                        format!("properties.{}", property.name)
                    } else {
                        format!("{place}.properties.{}", property.name)
                    };
                    property.node.collect_secret_places(&below, places);
                }
            }
            SettingKind::String(StringSetting {
                format: StringFormat::Secret,
                ..
            }) => places.push(place.to_owned()),
            _ => {}
        }
    }

    fn has_raw(&self) -> bool {
        match &self.kind {
            SettingKind::Raw(_) => true,
            SettingKind::Object { properties } => properties.iter().any(|p| p.node.has_raw()),
            _ => false,
        }
    }
}

impl SettingKind {
    /// The node's kind, or `None` when it is outside the subset.
    fn read(schema: &Value, object: &Map<String, Value>) -> Option<Self> {
        if !schema.is_object() || OUTSIDE_THE_SUBSET.iter().any(|k| object.contains_key(*k)) {
            return None;
        }
        let number = |key: &str| object.get(key).and_then(Value::as_number).cloned();
        let count = |key: &str| object.get(key).and_then(Value::as_u64);
        let has_enum = object.contains_key("enum");
        let schema_type = object.get("type")?.as_str()?;
        match schema_type {
            "object" => {
                let required: Vec<&str> = object
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|names| names.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let mut properties: Vec<Property> = object
                    .get("properties")
                    .and_then(Value::as_object)
                    .map(|props| {
                        props
                            .iter()
                            .map(|(name, schema)| Property {
                                name: name.clone(),
                                required: required.contains(&name.as_str()),
                                node: SettingNode::read(schema),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                properties.sort_by(|a, b| {
                    let key = |p: &Property| (p.node.order.is_none(), p.node.order);
                    key(a).cmp(&key(b)).then_with(|| a.name.cmp(&b.name))
                });
                Some(Self::Object { properties })
            }
            "string" => Some(Self::String(StringSetting {
                format: match object.get("format").and_then(Value::as_str) {
                    None => StringFormat::Text,
                    Some("multiline") => StringFormat::Multiline,
                    Some("uri") => StringFormat::Uri,
                    Some("secret") => StringFormat::Secret,
                    Some(other) => StringFormat::Other(other.to_owned()),
                },
                choices: if has_enum {
                    choices(object.get("enum"), object.get("x-enum-labels"))?
                } else {
                    Vec::new()
                },
                min_length: count("minLength"),
                max_length: count("maxLength"),
                pattern: object
                    .get("pattern")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })),
            "integer" | "number" if !has_enum => {
                let range = NumberRange {
                    minimum: number("minimum"),
                    maximum: number("maximum"),
                };
                Some(if schema_type == "integer" {
                    Self::Integer(range)
                } else {
                    Self::Number(range)
                })
            }
            "boolean" if !has_enum => Some(Self::Boolean),
            "array" if !has_enum => {
                let items = object.get("items")?.as_object()?;
                if items.get("type")?.as_str()? != "string"
                    || OUTSIDE_THE_SUBSET.iter().any(|k| items.contains_key(*k))
                {
                    return None;
                }
                let item_choices = if items.contains_key("enum") {
                    choices(items.get("enum"), items.get("x-enum-labels"))?
                } else {
                    Vec::new()
                };
                Some(Self::StringList(ListSetting {
                    choices: item_choices,
                    unique: object
                        .get("uniqueItems")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    min_items: count("minItems"),
                    max_items: count("maxItems"),
                }))
            }
            _ => None,
        }
    }
}

/// The choices of a string `enum`, labelled by `x-enum-labels` where it has one label per value.
/// `None` when a value isn't a string.
fn choices(values: Option<&Value>, labels: Option<&Value>) -> Option<Vec<Choice>> {
    let values: Vec<&str> = values?
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let labels: Vec<&str> = labels
        .and_then(Value::as_array)
        .and_then(|labels| labels.iter().map(Value::as_str).collect::<Option<_>>())
        .filter(|labels: &Vec<&str>| labels.len() == values.len())
        .unwrap_or_else(|| values.clone());
    Some(
        values
            .into_iter()
            .zip(labels)
            .map(|(value, label)| Choice {
                value: value.to_owned(),
                label: label.to_owned(),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(schema: Value) -> SettingNode {
        SettingsSchema::read(&schema).root
    }

    #[test]
    fn a_property_named_as_a_data_keyword_is_a_schema_like_any_other() {
        let schema = json!({"type": "object", "properties": {
            "default": {"type": "array", "items": {"type": "string", "format": "secret"}},
            "examples": {"type": "object",
                "additionalProperties": {"type": "string", "format": "secret"}},
            "const": {"oneOf": [{"type": "string", "format": "secret"}]},
            "enum": {"type": "string", "enum": [{"format": "secret"}]}
        }, "$defs": {"x-enum-labels": {"type": "string", "format": "secret"}}});
        assert_eq!(
            SettingsSchema::hidden_secrets(&schema),
            [
                "$defs.x-enum-labels",
                "properties.const.oneOf[0]",
                "properties.default.items",
                "properties.examples.additionalProperties",
            ]
        );
        // A top-level field named so is reached, as any other.
        let reached = json!({"type": "object", "properties": {
            "default": {"type": "string", "format": "secret"}}});
        assert_eq!(
            SettingsSchema::hidden_secrets(&reached),
            Vec::<String>::new()
        );
        assert_eq!(SettingsSchema::read(&reached).secret_paths(), ["default"]);
    }

    #[test]
    fn a_secret_the_form_reaches_is_not_hidden_and_one_it_doesnt_is_named() {
        let reached = json!({
            "type": "object",
            "properties": {
                "api_token": {"type": "string", "format": "secret"},
                "auth": {"type": "object", "properties": {
                    "key": {"type": "string", "format": "secret"}
                }},
                "mode": {"type": "string", "enum": ["a"], "default": {"format": "secret"}},
            }
        });
        assert_eq!(
            SettingsSchema::hidden_secrets(&reached),
            Vec::<String>::new()
        );
        assert_eq!(
            SettingsSchema::read(&reached).secret_paths(),
            ["api_token", "auth.key"]
        );

        let hidden = json!({
            "type": "object",
            "properties": {
                "servers": {"type": "array", "items": {"type": "object", "properties": {
                    "token": {"type": "string", "format": "secret"}
                }}},
                "auth": {"oneOf": [
                    {"type": "string", "format": "secret"},
                    {"type": "null"}
                ]},
                "keys": {"type": "array", "items": {"type": "string", "format": "secret"}},
                "extra": {"type": "object", "additionalProperties": {"type": "string", "format": "secret"}},
                "pin": {"format": "secret"},
            },
            "$defs": {"t": {"type": "string", "format": "secret"}}
        });
        assert_eq!(
            SettingsSchema::hidden_secrets(&hidden),
            [
                "$defs.t",
                "properties.auth.oneOf[0]",
                "properties.extra.additionalProperties",
                "properties.keys.items",
                "properties.pin",
                "properties.servers.items.properties.token",
            ]
        );
    }

    #[test]
    fn every_construct_of_the_subset() {
        let form = SettingsSchema::read(&json!({
            "type": "object",
            "required": ["token"],
            "properties": {
                "token": {"type": "string", "format": "secret", "title": "Token", "x-order": 1},
                "notes": {"type": "string", "format": "multiline", "x-order": 2},
                "site": {"type": "string", "format": "uri", "x-order": 3},
                "level": {"type": "string", "enum": ["a", "b"], "x-enum-labels": ["Alpha", "Beta"], "x-order": 4},
                "rate": {"type": "integer", "minimum": 1, "maximum": 60, "x-unit": "per minute", "default": 5, "x-order": 5},
                "ratio": {"type": "number", "minimum": 0.5},
                "on": {"type": "boolean", "readOnly": true},
                "tags": {"type": "array", "items": {"type": "string"}, "uniqueItems": true, "maxItems": 3},
                "picks": {"type": "array", "items": {"type": "string", "enum": ["x", "y"]}},
                "auth": {"type": "object", "properties": {"key": {"type": "string", "format": "secret"}}}
            }
        }));
        assert!(!form.has_raw());
        let SettingKind::Object { properties } = &form.root.kind else {
            panic!("object")
        };
        let names: Vec<&str> = properties.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "token", "notes", "site", "level", "rate", "auth", "on", "picks", "ratio", "tags"
            ]
        );
        assert!(properties[0].required && !properties[1].required);
        let rate = &properties[4].node;
        assert_eq!(
            (rate.unit.as_deref(), rate.default.clone()),
            (Some("per minute"), Some(json!(5)))
        );
        assert!(matches!(
            &rate.kind,
            SettingKind::Integer(NumberRange {
                minimum: Some(_),
                maximum: Some(_)
            })
        ));
        let SettingKind::String(level) = &properties[3].node.kind else {
            panic!("string")
        };
        assert_eq!(
            level.choices[1],
            Choice {
                value: "b".into(),
                label: "Beta".into()
            }
        );
        assert!(properties[6].node.read_only);
        assert_eq!(properties[6].node.kind, SettingKind::Boolean);
        let SettingKind::StringList(picks) = &properties[7].node.kind else {
            panic!("list")
        };
        assert_eq!(picks.choices.len(), 2);
        assert_eq!(form.secret_paths(), ["token", "auth.key"]);
        assert_eq!(form.secret_places(), [vec!["token"], vec!["auth", "key"]]);
    }

    #[test]
    fn a_secret_whose_name_holds_a_dot_is_one_name() {
        let form = SettingsSchema::read(&json!({"type": "object", "properties": {
            "smtp.password": {"type": "string", "format": "secret"},
            "smtp": {"type": "object", "properties": {
                "password": {"type": "string", "format": "secret"}}}
        }}));
        let mut places = form.secret_places();
        places.sort();
        assert_eq!(places, [vec!["smtp", "password"], vec!["smtp.password"]]);
    }

    #[test]
    fn anything_else_is_raw() {
        for schema in [
            json!({"oneOf": [{"type": "string"}, {"type": "integer"}]}),
            json!({"$ref": "#/$defs/x"}),
            json!({"type": "string", "if": {}, "then": {}}),
            json!({"type": "array", "items": {"type": "object"}}),
            json!({"type": ["string", "null"]}),
            json!({"title": "No type"}),
            json!({"type": "string", "enum": ["a", 1]}),
            json!(true),
        ] {
            assert!(
                matches!(read(schema.clone()).kind, SettingKind::Raw(_)),
                "{schema}"
            );
        }
        let raw = read(json!({"title": "Odd", "oneOf": []}));
        assert_eq!(raw.title.as_deref(), Some("Odd"));
    }

    #[test]
    fn labels_that_dont_fit_fall_back_to_values() {
        let SettingKind::String(s) =
            read(json!({"type": "string", "enum": ["a", "b"], "x-enum-labels": ["A"]})).kind
        else {
            panic!("string")
        };
        assert_eq!(s.choices[1].label, "b");
    }

    #[test]
    fn a_secret_never_shows_in_debug_and_travels_in_put() {
        let put: SettingsPut = serde_json::from_value(json!({
            "base_revision": "r17", "values": {"my_handle": "zzz"},
            "secrets": {"api_token": "xoxp-123", "old_token": null}
        }))
        .unwrap();
        let debug = format!("{put:?}");
        assert!(!debug.contains("xoxp-123"), "{debug}");
        assert!(debug.contains("Secret(***)"));
        let token = put.secrets.get("api_token").unwrap().as_ref().unwrap();
        assert_eq!(token.expose(), "xoxp-123");
        assert_eq!(put.secrets.get("old_token"), Some(&None));
        assert_eq!(
            serde_json::to_value(&put).unwrap()["secrets"]["api_token"],
            "xoxp-123"
        );
    }

    #[test]
    fn secret_zeroizes_and_implements_zeroize_on_drop() {
        fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
        assert_zeroize_on_drop::<Secret>();
        let mut s = Secret::new("xoxp-top-secret");
        assert_eq!(s.expose(), "xoxp-top-secret");
        s.zeroize();
        assert!(s.expose().is_empty());
    }
}
