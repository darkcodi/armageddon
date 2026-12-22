//! The JSON Canonicalization Scheme (RFC 8785) for a `serde_json::Value`, and the payload hash an
//! approval binds (SPEC §12.2, plan §3.4).
//!
//! - Object keys are sorted by their UTF-16 code units, recursively; array order is kept.
//! - Strings are escaped as ECMAScript's `JSON.stringify` does: `\"`, `\\`, the short escapes
//!   `\b \t \n \f \r`, other characters below U+0020 as lowercase `\u00xx`, and everything else as
//!   it is.
//! - Numbers are IEEE 754 doubles written as ECMAScript's `Number.prototype.toString` writes them.
//!
//! One deliberate refusal: an integer outside ±2⁵³ is an error, not rounded to the nearest
//! double. SPEC §3 forbids such integers, and rounding would give two different payloads one
//! hash. A *double* of that size is fine, and is written as ECMAScript writes it: a whole one below
//! 10²¹ as plain digits. Those digits read back as an integer, so the canonical form isn't itself
//! input to [`to_string`]; a bridge hashes the body it received, never a canonical form.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};

/// The largest integer magnitude JSON numbers may carry (SPEC §3): 2⁵³.
pub const MAX_SAFE_MAGNITUDE: u64 = 1 << 53;

/// Why a value has no canonical form.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JcsError {
    /// An integer outside ±2⁵³ (SPEC §3).
    #[error("the integer {0} is outside ±2^53, which JSON numbers here must fit (SPEC §3)")]
    IntegerOutOfRange(Number),
    /// A number that isn't a finite double. `serde_json` doesn't build these, but its
    /// `arbitrary_precision` feature could.
    #[error("the number {0} isn't a finite double")]
    NotFinite(Number),
}

/// The canonical form of `value`.
pub fn to_string(value: &Value) -> Result<String, JcsError> {
    let mut out = String::new();
    write(value, &mut out)?;
    Ok(out)
}

/// Appends the canonical form of `value` to `out`. On an error, `out` holds a partial form.
pub fn write(value: &Value, out: &mut String) -> Result<(), JcsError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => write_number(number, out)?,
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => write_object(map, out)?,
    }
    Ok(())
}

fn write_object(map: &Map<String, Value>, out: &mut String) -> Result<(), JcsError> {
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    out.push('{');
    for (i, (key, item)) in entries.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(key, out);
        out.push(':');
        write(item, out)?;
    }
    out.push('}');
    Ok(())
}

fn write_number(number: &Number, out: &mut String) -> Result<(), JcsError> {
    let double = if let Some(int) = number.as_i64() {
        if int.unsigned_abs() > MAX_SAFE_MAGNITUDE {
            return Err(JcsError::IntegerOutOfRange(number.clone()));
        }
        // Exact: the magnitude is at most 2^53.
        int as f64
    } else if let Some(int) = number.as_u64() {
        if int > MAX_SAFE_MAGNITUDE {
            return Err(JcsError::IntegerOutOfRange(number.clone()));
        }
        int as f64
    } else {
        number
            .as_f64()
            .filter(|d| d.is_finite())
            .ok_or_else(|| JcsError::NotFinite(number.clone()))?
    };
    // ECMAScript writes -0 as "0", and so does ryu-js; the vectors check it.
    out.push_str(ryu_js::Buffer::new().format_finite(double));
    Ok(())
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if u32::from(c) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// SHA-256 over the canonical form of `{kind, payload, preconditions}`: what an approval binds,
/// and what a bridge compares when an idempotency key comes again (SPEC §12.2, plan §3.4).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PayloadHash([u8; 32]);

impl PayloadHash {
    /// Hashes an action's body. Omitted preconditions are `{}`.
    pub fn of(
        kind: &str,
        payload: &Value,
        preconditions: &Map<String, Value>,
    ) -> Result<Self, JcsError> {
        let canonical = canonical_body(kind, payload, preconditions)?;
        Ok(Self(Sha256::digest(canonical.as_bytes()).into()))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// The canonical form of `{"kind": kind, "payload": payload, "preconditions": preconditions}`,
/// written without building the object. The keys are already in UTF-16 order.
pub fn canonical_body(
    kind: &str,
    payload: &Value,
    preconditions: &Map<String, Value>,
) -> Result<String, JcsError> {
    let mut out = String::from("{\"kind\":");
    write_string(kind, &mut out);
    out.push_str(",\"payload\":");
    write(payload, &mut out)?;
    out.push_str(",\"preconditions\":");
    write_object(preconditions, &mut out)?;
    out.push('}');
    Ok(out)
}

impl fmt::Display for PayloadHash {
    /// 64 lowercase hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for PayloadHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PayloadHash({self})")
    }
}

/// A payload hash that isn't 64 lowercase hexadecimal digits.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a payload hash is 64 lowercase hexadecimal digits")]
pub struct InvalidPayloadHash;

impl FromStr for PayloadHash {
    type Err = InvalidPayloadHash;

    fn from_str(text: &str) -> Result<Self, InvalidPayloadHash> {
        fn nibble(c: u8) -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                _ => None,
            }
        }
        let digits = text.as_bytes();
        if digits.len() != 64 {
            return Err(InvalidPayloadHash);
        }
        let mut bytes = [0; 32];
        let (pairs, _) = digits.as_chunks::<2>();
        for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
            *byte = nibble(*high)
                .zip(nibble(*low))
                .map(|(h, l)| h << 4 | l)
                .ok_or(InvalidPayloadHash)?;
        }
        Ok(Self(bytes))
    }
}

impl Serialize for PayloadHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PayloadHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for PayloadHash {
    fn schema_name() -> Cow<'static, str> {
        "PayloadHash".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        crate::serde_util::schema(json!({"type": "string", "pattern": "^[0-9a-f]{64}$"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jcs(text: &str) -> String {
        to_string(&serde_json::from_str(text).unwrap()).unwrap()
    }

    /// RFC 8785 Appendix B: IEEE 754 bits and their canonical form.
    #[test]
    fn rfc_8785_appendix_b_numbers() {
        for (bits, expected) in [
            (0x0000000000000000_u64, "0"),
            (0x8000000000000000, "0"),
            (0x0000000000000001, "5e-324"),
            (0x8000000000000001, "-5e-324"),
            (0x7fefffffffffffff, "1.7976931348623157e+308"),
            (0xffefffffffffffff, "-1.7976931348623157e+308"),
            (0x4340000000000000, "9007199254740992"),
            (0xc340000000000000, "-9007199254740992"),
            (0x4430000000000000, "295147905179352830000"),
            (0x44b52d02c7e14af5, "9.999999999999997e+22"),
            (0x44b52d02c7e14af6, "1e+23"),
            (0x44b52d02c7e14af7, "1.0000000000000001e+23"),
            (0x444b1ae4d6e2ef4e, "999999999999999700000"),
            (0x444b1ae4d6e2ef4f, "999999999999999900000"),
            (0x444b1ae4d6e2ef50, "1e+21"),
            (0x3eb0c6f7a0b5ed8c, "9.999999999999997e-7"),
            (0x3eb0c6f7a0b5ed8d, "0.000001"),
            (0x41b3de4355555553, "333333333.3333332"),
            (0x41b3de4355555554, "333333333.33333325"),
            (0x41b3de4355555555, "333333333.3333333"),
            (0x41b3de4355555556, "333333333.3333334"),
            (0x41b3de4355555557, "333333333.33333343"),
            (0xbecbf647612f3696, "-0.0000033333333333333333"),
            (0x43143ff3c1cb0959, "1424953923781206.2"),
        ] {
            let number = Number::from_f64(f64::from_bits(bits)).unwrap();
            assert_eq!(
                to_string(&Value::Number(number)).unwrap(),
                expected,
                "{bits:016x}"
            );
        }
    }

    /// RFC 8785 §3.2.2 parsed, §3.2.3 canonical, §3.2.4 bytes.
    #[test]
    fn rfc_8785_section_3_2_example() {
        let input = r#"{
            "numbers": [333333333.33333329, 1E30, 4.50,
                        2e-3, 0.000000000000000000000000001],
            "string": "\u20ac$\u000F\u000aA'\u0042\u0022\u005c\\\"\/",
            "literals": [null, true, false]
        }"#;
        let canonical = jcs(input);
        assert_eq!(
            canonical,
            "{\"literals\":[null,true,false],\"numbers\":[333333333.3333333,1e+30,4.5,0.002,1e-27],\"string\":\"€$\\u000f\\nA'B\\\"\\\\\\\\\\\"/\"}"
        );
        let hex: String = canonical.bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            concat!(
                "7b226c69746572616c73223a5b6e756c6c2c747275652c66616c73655d2c226e756d62657273223a",
                "5b3333333333333333332e333333333333332c31652b33302c342e352c302e3030322c31652d3237",
                "5d2c22737472696e67223a22e282ac245c75303030665c6e4127425c225c5c5c5c5c222f227d"
            )
        );
    }

    /// RFC 8785 §3.2.3: sorting by UTF-16 code units.
    #[test]
    fn rfc_8785_sorting_example() {
        let input = r#"{
            "\u20ac": "Euro Sign",
            "\r": "Carriage Return",
            "\ufb33": "Hebrew Letter Dalet With Dagesh",
            "1": "One",
            "\ud83d\ude00": "Emoji: Grinning Face",
            "\u0080": "Control",
            "\u00f6": "Latin Small Letter O With Diaeresis"
        }"#;
        // Read the order from the text: serde_json's own map would sort by UTF-8 again.
        let text = jcs(input);
        let positions: Vec<usize> = [
            "Carriage Return",
            "One",
            "Control",
            "Latin Small Letter O With Diaeresis",
            "Euro Sign",
            "Emoji: Grinning Face",
            "Hebrew Letter Dalet With Dagesh",
        ]
        .iter()
        .map(|v| text.find(v).unwrap())
        .collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{text}");
    }

    #[test]
    fn numbers_at_the_edges() {
        assert_eq!(jcs("-0"), "0");
        assert_eq!(jcs("-0.0"), "0");
        assert_eq!(jcs("1e21"), "1e+21");
        assert_eq!(jcs("1e20"), "100000000000000000000");
        assert_eq!(jcs("1e-7"), "1e-7");
        assert_eq!(jcs("0.000001"), "0.000001");
        assert_eq!(jcs("1.0"), "1");
        assert_eq!(jcs("1.5e1"), "15");
        assert_eq!(jcs("9007199254740992"), "9007199254740992");
        assert_eq!(jcs("-9007199254740992"), "-9007199254740992");
        for out_of_range in [
            "9007199254740993",
            "-9007199254740993",
            "18446744073709551615",
        ] {
            let value: Value = serde_json::from_str(out_of_range).unwrap();
            assert!(
                matches!(to_string(&value), Err(JcsError::IntegerOutOfRange(_))),
                "{out_of_range}"
            );
        }
        // Too big for u64: serde_json reads it as a double, and JCS writes the double.
        assert_eq!(jcs("295147905179352825856"), "295147905179352830000");
    }

    #[test]
    fn escaping_matches_json_stringify() {
        let mut expected = String::new();
        for c in (0..0x80_u32).filter_map(char::from_u32) {
            let escaped = match c {
                '"' => "\\\"".to_owned(),
                '\\' => "\\\\".to_owned(),
                '\u{8}' => "\\b".to_owned(),
                '\t' => "\\t".to_owned(),
                '\n' => "\\n".to_owned(),
                '\u{c}' => "\\f".to_owned(),
                '\r' => "\\r".to_owned(),
                c if (c as u32) < 0x20 => format!("\\u{:04x}", c as u32),
                c => c.to_string(),
            };
            expected.push_str(&escaped);
        }
        let all: String = (0..0x80_u32).filter_map(char::from_u32).collect();
        assert_eq!(
            to_string(&Value::String(all)).unwrap(),
            format!("\"{expected}\"")
        );
        // DEL, U+2028, U+FFFF and an emoji stay as they are; `/` isn't escaped.
        let others = "\u{7f}\u{2028}\u{2029}\u{ffff}😀/";
        assert_eq!(to_string(&json!(others)).unwrap(), format!("\"{others}\""));
        assert_eq!(to_string(&json!("\u{1f}")).unwrap(), "\"\\u001f\"");
    }

    #[test]
    fn nesting_and_whitespace() {
        assert_eq!(
            jcs(r#" { "b" : [ 1 , { "d" : 1 , "c" : 2 } ] , "a" : { } , "" : [ ] } "#),
            r#"{"":[],"a":{},"b":[1,{"c":2,"d":1}]}"#
        );
        assert_eq!(
            jcs(r#"{"a":1,"aa":2,"ab":3,"":0}"#),
            r#"{"":0,"a":1,"aa":2,"ab":3}"#
        );
    }

    #[test]
    fn the_body_is_written_as_jcs_of_the_object() {
        let payload = json!({"text": "hi", "in": "slack:msg:C1:1.2", "n": 1.0});
        let preconditions = json!({"not_replied_since": "2026-12-15T10:00:00Z", "exists": true});
        let preconditions = preconditions.as_object().unwrap().clone();
        let body = canonical_body("message.reply", &payload, &preconditions).unwrap();
        let object =
            json!({"preconditions": preconditions, "kind": "message.reply", "payload": payload});
        assert_eq!(body, to_string(&object).unwrap());
    }

    #[test]
    fn payload_hash_binds_kind_payload_and_each_precondition() {
        let payload = json!({"in": "slack:msg:C1:1.2", "text": "hi"});
        let reordered = json!({"text": "hi", "in": "slack:msg:C1:1.2"});
        let mut pre = Map::new();
        pre.insert("exists".to_owned(), json!(true));
        let base = PayloadHash::of("message.reply", &payload, &pre).unwrap();
        assert_eq!(
            base,
            PayloadHash::of("message.reply", &reordered, &pre).unwrap()
        );
        assert_ne!(
            base,
            PayloadHash::of("message.send", &payload, &pre).unwrap()
        );
        assert_ne!(
            base,
            PayloadHash::of(
                "message.reply",
                &json!({"in": "slack:msg:C1:1.2", "text": "hi!"}),
                &pre
            )
            .unwrap()
        );
        assert_ne!(
            base,
            PayloadHash::of("message.reply", &payload, &Map::new()).unwrap()
        );
        let mut other = pre.clone();
        other.insert("exists".to_owned(), json!(false));
        assert_ne!(
            base,
            PayloadHash::of("message.reply", &payload, &other).unwrap()
        );
        // 1 and 1.0 are the same number, so the same payload.
        assert_eq!(
            PayloadHash::of("test.echo", &json!({"n": 1}), &Map::new()).unwrap(),
            PayloadHash::of("test.echo", &json!({"n": 1.0}), &Map::new()).unwrap()
        );
    }

    #[test]
    fn payload_hash_golden_value() {
        // `printf '%s' '{"kind":"test.echo","payload":{"text":"hi"},"preconditions":{}}' | sha256sum`
        let hash = PayloadHash::of("test.echo", &json!({"text": "hi"}), &Map::new()).unwrap();
        assert_eq!(
            canonical_body("test.echo", &json!({"text": "hi"}), &Map::new()).unwrap(),
            r#"{"kind":"test.echo","payload":{"text":"hi"},"preconditions":{}}"#
        );
        assert_eq!(hash.to_string(), GOLDEN);
        assert_eq!(GOLDEN.parse::<PayloadHash>().unwrap(), hash);
        assert_eq!(serde_json::to_value(hash).unwrap(), json!(GOLDEN));
        assert!("A".repeat(64).parse::<PayloadHash>().is_err());
        assert!("a".repeat(63).parse::<PayloadHash>().is_err());
    }

    const GOLDEN: &str = "d68d434d3c43cec4cddace54d48a31edaead568015fd6df02826ea3ccc446ccb";
}
