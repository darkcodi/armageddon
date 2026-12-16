//! What the daemon checks in a hello beyond proto's [`Hello::check`] (SPEC §8.1): that every
//! schema is a self-contained JSON Schema, draft 2020-12, and that a URL-mode bridge announces
//! the address it was registered at.

use armageddon_core::store::Mode;
use armageddon_proto::hello::{Warning, WarningCode};
use armageddon_proto::{Hello, Problem};
use serde_json::Value;

/// The draft every schema in a hello is (SPEC §8.1, §14).
const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// Every problem in `hello`, for `422 invalid_hello`: proto's own checks, the schemas, and the
/// registered address. Compiling schemas is CPU work, so this runs on a blocking thread.
pub fn problems(hello: &Hello, registered: &Mode) -> Vec<Problem> {
    let mut problems = hello.check();
    if let Mode::Url(url) = registered
        && url.endpoint("") != hello.base_url.endpoint("")
    {
        problems.push(Problem::new(
            "base_url",
            format!(
                "this bridge is registered at {}; announce that address, or change the \
                 bridge's registration",
                url.as_str()
            ),
        ));
    }
    for (path, schema) in schemas(hello) {
        if let Some(problem) = check_schema(&path, schema) {
            problems.push(problem);
        }
    }
    problems
}

/// `unknown_event_kind` for each declared event kind SPEC §15.1 doesn't list, vendor kinds
/// included: events of it are stored but not interpreted.
pub fn warnings(hello: &Hello) -> Vec<Warning> {
    hello
        .event_kinds
        .iter()
        .filter(|kind| kind.standard().is_none())
        .map(|kind| Warning {
            code: WarningCode::UnknownEventKind,
            message: format!(
                "{kind} is not a known kind; events of it are stored but not interpreted"
            ),
        })
        .collect()
}

/// Every schema a hello carries, with its path.
fn schemas(hello: &Hello) -> Vec<(String, &Value)> {
    let mut out = Vec::new();
    if let Some(schema) = &hello.settings_schema {
        out.push(("settings_schema".to_owned(), schema));
    }
    for (i, action) in hello.action_kinds.iter().enumerate() {
        if let Some(schema) = &action.payload_schema {
            out.push((format!("action_kinds[{i}].payload_schema"), schema));
        }
    }
    for (i, request) in hello.request_kinds.iter().enumerate() {
        if let Some(schema) = &request.params_schema {
            out.push((format!("request_kinds[{i}].params_schema"), schema));
        }
        if let Some(schema) = &request.result_schema {
            out.push((format!("request_kinds[{i}].result_schema"), schema));
        }
    }
    out
}

/// What's wrong with one schema, if anything: a reference outside itself, another draft,
/// something the 2020-12 metaschema refuses, or something that doesn't compile. Nothing is
/// ever fetched.
fn check_schema(path: &str, schema: &Value) -> Option<Problem> {
    if let Some(problem) = outside_reference(path, schema) {
        return Some(problem);
    }
    if let Some(draft) = schema.get("$schema") {
        let named = draft.as_str().map(|d| d.trim_end_matches('#'));
        if named != Some(DRAFT_2020_12) {
            return Some(Problem::new(
                format!("{path}.$schema"),
                format!("schemas are draft 2020-12 ({DRAFT_2020_12})"),
            ));
        }
    }
    if let Err(e) = jsonschema::draft202012::meta::validate(schema) {
        return Some(Problem::new(path, format!("not a JSON Schema: {e}")));
    }
    match jsonschema::draft202012::options()
        .with_retriever(Refuse)
        .build(schema)
    {
        Ok(_) => None,
        Err(e) => Some(Problem::new(path, format!("not a usable JSON Schema: {e}"))),
    }
}

/// The first `$ref` or `$dynamicRef` that points outside the schema: anything but a fragment.
fn outside_reference(path: &str, schema: &Value) -> Option<Problem> {
    let mut stack = vec![schema];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                for key in ["$ref", "$dynamicRef"] {
                    if let Some(Value::String(target)) = map.get(key)
                        && !target.starts_with('#')
                    {
                        return Some(Problem::new(
                            path,
                            format!(
                                "refers outside itself ({key} {target}); a schema must be \
                                 self-contained"
                            ),
                        ));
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
        ];
        for schema in ok {
            assert_eq!(check_schema("s", &schema), None, "{schema}");
        }
        let bad = [
            (json!(5), "not a JSON Schema"),
            (json!({"type": "nothing"}), "not a JSON Schema"),
            (json!({"pattern": "("}), "JSON Schema"),
            (
                json!({"$ref": "https://example.com/s.json"}),
                "refers outside itself",
            ),
            (
                json!({"items": {"$ref": "other.json#/a"}}),
                "refers outside itself",
            ),
            (
                json!({"$dynamicRef": "file:///etc/passwd"}),
                "refers outside itself",
            ),
            (
                json!({"$ref": "#/$defs/missing"}),
                "not a usable JSON Schema",
            ),
            (
                json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
                "draft 2020-12",
            ),
        ];
        for (schema, want) in bad {
            let problem = check_schema("s", &schema).unwrap();
            assert!(problem.message.contains(want), "{schema}: {problem:?}");
        }
    }
}
