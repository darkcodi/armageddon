//! Values with a §18 limit: bounded texts, lists and JSON. Each is checked whenever it is built,
//! and a value over its limit is `too_large`.

use std::borrow::Cow;
use std::io;
use std::marker::PhantomData;
use std::ops::Deref;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::limits::{
    InvalidValue, MAX_ACTION_TEXT_CHARS, MAX_CONTEXT_TEXT_BYTES, MAX_FIELD_STRING_BYTES,
    MAX_RAW_BYTES, MAX_RESULT_BYTES, MAX_TEXT_BYTES,
};
use crate::macros::checked_string;

checked_string! {
    /// An event's `text`: at most 64 KiB (SPEC §10.1, §18). A bridge cuts a longer text and sets
    /// `truncated`.
    pub struct Text;
    check = |value| bytes_at_most(value, "text", MAX_TEXT_BYTES);
    schema = {"type": "string", "maxLength": MAX_TEXT_BYTES, "description": "At most 64 KiB (65,536 bytes) of UTF-8"};
}

checked_string! {
    /// The `text` of one `context` entry: at most 8 KiB (SPEC §10.1).
    pub struct ContextText;
    check = |value| bytes_at_most(value, "context text", MAX_CONTEXT_TEXT_BYTES);
    schema = {"type": "string", "maxLength": MAX_CONTEXT_TEXT_BYTES, "description": "At most 8 KiB (8,192 bytes) of UTF-8"};
}

checked_string! {
    /// A string in an event's `fields`: at most 4 KiB (SPEC §18).
    pub struct FieldString;
    check = |value| bytes_at_most(value, "field string", MAX_FIELD_STRING_BYTES);
    schema = {"type": "string", "maxLength": MAX_FIELD_STRING_BYTES, "description": "At most 4 KiB (4,096 bytes) of UTF-8"};
}

checked_string! {
    /// The text of an action: at most 40,000 characters (SPEC §15.2).
    pub struct ActionText;
    check = |value| {
        let chars = value.chars().count();
        if chars > MAX_ACTION_TEXT_CHARS {
            return Err(InvalidValue::too_large("action text", chars, MAX_ACTION_TEXT_CHARS, "characters"));
        }
        Ok(())
    };
    schema = {"type": "string", "maxLength": MAX_ACTION_TEXT_CHARS, "description": "At most 40,000 characters"};
}

fn bytes_at_most(value: &str, what: &str, limit: usize) -> Result<(), InvalidValue> {
    if value.len() > limit {
        return Err(InvalidValue::too_large(what, value.len(), limit, "bytes"));
    }
    Ok(())
}

/// A list of at most `MAX` items. More is `too_large`; `null` and an omitted list are the empty
/// list where the field says so (`serde_util::or_default`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Bounded<T, const MAX: usize>(Vec<T>);

impl<T, const MAX: usize> Bounded<T, MAX> {
    /// The empty list.
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }

    /// Adds an item, unless the list is full.
    pub fn try_push(&mut self, item: T) -> Result<(), InvalidValue> {
        if self.0.len() >= MAX {
            return Err(InvalidValue::too_large(
                "list",
                self.0.len() + 1,
                MAX,
                "items",
            ));
        }
        self.0.push(item);
        Ok(())
    }
}

impl<T, const MAX: usize> Default for Bounded<T, MAX> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const MAX: usize> Deref for Bounded<T, MAX> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<T, const MAX: usize> TryFrom<Vec<T>> for Bounded<T, MAX> {
    type Error = InvalidValue;

    fn try_from(items: Vec<T>) -> Result<Self, InvalidValue> {
        if items.len() > MAX {
            return Err(InvalidValue::too_large("list", items.len(), MAX, "items"));
        }
        Ok(Self(items))
    }
}

impl<T, const MAX: usize> From<Bounded<T, MAX>> for Vec<T> {
    fn from(list: Bounded<T, MAX>) -> Self {
        list.0
    }
}

impl<'a, T, const MAX: usize> IntoIterator for &'a Bounded<T, MAX> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<T, const MAX: usize> IntoIterator for Bounded<T, MAX> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<T: Serialize, const MAX: usize> Serialize for Bounded<T, MAX> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>, const MAX: usize> Deserialize<'de> for Bounded<T, MAX> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let items = deserializer.deserialize_seq(LimitedSeq::<T, MAX>(PhantomData))?;
        Ok(Self(items))
    }
}

impl<T: JsonSchema, const MAX: usize> JsonSchema for Bounded<T, MAX> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        format!("Bounded_{}_{MAX}", T::schema_name()).into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = Vec::<T>::json_schema(generator);
        schema.insert("maxItems".to_owned(), json!(MAX));
        schema
    }
}

/// A batch of 1 to `MAX` items: the body of a push (SPEC §8.2–§8.4). More is `too_large`, which
/// rejects the whole body.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Batch<T, const MAX: usize>(Vec<T>);

impl<T, const MAX: usize> Batch<T, MAX> {
    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<T, const MAX: usize> Deref for Batch<T, MAX> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<T, const MAX: usize> TryFrom<Vec<T>> for Batch<T, MAX> {
    type Error = InvalidValue;

    fn try_from(items: Vec<T>) -> Result<Self, InvalidValue> {
        if items.is_empty() {
            return Err(InvalidValue::invalid("batch", "it is empty"));
        }
        if items.len() > MAX {
            return Err(InvalidValue::too_large("batch", items.len(), MAX, "items"));
        }
        Ok(Self(items))
    }
}

impl<'a, T, const MAX: usize> IntoIterator for &'a Batch<T, MAX> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<T, const MAX: usize> IntoIterator for Batch<T, MAX> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<T: Serialize, const MAX: usize> Serialize for Batch<T, MAX> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>, const MAX: usize> Deserialize<'de> for Batch<T, MAX> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let items = deserializer.deserialize_seq(LimitedSeq::<T, MAX>(PhantomData))?;
        if items.is_empty() {
            return Err(de::Error::custom(InvalidValue::invalid(
                "batch",
                "it is empty",
            )));
        }
        Ok(Self(items))
    }
}

impl<T: JsonSchema, const MAX: usize> JsonSchema for Batch<T, MAX> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        format!("Batch_{}_{MAX}", T::schema_name()).into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = Vec::<T>::json_schema(generator);
        schema.insert("minItems".to_owned(), json!(1));
        schema.insert("maxItems".to_owned(), json!(MAX));
        schema
    }
}

/// Reads a sequence and stops at the first item over `MAX`, so a huge list costs no more than
/// `MAX` items.
struct LimitedSeq<T, const MAX: usize>(PhantomData<T>);

impl<'de, T: Deserialize<'de>, const MAX: usize> Visitor<'de> for LimitedSeq<T, MAX> {
    type Value = Vec<T>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a list of at most {MAX} items")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX));
        while let Some(item) = seq.next_element()? {
            if items.len() == MAX {
                let size = MAX + 1 + seq.size_hint().unwrap_or(0);
                return Err(de::Error::custom(InvalidValue::too_large(
                    "list", size, MAX, "items",
                )));
            }
            items.push(item);
        }
        Ok(items)
    }
}

/// Any JSON value of at most `MAX_BYTES` bytes, measured as compact JSON: an event's `raw`, a
/// request's `result`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedJson<const MAX_BYTES: usize>(Value);

/// An event's `raw` (SPEC §10.1): at most 256 KiB.
pub type Raw = BoundedJson<MAX_RAW_BYTES>;

/// A request's `result` (SPEC §13.3): at most 4 MiB.
pub type RequestResult = BoundedJson<MAX_RESULT_BYTES>;

impl<const MAX_BYTES: usize> BoundedJson<MAX_BYTES> {
    pub fn as_value(&self) -> &Value {
        &self.0
    }

    pub fn into_value(self) -> Value {
        self.0
    }
}

impl<const MAX_BYTES: usize> TryFrom<Value> for BoundedJson<MAX_BYTES> {
    type Error = InvalidValue;

    fn try_from(value: Value) -> Result<Self, InvalidValue> {
        let size = compact_size(&value);
        if size > MAX_BYTES {
            return Err(InvalidValue::too_large(
                "JSON value",
                size,
                MAX_BYTES,
                "bytes",
            ));
        }
        Ok(Self(value))
    }
}

impl<const MAX_BYTES: usize> Deref for BoundedJson<MAX_BYTES> {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.0
    }
}

impl<const MAX_BYTES: usize> Serialize for BoundedJson<MAX_BYTES> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, const MAX_BYTES: usize> Deserialize<'de> for BoundedJson<MAX_BYTES> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::try_from(value).map_err(de::Error::custom)
    }
}

impl<const MAX_BYTES: usize> JsonSchema for BoundedJson<MAX_BYTES> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        format!("BoundedJson_{MAX_BYTES}").into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        crate::serde_util::schema(json!({
            "description": format!("Any JSON, at most {MAX_BYTES} bytes as compact JSON")
        }))
    }
}

/// The length of `value` written as compact JSON, without writing it anywhere.
pub(crate) fn compact_size(value: &Value) -> usize {
    struct Count(usize);
    impl io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Writing a `Value` to a sink that never fails can't fail.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bounded_text_is_too_large_one_past_its_limit() {
        fn check<T>(limit: usize, unit_char: &str)
        where
            T: TryFrom<String, Error = InvalidValue> + std::fmt::Debug,
        {
            assert!(T::try_from(unit_char.repeat(limit)).is_ok());
            let err = T::try_from(unit_char.repeat(limit + 1)).unwrap_err();
            assert!(err.is_too_large(), "{err}");
        }
        check::<Text>(MAX_TEXT_BYTES, "a");
        check::<ContextText>(MAX_CONTEXT_TEXT_BYTES, "a");
        check::<FieldString>(MAX_FIELD_STRING_BYTES, "a");
        // Characters, not bytes: 40,000 two-byte characters fit.
        check::<ActionText>(MAX_ACTION_TEXT_CHARS, "é");
        // Bytes, not characters: a text of 32 Ki two-byte characters is at the limit.
        assert!(Text::try_from("é".repeat(MAX_TEXT_BYTES / 2)).is_ok());
        assert!(
            Text::try_from(format!("{}a", "é".repeat(MAX_TEXT_BYTES / 2)))
                .unwrap_err()
                .is_too_large()
        );
    }

    #[test]
    fn bounded_lists_are_too_large_past_their_limit() {
        let ok: Bounded<u8, 3> = serde_json::from_str("[1,2,3]").unwrap();
        assert_eq!(&*ok, &[1, 2, 3]);
        let err = serde_json::from_str::<Bounded<u8, 3>>("[1,2,3,4]").unwrap_err();
        assert!(err.to_string().starts_with("too large: "), "{err}");
        assert!(
            Bounded::<u8, 3>::try_from(vec![0; 4])
                .unwrap_err()
                .is_too_large()
        );
        let mut list = Bounded::<u8, 1>::new();
        list.try_push(1).unwrap();
        assert!(list.try_push(2).unwrap_err().is_too_large());
    }

    #[test]
    fn batches_hold_one_to_max() {
        assert!(serde_json::from_str::<Batch<u8, 2>>("[1,2]").is_ok());
        let empty = serde_json::from_str::<Batch<u8, 2>>("[]").unwrap_err();
        assert!(!empty.to_string().starts_with("too large: "), "{empty}");
        let over = serde_json::from_str::<Batch<u8, 2>>("[1,2,3]").unwrap_err();
        assert!(over.to_string().starts_with("too large: "), "{over}");
    }

    #[test]
    fn bounded_json_measures_compact_json() {
        let at_limit = json!("a".repeat(8 - 2));
        assert_eq!(compact_size(&at_limit), 8);
        assert!(BoundedJson::<8>::try_from(at_limit).is_ok());
        let over = BoundedJson::<8>::try_from(json!("a".repeat(7))).unwrap_err();
        assert!(over.is_too_large());
        let raw: Raw = serde_json::from_str(r#"{ "a" : [ 1 , 2 ] }"#).unwrap();
        assert_eq!(compact_size(&raw), r#"{"a":[1,2]}"#.len());
    }
}
