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
    MAX_LABEL_CHARS, MAX_MESSAGE_CHARS, MAX_RAW_BYTES, MAX_RESULT_BYTES, MAX_TEXT_BYTES,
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

/// The characters a text can't show safely: Unicode 18.0's Default_Ignorable_Code_Point
/// (DerivedCoreProperties.txt), every Cc and Cf (UnicodeData.txt), and U+2028 and U+2029.
/// That is bidi controls, zero-width characters, the Hangul fillers, variation selectors,
/// tag characters and the rest of U+E0000–E0FFF: what is drawn as nothing, or reorders what
/// is drawn. Sorted, not overlapping, inclusive.
pub const ESCAPED: [(u32, u32); 27] = [
    (0x0000, 0x001F),
    (0x007F, 0x009F),
    (0x00AD, 0x00AD),
    (0x034F, 0x034F),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x115F, 0x1160),
    (0x17B4, 0x17B5),
    (0x180B, 0x180F),
    (0x200B, 0x200F),
    (0x2028, 0x202E),
    (0x2060, 0x206F),
    (0x3164, 0x3164),
    (0xFE00, 0xFE0F),
    (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0),
    (0xFFF0, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0000, 0xE0FFF),
];

/// Whether `c` is one of [`ESCAPED`]: refused in a hello's short texts (SPEC §8.1), cleaned
/// from runtime messages, and written as an escape in an agent's data block.
pub fn is_escaped(c: char) -> bool {
    let c = u32::from(c);
    ESCAPED
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// What a character of [`ESCAPED`] is, by what [`cleaned`] does with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escaped {
    /// A line break or tab: a run of them, with the spaces around it, is one space.
    Break,
    /// Another control character (Cc): removed.
    Control,
    /// One that hides or reorders what is shown (format, bidi, invisible): removed.
    Hiding,
}

impl Escaped {
    /// Which kind `c` is; `None` if it isn't one of [`ESCAPED`].
    pub fn of(c: char) -> Option<Self> {
        if matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}'
        ) {
            Some(Self::Break)
        } else if !is_escaped(c) {
            None
        } else if c.is_control() {
            Some(Self::Control)
        } else {
            Some(Self::Hiding)
        }
    }

    /// What one is, after its code point: "U+000A, a line break or tab".
    pub fn named(self) -> &'static str {
        match self {
            Self::Break => "a line break or tab",
            Self::Control => "a control character",
            Self::Hiding => "which hides or reorders what is shown",
        }
    }
}

/// Removes every character of [`ESCAPED`]: for text shown as such (a model's `why_now`).
pub fn without_escaped(text: &str) -> String {
    text.chars().filter(|c| !is_escaped(*c)).collect()
}

/// Why `text` can't be one of a hello's short texts (SPEC §8.1): over `max` characters, or
/// holding a character of [`ESCAPED`], the first named by its code point and its kind. `None`
/// if it can.
pub fn short_text_problem(text: &str, max: usize) -> Option<String> {
    if let Some((c, kind)) = text.chars().find_map(|c| Some((c, Escaped::of(c)?))) {
        return Some(format!("holds U+{:04X}, {}", u32::from(c), kind.named()));
    }
    let chars = text.chars().count();
    (chars > max).then(|| format!("{chars} characters; at most {max}"))
}

/// What is kept of a runtime message (SPEC §8.5, §9.1): each run of line breaks and tabs, with
/// the spaces around it, one space, so two lines don't run together; the other characters of
/// [`ESCAPED`] dropped; the ends trimmed; and cut to at most `max` characters with "…" where
/// it was cut.
pub fn cleaned(text: &str, max: usize) -> String {
    let is_break = |c: char| Escaped::of(c) == Some(Escaped::Break);
    let mut kept = String::with_capacity(text.len());
    // Inside a run of breaks: what follows starts after one space.
    let mut run = false;
    for c in text.chars() {
        if is_break(c) {
            if !run {
                kept.truncate(kept.trim_end_matches(' ').len());
                run = true;
            }
        } else if is_escaped(c) || (run && c == ' ') {
            // Dropped; inside a run, it doesn't end it.
        } else {
            if run {
                kept.push(' ');
                run = false;
            }
            kept.push(c);
        }
    }
    let kept = kept.trim().to_owned();
    if kept.chars().count() <= max {
        return kept;
    }
    let mut cut: String = kept.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// A runtime `message`, [`cleaned`] to [`MAX_MESSAGE_CHARS`] as it is read.
pub fn cleaned_message<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.map(|m| cleaned(&m, MAX_MESSAGE_CHARS)))
}

/// A required line of free text, [`cleaned`] to [`MAX_MESSAGE_CHARS`] as it is read.
pub fn cleaned_line<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(cleaned(&String::deserialize(d)?, MAX_MESSAGE_CHARS))
}

/// At most [`MAX_NAMED`] names, each [`cleaned`] to [`MAX_LABEL_CHARS`], as they are read.
pub fn cleaned_names<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Vec::<String>::deserialize(d)?
        .iter()
        .take(MAX_NAMED)
        .map(|name| cleaned(name, MAX_LABEL_CHARS))
        .collect())
}

/// The most names a daemon line lists; the rest are counted.
pub const MAX_NAMED: usize = 3;

/// A health answer's `version`, [`cleaned`] to [`MAX_LABEL_CHARS`] as it is read.
pub fn cleaned_version<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.map(|v| cleaned(&v, MAX_LABEL_CHARS)))
}

/// A remote's short text, [`cleaned`] to [`MAX_LABEL_CHARS`] as it is read; `None` when nothing
/// is left of it.
pub fn cleaned_label<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .map(|v| cleaned(&v, MAX_LABEL_CHARS))
        .filter(|v| !v.is_empty()))
}

/// [`cleaned_label`], boxed: for a field that must stay small.
pub fn cleaned_label_boxed<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<str>>, D::Error> {
    Ok(cleaned_label(d)?.map(String::into_boxed_str))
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

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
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

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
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
    fn the_table_is_sorted_and_apart() {
        for w in ESCAPED.windows(2) {
            let [(a0, a1), (b0, _)] = [w[0], w[1]];
            assert!(a0 <= a1 && a1 + 1 < b0, "{w:x?}");
        }
        for c in [
            '\u{0}',
            '\u{7f}',
            '\u{9f}',
            '\u{202e}',
            '\u{3164}',
            '\u{e0041}',
            '\u{2029}',
        ] {
            assert!(is_escaped(c), "{c:?}");
        }
        for c in [
            'a',
            ' ',
            'é',
            'Я',
            '＜',
            '‹',
            '\u{a0}',
            '\u{2027}',
            '\u{e1000}',
        ] {
            assert!(!is_escaped(c), "{c:?}");
        }
    }

    #[test]
    fn a_short_text_is_refused_past_its_bound_or_with_a_character_it_cant_show() {
        assert_eq!(short_text_problem(&"é".repeat(100), 100), None);
        assert_eq!(
            short_text_problem(&"é".repeat(101), 100).as_deref(),
            Some("101 characters; at most 100")
        );
        // Each named by what it is: a break hides nothing.
        let hides = "which hides or reorders what is shown";
        for (text, said) in [
            ("abc\u{202e}cba", format!("holds U+202E, {hides}")),
            (
                "line\u{2028}two",
                "holds U+2028, a line break or tab".to_owned(),
            ),
            ("line\ntwo", "holds U+000A, a line break or tab".to_owned()),
            ("tab\there", "holds U+0009, a line break or tab".to_owned()),
            ("bell\u{7}", "holds U+0007, a control character".to_owned()),
            ("c1\u{9b}", "holds U+009B, a control character".to_owned()),
            ("zero\u{200b}width", format!("holds U+200B, {hides}")),
            ("tag\u{e0041}", format!("holds U+E0041, {hides}")),
        ] {
            assert_eq!(short_text_problem(text, 100), Some(said));
        }
        assert_eq!(Escaped::of('a'), None);
    }

    #[test]
    fn a_runtime_message_is_cleaned_and_cut_at_its_bound() {
        assert_eq!(cleaned("ok", 300), "ok");
        assert_eq!(cleaned(&"a".repeat(300), 300), "a".repeat(300));
        let cut = cleaned(&"я".repeat(301), 300);
        assert_eq!(cut.chars().count(), 300);
        assert!(cut.ends_with("я…"), "{cut}");
        assert_eq!(cleaned("evil\u{202e}txt.exe\u{2029}", 300), "eviltxt.exe");
        // A line break, with the spaces around it, is one space: words don't run together.
        assert_eq!(
            cleaned("Rate-limited\nRetry at 10:40", 300),
            "Rate-limited Retry at 10:40"
        );
        assert_eq!(cleaned("a\r\n\r\nb", 300), "a b");
        assert_eq!(cleaned("a \u{2028} b", 300), "a b");
        assert_eq!(cleaned("a\t\u{b}\u{c}\u{85}\u{2029}b", 300), "a b");
        assert_eq!(cleaned("a\n\u{200b}\nb", 300), "a b");
        assert_eq!(cleaned("  \n first line \n", 300), "first line");
        // Kept within a line: the spaces a message has there.
        assert_eq!(cleaned("a  b", 300), "a  b");
        // Cleaned first, then cut: what is dropped doesn't count.
        let padded = format!("{}{}", "\u{200b}".repeat(50), "b".repeat(300));
        assert_eq!(cleaned(&padded, 300), "b".repeat(300));
    }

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
