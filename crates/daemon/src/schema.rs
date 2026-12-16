//! The one place the daemon compiles a bridge's JSON Schema: hello's checks (SPEC §8.1), and
//! the vendor request kinds' params and results it runs (§13.4); action payloads later.
//!
//! A bridge's schema is data, and must not be able to stall the daemon (I2). So:
//! - it must be self-contained: a `$ref` or `$dynamicRef` outside it is refused, and nothing is
//!   ever fetched;
//! - it is draft 2020-12;
//! - its patterns run on the linear-time `regex` engine, each compiled to at most
//!   [`PATTERN_SIZE_LIMIT`]. A pattern that needs backtracking (a lookaround, a backreference)
//!   doesn't compile, so a hello carrying one is refused (SPEC §8.1), rather than a later match
//!   costing a million steps.

use jsonschema::{PatternOptions, Validator};
use serde_json::Value;

/// The draft every bridge schema is (SPEC §8.1, §14). A schema without `$schema` is taken as it.
pub const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// The most a pattern may compile to (SPEC §8.1).
pub const PATTERN_SIZE_LIMIT: usize = 1024 * 1024;

/// Why a schema was refused: where in it, as a path below the schema (`properties.a.pattern`,
/// empty for the whole), and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError {
    pub at: String,
    pub message: String,
}

impl SchemaError {
    fn whole(message: impl Into<String>) -> Self {
        Self {
            at: String::new(),
            message: message.into(),
        }
    }

    /// The path below `path`, the schema's own place: `settings_schema.properties.a.pattern`.
    pub fn path_below(&self, path: &str) -> String {
        if self.at.is_empty() {
            path.to_owned()
        } else if self.at.starts_with('[') {
            format!("{path}{}", self.at)
        } else {
            format!("{path}.{}", self.at)
        }
    }
}

/// A bridge schema, checked and compiled; nothing else in the daemon builds a validator.
pub fn compile(schema: &Value) -> Result<Validator, SchemaError> {
    if let Some(error) = outside_reference(schema) {
        return Err(error);
    }
    if let Some(draft) = schema.get("$schema") {
        let named = draft.as_str().map(|d| d.trim_end_matches('#'));
        if named != Some(DRAFT_2020_12) {
            return Err(SchemaError {
                at: "$schema".to_owned(),
                message: format!("schemas are draft 2020-12 ({DRAFT_2020_12})"),
            });
        }
    }
    if let Err(e) = jsonschema::draft202012::meta::validate(schema) {
        return Err(SchemaError {
            at: dotted(e.instance_path().as_str()),
            message: format!("not a JSON Schema: {e}"),
        });
    }
    jsonschema::draft202012::options()
        .with_pattern_options(PatternOptions::regex().size_limit(PATTERN_SIZE_LIMIT))
        .with_retriever(Refuse)
        .build(schema)
        .map_err(|e| {
            let at = dotted(e.instance_path().as_str());
            let message = if at.ends_with("pattern") || at.contains("patternProperties") {
                format!(
                    "a pattern must run in linear time: no lookaround or backreference, and at \
                     most {} KiB compiled ({e})",
                    PATTERN_SIZE_LIMIT / 1024
                )
            } else {
                format!("not a usable JSON Schema: {e}")
            };
            SchemaError { at, message }
        })
}

/// The first problem `value` has against `validator`, as `path: message`; `None` if valid.
pub fn first_problem(validator: &Validator, value: &Value) -> Option<String> {
    validator.iter_errors(value).next().map(|e| {
        let at = dotted(e.instance_path().as_str());
        if at.is_empty() {
            e.to_string()
        } else {
            format!("{at}: {e}")
        }
    })
}

/// A JSON pointer (`/properties/a/pattern`, `/items/0`) as SPEC's paths write it
/// (`properties.a.pattern`, `items[0]`).
fn dotted(pointer: &str) -> String {
    let mut out = String::new();
    for part in pointer.split('/').skip(1) {
        let part = part.replace("~1", "/").replace("~0", "~");
        if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
            out.push_str(&format!("[{part}]"));
        } else {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(&part);
        }
    }
    out
}

/// The first `$ref` or `$dynamicRef` that points outside the schema: anything but a fragment.
fn outside_reference(schema: &Value) -> Option<SchemaError> {
    let mut stack = vec![schema];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                for key in ["$ref", "$dynamicRef"] {
                    if let Some(Value::String(target)) = map.get(key)
                        && !target.starts_with('#')
                    {
                        return Some(SchemaError::whole(format!(
                            "refers outside itself ({key} {target}); a schema must be \
                             self-contained"
                        )));
                    }
                }
                stack.extend(map.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    None
}

/// A retriever that fetches nothing: the daemon never follows a bridge's schema anywhere.
struct Refuse;

impl jsonschema::Retrieve for Refuse {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!(
            "{} is outside the schema, and is never fetched",
            uri.as_str()
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn schemas_are_checked_without_fetching() {
        let ok = [
            json!({}),
            json!(true),
            json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/a"}},
                   "$defs": {"a": {"type": "string"}}}),
            json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"}),
            // A property named $ref is not a reference.
            json!({"properties": {"$ref": {"type": "string"}}}),
            // Linear patterns are fine.
            json!({"pattern": "^[a-z]+(-[a-z]+)*$"}),
            json!({"patternProperties": {"^x-[a-z]+$": {}}}),
        ];
        for schema in ok {
            assert_eq!(compile(&schema).err(), None, "{schema}");
        }
        let bad = [
            (json!(5), "", "not a JSON Schema"),
            (json!({"type": "nothing"}), "type", "not a JSON Schema"),
            (json!({"pattern": "("}), "pattern", "linear time"),
            (
                json!({"$ref": "https://example.com/s.json"}),
                "",
                "refers outside itself",
            ),
            (
                json!({"items": {"$ref": "other.json#/a"}}),
                "",
                "refers outside itself",
            ),
            (
                json!({"$dynamicRef": "file:///etc/passwd"}),
                "",
                "refers outside itself",
            ),
            (
                json!({"$ref": "#/$defs/missing"}),
                "",
                "not a usable JSON Schema",
            ),
            (
                json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
                "$schema",
                "draft 2020-12",
            ),
        ];
        for (schema, at, want) in bad {
            let error = compile(&schema).unwrap_err();
            assert_eq!(error.at, at, "{schema}: {error:?}");
            assert!(error.message.contains(want), "{schema}: {error:?}");
        }
    }

    #[test]
    fn a_pattern_that_needs_backtracking_never_compiles() {
        for (schema, at) in [
            (json!({"pattern": "^(?=a)a$"}), "pattern"),
            (json!({"pattern": "^(?=.*\\d)(?=.*[a-z]).{8,}$"}), "pattern"),
            (json!({"pattern": "a(?!b)"}), "pattern"),
            (json!({"pattern": "(?<=a)b"}), "pattern"),
            (json!({"pattern": "(?<!a)b"}), "pattern"),
            (json!({"pattern": "(a)\\1"}), "pattern"),
            (
                json!({"properties": {"name": {"pattern": "(\\w+) \\1"}}}),
                "properties.name.pattern",
            ),
            (
                json!({"prefixItems": [{"pattern": "(?=x)"}]}),
                "prefixItems[0].pattern",
            ),
            (
                json!({"patternProperties": {"(?=x)y": {}}}),
                "patternProperties.(?=x)y",
            ),
            (
                json!({"patternProperties": {"(a)\\1": {}}}),
                "patternProperties.(a)\\1",
            ),
        ] {
            let error = compile(&schema).unwrap_err();
            assert_eq!(error.at, at, "{schema}: {error:?}");
            assert!(error.message.contains("linear time"), "{schema}: {error:?}");
        }
    }

    #[test]
    fn a_pattern_over_the_size_limit_never_compiles() {
        // A counted repetition of a class: about 2 MiB compiled.
        let schema = json!({"pattern": "^(\\w{100}){1000}$"});
        let error = compile(&schema).unwrap_err();
        assert_eq!(error.at, "pattern", "{error:?}");
        assert!(compile(&json!({"pattern": "^(\\w{10}){10}$"})).is_ok());
    }

    #[test]
    fn problems_name_their_place() {
        let validator = compile(&json!({"type": "object", "properties": {
            "a": {"type": "array", "items": {"type": "string"}}}}))
        .unwrap();
        assert_eq!(first_problem(&validator, &json!({"a": ["x"]})), None);
        let problem = first_problem(&validator, &json!({"a": ["x", 3]})).unwrap();
        assert!(problem.starts_with("a[1]: "), "{problem}");
        assert_eq!(dotted("/a~1b/0/c~0d"), "a/b[0].c~d");
    }
}
