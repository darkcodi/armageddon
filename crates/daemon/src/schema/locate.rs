//! The locator: a schema that finds where a value breaks a bridge schema without building the
//! error lists `anyOf` and `oneOf` carry.
//!
//! When `anyOf` or `oneOf` fails, the validator collects every branch's errors, and their
//! branches' errors, the whole way down: for a branch over a big array, an error per item; for
//! branches that share a `$ref`, the shared part once per path. Telling where a value breaks needs
//! none of that. So the locator is the bridge's schema embedded whole (under its own `$id`, so
//! its references still resolve inside it), plus a *view* of each subschema `validate` walks into:
//!
//! - `anyOf: [A…]` becomes `allOf: [{"not": {"allOf": [{"not": A1}, …]}}]`, which holds exactly
//!   when `anyOf` does; `not` asks its subschema only whether it holds, and builds no errors;
//! - `oneOf: [A…]` becomes the same, its "at least one" half;
//! - what `validate` only asks whether it holds (`not`, `if`, `contains`, the branches above)
//!   points at the bridge's own subschema, untouched;
//! - what it walks into points at that subschema's view.
//!
//! Each change only accepts more, and what is only asked whether it holds is the original, so a
//! view that rejects a value at a place means the bridge's schema rejects it there: an error the
//! locator reports is a true one. When it reports none though the bridge's schema rejects the
//! value (two `oneOf` branches both hold), the caller says so without a place.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::graph::Graph;

/// The `$id` the bridge's schema is embedded under.
const ORIGINAL_ID: &str = "urn:armageddon:bridge-schema";
/// Where in the locator's `$defs` the bridge's schema is.
const ORIGINAL: &str = "armageddon-original";
/// The `$comment` on the `not` a rewritten `anyOf` or `oneOf` becomes, with its keyword after it.
pub const MARK: &str = "armageddon-rewrote:";

/// The keywords a view keeps as they are: those that check the value itself. The others are
/// applicators the view rewrites, or annotations, identifiers and unknown words, which check
/// nothing.
const ASSERTIONS: [&str; 20] = [
    "type",
    "enum",
    "const",
    "multipleOf",
    "maximum",
    "exclusiveMaximum",
    "minimum",
    "exclusiveMinimum",
    "maxLength",
    "minLength",
    "pattern",
    "maxItems",
    "minItems",
    "uniqueItems",
    "maxContains",
    "minContains",
    "maxProperties",
    "minProperties",
    "required",
    "dependentRequired",
];

/// The locator for `schema`, whose graph is `graph`.
pub fn locator(graph: &Graph<'_>, schema: &Value) -> Value {
    let mut views = Views {
        graph,
        names: HashMap::new(),
        defs: Map::new(),
        pending: Vec::new(),
    };
    let root = views.build(0);
    while let Some(node) = views.pending.pop() {
        let view = views.build(node);
        if let Some(name) = views.names.get(&node) {
            views.defs.insert(name.clone(), view);
        }
    }
    let mut original = schema.clone();
    if let Value::Object(map) = &mut original {
        map.insert("$id".to_owned(), json!(ORIGINAL_ID));
    }
    views.defs.insert(ORIGINAL.to_owned(), original);
    match root {
        Value::Object(mut map) => {
            map.insert("$defs".to_owned(), Value::Object(views.defs));
            Value::Object(map)
        }
        // A boolean schema has no keywords; `allOf` carries it beside the definitions.
        other => json!({"allOf": [other], "$defs": views.defs}),
    }
}

struct Views<'g, 's> {
    graph: &'g Graph<'s>,
    /// Each node with a view, and its name under `$defs`; the root's view is the locator itself.
    names: HashMap<usize, String>,
    defs: Map<String, Value>,
    pending: Vec<usize>,
}

impl Views<'_, '_> {
    /// A reference to `node`'s view, queueing the view to be built if it is new. The root's view
    /// is the locator's own root.
    fn view_of(&mut self, node: usize) -> Value {
        if node == 0 {
            return json!({"$ref": "#"});
        }
        // A boolean is its own view, kept where it is written: `additionalProperties: false`
        // reports at the object, as the bridge's schema does.
        if let Value::Bool(b) = self.graph.nodes[node].value {
            return Value::Bool(*b);
        }
        let next = self.names.len();
        let name = self
            .names
            .entry(node)
            .or_insert_with(|| {
                self.pending.push(node);
                format!("armageddon-view-{next}")
            })
            .clone();
        json!({"$ref": format!("#/$defs/{name}")})
    }

    /// A reference to the bridge's own subschema at `pointer`.
    fn original_at(&self, pointer: &str) -> Value {
        json!({"$ref": format!("{ORIGINAL_ID}#{}", fragment(pointer))})
    }

    /// The node at `pointer`, which the graph has: every subschema position is one of its nodes.
    fn node(&self, pointer: &str) -> Option<usize> {
        self.graph.at(pointer)
    }

    /// `node`'s view.
    fn build(&mut self, node: usize) -> Value {
        let (pointer, value) = {
            let n = &self.graph.nodes[node];
            (n.pointer.clone(), n.value)
        };
        let Value::Object(map) = value else {
            return value.clone();
        };
        let at = |keyword: &str, rest: &str| {
            format!("{pointer}/{}{rest}", super::graph::escape(keyword))
        };
        let mut out = Map::new();
        for keyword in ASSERTIONS {
            if let Some(v) = map.get(keyword) {
                out.insert(keyword.to_owned(), v.clone());
            }
        }
        let mut all_of = Vec::new();
        if let Some(Value::Array(subs)) = map.get("allOf") {
            for i in 0..subs.len() {
                if let Some(n) = self.node(&at("allOf", &format!("/{i}"))) {
                    all_of.push(self.view_of(n));
                }
            }
        }
        if let Some(target) = self.graph.nodes[node]
            .in_place
            .iter()
            .find(|(_, keyword)| *keyword == "$ref")
            .map(|&(to, _)| to)
        {
            all_of.push(self.view_of(target));
        }
        for keyword in ["anyOf", "oneOf"] {
            if let Some(Value::Array(subs)) = map.get(keyword) {
                let nots: Vec<Value> = (0..subs.len())
                    .map(|i| json!({"not": self.original_at(&at(keyword, &format!("/{i}")))}))
                    .collect();
                all_of
                    .push(json!({"not": {"$comment": format!("{MARK}{keyword}"), "allOf": nots}}));
            }
        }
        for keyword in ["not", "if", "contains"] {
            if map.contains_key(keyword) {
                out.insert(keyword.to_owned(), self.original_at(&at(keyword, "")));
            }
        }
        for keyword in [
            "then",
            "else",
            "additionalProperties",
            "items",
            "propertyNames",
        ] {
            if map.contains_key(keyword)
                && let Some(n) = self.node(&at(keyword, ""))
            {
                let view = self.view_of(n);
                out.insert(keyword.to_owned(), view);
            }
        }
        for keyword in ["properties", "patternProperties", "dependentSchemas"] {
            if let Some(Value::Object(subs)) = map.get(keyword) {
                let mut views = Map::new();
                for name in subs.keys() {
                    let child = format!("/{}", super::graph::escape(name));
                    if let Some(n) = self.node(&at(keyword, &child)) {
                        views.insert(name.clone(), self.view_of(n));
                    }
                }
                out.insert(keyword.to_owned(), Value::Object(views));
            }
        }
        if let Some(Value::Array(subs)) = map.get("prefixItems") {
            let mut views = Vec::new();
            for i in 0..subs.len() {
                if let Some(n) = self.node(&at("prefixItems", &format!("/{i}"))) {
                    views.push(self.view_of(n));
                }
            }
            out.insert("prefixItems".to_owned(), Value::Array(views));
        }
        if !all_of.is_empty() {
            out.insert("allOf".to_owned(), Value::Array(all_of));
        }
        Value::Object(out)
    }
}

/// A JSON pointer as a URI fragment: every byte a fragment can't hold as it is, `%`-escaped.
fn fragment(pointer: &str) -> String {
    let mut out = String::with_capacity(pointer.len());
    for &b in pointer.as_bytes() {
        let plain = b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&b);
        if plain {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_is_escaped_as_a_fragment() {
        assert_eq!(
            fragment("/properties/a b/50%/x#y/\u{e9}/a~1b"),
            "/properties/a%20b/50%25/x%23y/%C3%A9/a~1b"
        );
    }
}
