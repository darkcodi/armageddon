//! Properties of the JSON Canonicalization Scheme (RFC 8785) and the payload hash. The fixed
//! vectors of RFC 8785 are unit tests in `src/jcs.rs`.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// file's helpers are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt;

use armageddon_proto::PayloadHash;
use armageddon_proto::jcs::{self, MAX_SAFE_MAGNITUDE};
use proptest::prelude::*;
use serde::de::{Deserializer as _, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Number, Value};

fn json_value() -> impl Strategy<Value = Value> {
    let max = i64::try_from(MAX_SAFE_MAGNITUDE).unwrap();
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-max..=max).prop_map(|i| Value::Number(i.into())),
        any::<f64>()
            .prop_filter_map("finite", Number::from_f64)
            .prop_map(Value::Number),
        any::<String>().prop_map(Value::String),
    ];
    leaf.prop_recursive(4, 64, 8, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..8).prop_map(Value::Array),
            prop::collection::btree_map(any::<String>(), inner, 0..8)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

/// The keys of a JSON object, in the order the text has them.
fn key_order(text: &str) -> Vec<String> {
    struct Keys;
    impl<'de> Visitor<'de> for Keys {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<String>, A::Error> {
            let mut keys = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                map.next_value::<IgnoredAny>()?;
                keys.push(key);
            }
            Ok(keys)
        }
    }
    serde_json::Deserializer::from_str(text)
        .deserialize_map(Keys)
        .unwrap()
}

/// `value` with every integer outside ±2^53 read as a double. A whole double of 2^53 or more is
/// written as digits, as ECMAScript writes it, and serde_json reads those digits as an integer.
fn as_doubles(value: Value) -> Value {
    match value {
        Value::Number(n)
            if n.as_f64()
                .is_some_and(|d| d.abs() > MAX_SAFE_MAGNITUDE as f64)
                && !n.is_f64() =>
        {
            Value::Number(Number::from_f64(n.as_f64().unwrap()).unwrap())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(as_doubles).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, as_doubles(v))).collect())
        }
        other => other,
    }
}

/// `value` with every string emptied and every key replaced by its index.
fn strip_strings(value: Value) -> Value {
    match value {
        Value::String(_) => Value::String(String::new()),
        Value::Array(items) => Value::Array(items.into_iter().map(strip_strings).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .enumerate()
                .map(|(i, (_, v))| (i.to_string(), strip_strings(v)))
                .collect(),
        ),
        other => other,
    }
}

/// ECMAScript's `Number::toString` shape: no exponent from 1e-6 up to 1e21, an exponent outside.
fn ecmascript_number_shape(text: &str, value: f64) -> bool {
    let grammar =
        regex::Regex::new(r"^-?(0|[1-9][0-9]*)(\.[0-9]*[1-9])?(e[+-][1-9][0-9]*)?$").unwrap();
    let magnitude = value.abs();
    let plain = magnitude == 0.0 || (1e-6..1e21).contains(&magnitude);
    grammar.is_match(text) && text.contains('e') != plain
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    #[test]
    fn canonical_form_is_a_fixed_point(value in json_value()) {
        let canonical = jcs::to_string(&value).unwrap();
        let again = as_doubles(serde_json::from_str(&canonical).unwrap());
        prop_assert_eq!(jcs::to_string(&again).unwrap(), canonical);
    }

    #[test]
    fn canonical_form_has_no_whitespace_outside_strings(value in json_value()) {
        let canonical = jcs::to_string(&strip_strings(value)).unwrap();
        prop_assert!(!canonical.contains([' ', '\t', '\n', '\r']), "{}", canonical);
    }

    #[test]
    fn keys_are_sorted_by_utf16_code_units(keys in prop::collection::btree_set(any::<String>(), 0..16)) {
        let object: Map<String, Value> = keys.iter().map(|k| (k.clone(), Value::Null)).collect();
        let canonical = jcs::to_string(&Value::Object(object)).unwrap();
        let mut expected: Vec<String> = keys.into_iter().collect();
        expected.sort_by_key(|key| key.encode_utf16().collect::<Vec<u16>>());
        prop_assert_eq!(key_order(&canonical), expected);
    }

    #[test]
    fn bmp_and_astral_keys_sort_by_utf16(
        keys in prop::collection::btree_set(prop_oneof!["[\u{e000}-\u{ffff}]{1,2}", "[\u{10000}-\u{10ffff}]{1,2}", "[a-z]{1,2}"], 1..12)
    ) {
        let object: Map<String, Value> = keys.iter().map(|k| (k.clone(), Value::Null)).collect();
        let order = key_order(&jcs::to_string(&Value::Object(object)).unwrap());
        for pair in order.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            prop_assert!(a.encode_utf16().lt(b.encode_utf16()), "{:?} before {:?}", a, b);
        }
    }

    #[test]
    fn every_finite_double_reads_back_exactly(value in any::<f64>().prop_filter("finite", |d| d.is_finite())) {
        let number = Value::Number(Number::from_f64(value).unwrap());
        let text = jcs::to_string(&number).unwrap();
        let back: f64 = text.parse().unwrap();
        let expected = if value == 0.0 { 0.0 } else { value };
        prop_assert_eq!(back.to_bits(), expected.to_bits(), "{}", text);
        prop_assert!(ecmascript_number_shape(&text, value), "{}", text);
    }

    #[test]
    fn safe_integers_are_written_as_integers(value in -(1_i64 << 53)..=(1 << 53)) {
        prop_assert_eq!(jcs::to_string(&Value::Number(value.into())).unwrap(), value.to_string());
    }

    #[test]
    fn integers_past_2_53_are_refused(value in ((1_u64 << 53) + 1)..) {
        prop_assert!(jcs::to_string(&Value::Number(value.into())).is_err());
        if let Ok(negative) = i64::try_from(value) {
            prop_assert!(jcs::to_string(&Value::Number((-negative).into())).is_err());
        }
    }

    #[test]
    fn strings_read_back_and_carry_no_raw_control_characters(text in any::<String>()) {
        let canonical = jcs::to_string(&Value::String(text.clone())).unwrap();
        prop_assert_eq!(serde_json::from_str::<String>(&canonical).unwrap(), text);
        prop_assert!(!canonical.chars().any(|c| (c as u32) < 0x20));
    }

    #[test]
    fn payload_hash_ignores_key_order_and_sees_every_change(
        payload in prop::collection::btree_map("[a-z]{1,6}", any::<String>(), 1..6),
        extra in "[a-z]{7}",
    ) {
        let forward: Map<String, Value> = payload.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
        let backward: Map<String, Value> = payload.iter().rev().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
        let none = Map::new();
        let a = PayloadHash::of("x.test.kind", &Value::Object(forward.clone()), &none).unwrap();
        prop_assert_eq!(a, PayloadHash::of("x.test.kind", &Value::Object(backward), &none).unwrap());
        let mut changed = forward.clone();
        changed.insert(extra, Value::Null);
        prop_assert_ne!(a, PayloadHash::of("x.test.kind", &Value::Object(changed), &none).unwrap());
        let mut pre = Map::new();
        pre.insert("exists".to_owned(), Value::Bool(true));
        prop_assert_ne!(a, PayloadHash::of("x.test.kind", &Value::Object(forward), &pre).unwrap());
    }
}
