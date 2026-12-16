//! Shape-strict comparison with the local API's goldens (`fixtures/local_api/`): the same keys
//! at every level (none missing, none extra), the same JSON types, and the same tags. Values
//! the test chose are compared by the test itself.

#![allow(dead_code)]

use std::path::PathBuf;

use serde_json::Value;

/// The strings that name a variant: equal in both.
const TAGS: &[&str] = &["state", "mode", "kind", "stream", "result", "code", "topic"];

pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api")
}

/// A golden file, whole.
pub fn load(path: &str) -> Value {
    let path = fixtures().join(path);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A method golden's response line.
pub fn method(name: &str) -> Value {
    load(&format!("methods/{name}.json"))["response"].clone()
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// How `actual` differs in shape from `golden`, each difference with its path; empty when they
/// agree. Arrays: both empty or both not; every actual element has the shape of some golden
/// one, and every golden element's shape is among the actual ones.
pub fn diff(golden: &Value, actual: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk(golden, actual, "$", &mut out);
    out
}

fn walk(golden: &Value, actual: &Value, at: &str, out: &mut Vec<String>) {
    if kind(golden) != kind(actual) {
        out.push(format!(
            "{at}: {} where the golden has {}",
            kind(actual),
            kind(golden)
        ));
        return;
    }
    match (golden, actual) {
        (Value::Object(g), Value::Object(a)) => {
            for key in g.keys().filter(|k| !a.contains_key(*k)) {
                out.push(format!("{at}.{key}: missing"));
            }
            for key in a.keys().filter(|k| !g.contains_key(*k)) {
                out.push(format!("{at}.{key}: extra ({})", a[key]));
            }
            for (key, g) in g {
                let Some(a) = a.get(key) else { continue };
                if TAGS.contains(&key.as_str())
                    && let (Value::String(gs), Value::String(as_)) = (g, a)
                    && gs != as_
                {
                    out.push(format!("{at}.{key}: `{as_}` where the golden has `{gs}`"));
                    continue;
                }
                walk(g, a, &format!("{at}.{key}"), out);
            }
        }
        (Value::Array(g), Value::Array(a)) => {
            if g.is_empty() != a.is_empty() {
                out.push(format!(
                    "{at}: {} elements where the golden has {}",
                    a.len(),
                    g.len()
                ));
                return;
            }
            for (i, a) in a.iter().enumerate() {
                if let Some(best) = closest(g, a) {
                    walk(best, a, &format!("{at}[{i}]"), out);
                }
            }
            for (i, g) in g.iter().enumerate() {
                if !a.iter().any(|a| diff(g, a).is_empty()) {
                    let near = closest(a, g).map(|a| diff(g, a)).unwrap_or_default();
                    out.push(format!(
                        "{at}: no element has the shape of the golden's [{i}]: {near:?}"
                    ));
                }
            }
        }
        _ => {}
    }
}

/// The element of `of` whose shape is nearest `to`.
fn closest<'a>(of: &'a [Value], to: &Value) -> Option<&'a Value> {
    of.iter().min_by_key(|g| diff(g, to).len())
}

/// Panics with every difference.
#[track_caller]
pub fn assert_shape(what: &str, golden: &Value, actual: &Value) {
    let d = diff(golden, actual);
    assert!(
        d.is_empty(),
        "{what}: the shape differs from the golden:\n  {}\nactual: {actual}",
        d.join("\n  ")
    );
}
