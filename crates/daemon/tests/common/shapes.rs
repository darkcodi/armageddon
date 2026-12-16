//! Schema shapes whose cost the daemon bounds (SPEC §8.1), shared by the tests that refuse them
//! at hello and the tests that time what is accepted.

#![allow(dead_code)]

use serde_json::{Map, Value, json};

fn reference(name: &str) -> Value {
    json!({"$ref": format!("#/$defs/{name}")})
}

/// `a_i = anyOf[a_i+1, a_i+1]` for `n` levels, ending in a number: `2^i` ways to `a_i`.
pub fn chain(n: usize) -> Value {
    let mut defs = Map::new();
    for i in 0..n {
        let next = reference(&format!("a{}", i + 1));
        defs.insert(format!("a{i}"), json!({"anyOf": [next.clone(), next]}));
    }
    defs.insert(format!("a{n}"), json!({"type": "number"}));
    json!({"$defs": defs, "$ref": "#/$defs/a0"})
}

/// Two chains crossing at each level: `a_i` and `b_i` both `anyOf[a_i+1, b_i+1]`.
pub fn crossing(n: usize) -> Value {
    let mut defs = Map::new();
    for i in 0..n {
        let branches = json!([
            reference(&format!("a{}", i + 1)),
            reference(&format!("b{}", i + 1))
        ]);
        defs.insert(format!("a{i}"), json!({"anyOf": branches.clone()}));
        defs.insert(format!("b{i}"), json!({"anyOf": branches}));
    }
    defs.insert(format!("a{n}"), json!({"type": "number"}));
    defs.insert(format!("b{n}"), json!({"type": "boolean"}));
    json!({"$defs": defs, "$ref": "#/$defs/a0"})
}

/// The ladder: a base `H = anyOf[base × ref L]`, with `L` false for numbers, under `levels` of
/// `a_i = anyOf[a_i+1, a_i+1]`; for an array of numbers. Within a distinct-subschema limit it
/// cost seconds and gigabytes at 6 to 14 levels; counted per path it is refused there.
pub fn ladder(levels: usize, base: usize) -> Value {
    let mut defs = Map::new();
    defs.insert("L".into(), json!({"type": "string"}));
    defs.insert("H".into(), json!({"anyOf": vec![reference("L"); base]}));
    for i in 0..levels {
        let next = reference(&format!("a{}", i + 1));
        defs.insert(format!("a{i}"), json!({"anyOf": [next.clone(), next]}));
    }
    defs.insert(format!("a{levels}"), reference("H"));
    json!({"$defs": defs, "type": "array",
           "items": {"anyOf": [reference("a0"), {"type": "number"}]}})
}

/// A recursion that follows the value through two branches: `t = anyOf[{c: t}, {c: t, required}]`.
pub fn following() -> Value {
    json!({"$defs": {"t": {"anyOf": [
        {"type": "object", "properties": {"c": {"$ref": "#/$defs/t"}}},
        {"type": "object", "properties": {"c": {"$ref": "#/$defs/t"}}, "required": ["c"]}
    ]}}, "$ref": "#/$defs/t"})
}

/// A comment tree whose kinds each recurse: `c` reached from both branches at every level.
pub fn comments_inside() -> Value {
    json!({"$defs": {"c": {"anyOf": [
        {"type": "object", "required": ["kind"], "properties": {
            "kind": {"const": "text"}, "text": {"type": "string"},
            "replies": {"type": "array", "items": {"$ref": "#/$defs/c"}}}},
        {"type": "object", "required": ["kind"], "properties": {
            "kind": {"const": "image"}, "url": {"type": "string"},
            "replies": {"type": "array", "items": {"$ref": "#/$defs/c"}}}}
    ]}}, "$ref": "#/$defs/c"})
}

/// The same tree with what its kinds share beside the `anyOf`: `c` once per level.
pub fn comments_beside() -> Value {
    json!({"$defs": {"c": {
        "type": "object",
        "required": ["kind"],
        "properties": {"replies": {"type": "array", "items": {"$ref": "#/$defs/c"}}},
        "anyOf": [
            {"properties": {"kind": {"const": "text"}, "text": {"type": "string"}}},
            {"properties": {"kind": {"const": "image"}, "url": {"type": "string"}}}
        ]
    }}, "$ref": "#/$defs/c"})
}

/// A comment `depth` replies deep, ending in `leaf`.
pub fn thread(depth: usize, leaf: Value) -> Value {
    let mut value = leaf;
    for _ in 0..depth {
        value = json!({"kind": "text", "text": "hi", "replies": [value]});
    }
    value
}

/// A vendor result as a bridge would describe one: a page of items, each one of four kinds
/// sharing a user and a reaction list, with a comment tree on the threads.
pub fn vendor_result() -> Value {
    json!({
        "$defs": {
            "user": {"type": "object", "required": ["id"], "properties": {
                "id": {"type": "string", "pattern": "^U[A-Z0-9]+$"},
                "name": {"type": "string", "maxLength": 200}}},
            "reactions": {"type": "array", "maxItems": 50, "items": {"type": "object",
                "properties": {"name": {"type": "string"}, "count": {"type": "integer", "minimum": 0}}}},
            "comment": {"type": "object", "required": ["by", "text"], "properties": {
                "by": {"$ref": "#/$defs/user"}, "text": {"type": "string"},
                "replies": {"type": "array", "items": {"$ref": "#/$defs/comment"}}}},
            "message": {"properties": {"kind": {"const": "message"}, "text": {"type": "string"},
                "by": {"$ref": "#/$defs/user"}, "reactions": {"$ref": "#/$defs/reactions"}}},
            "file": {"properties": {"kind": {"const": "file"}, "name": {"type": "string"},
                "size": {"type": "integer", "minimum": 0}, "by": {"$ref": "#/$defs/user"}}},
            "thread": {"properties": {"kind": {"const": "thread"},
                "comments": {"type": "array", "items": {"$ref": "#/$defs/comment"}}}},
            "event": {"properties": {"kind": {"const": "event"},
                "at": {"type": "string", "format": "date-time"},
                "status": {"enum": ["planned", "held", "cancelled"]}}}
        },
        "type": "object",
        "required": ["items"],
        "properties": {
            "cursor": {"type": ["string", "null"]},
            "items": {"type": "array", "items": {
                "type": "object", "required": ["kind"],
                "anyOf": [{"$ref": "#/$defs/message"}, {"$ref": "#/$defs/file"},
                          {"$ref": "#/$defs/thread"}, {"$ref": "#/$defs/event"}]}}
        }
    })
}

/// A page of `n` items of the four kinds, valid against [`vendor_result`].
pub fn vendor_page(n: usize) -> Value {
    let user = json!({"id": "U123ABC", "name": "Ada"});
    let items: Vec<Value> = (0..n)
        .map(|i| match i % 4 {
            0 => json!({"kind": "message", "text": "hello", "by": user,
                        "reactions": [{"name": "+1", "count": 2}]}),
            1 => json!({"kind": "file", "name": "a.pdf", "size": 1024, "by": user}),
            2 => json!({"kind": "thread", "comments": [{"by": user, "text": "a",
                        "replies": [{"by": user, "text": "b"}]}]}),
            _ => json!({"kind": "event", "at": "2026-12-15T10:00:00Z", "status": "held"}),
        })
        .collect();
    json!({"cursor": null, "items": items})
}
