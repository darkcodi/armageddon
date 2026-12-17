//! Timestamps: RFC 3339, written in UTC with `Z` (SPEC §3).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;

use crate::limits::InvalidValue;

/// A moment, read from RFC 3339 and always written in UTC with `Z`, e.g. `2026-12-15T10:00:00Z`
/// or `2026-12-15T10:00:00.123Z`.
///
/// Reading accepts any RFC 3339 offset (`+02:00`, lowercase `t` and `z`, a space between date
/// and time) and converts it to UTC. SPEC asks for UTC with `Z`, so
/// [`came_strict`](Self::came_strict) tells whether the text was exactly that, for the
/// checker. Two timestamps are equal when they are the same moment, however they came.
#[derive(Clone, Copy)]
pub struct Timestamp {
    at: jiff::Timestamp,
    strict: bool,
}

impl Timestamp {
    /// Reads RFC 3339 with any offset.
    pub fn parse(text: &str) -> Result<Self, InvalidValue> {
        let shape = Shape::read(text)?;
        let at = shape
            .normalised
            .parse::<jiff::Timestamp>()
            .map_err(|e| InvalidValue::invalid("timestamp", format_args!("{text:?}: {e}")))?;
        Ok(Self {
            at,
            strict: shape.strict,
        })
    }

    /// Reads RFC 3339 in UTC with `Z` only, as SPEC §3 asks.
    pub fn parse_strict(text: &str) -> Result<Self, InvalidValue> {
        let parsed = Self::parse(text)?;
        if !parsed.strict {
            return Err(InvalidValue::invalid(
                "timestamp",
                format_args!("{text:?} isn't in UTC with Z (SPEC §3)"),
            ));
        }
        Ok(parsed)
    }

    /// Whether this was read from text in exactly SPEC's form, `YYYY-MM-DDTHH:MM:SS[.fff]Z`, or
    /// built in code.
    pub fn came_strict(&self) -> bool {
        self.strict
    }

    /// The moment, as jiff's timestamp.
    pub fn as_jiff(&self) -> jiff::Timestamp {
        self.at
    }

    /// The moment as people read it in posts and reports: `2026-12-15 11:02 UTC`, with whole
    /// seconds only when they aren't zero (`11:02:30 UTC`). A fraction is cut, never shown.
    pub fn utc_minute(&self) -> String {
        let whole = jiff::Timestamp::from_second(self.at.as_second()).unwrap_or(self.at);
        let utc = whole.to_string().replace('T', " ");
        let utc = utc.trim_end_matches('Z');
        format!("{} UTC", utc.strip_suffix(":00").unwrap_or(utc))
    }
}

impl From<jiff::Timestamp> for Timestamp {
    fn from(at: jiff::Timestamp) -> Self {
        Self { at, strict: true }
    }
}

impl From<Timestamp> for jiff::Timestamp {
    fn from(value: Timestamp) -> Self {
        value.at
    }
}

/// The checked shape of an RFC 3339 date-time, normalised to what jiff reads.
struct Shape {
    normalised: String,
    strict: bool,
}

impl Shape {
    /// `full-date ("T" / "t" / " ") partial-time time-offset` (RFC 3339 §5.6). jiff checks the
    /// ranges of the numbers.
    fn read(text: &str) -> Result<Self, InvalidValue> {
        let bad = || InvalidValue::invalid("timestamp", format_args!("{text:?} isn't RFC 3339"));
        let b = text.as_bytes();
        let digits = |range: std::ops::Range<usize>| {
            b.get(range)
                .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
        };
        let at = |i: usize, c: u8| b.get(i) == Some(&c);
        let date_time = digits(0..4)
            && at(4, b'-')
            && digits(5..7)
            && at(7, b'-')
            && digits(8..10)
            && matches!(b.get(10), Some(b'T' | b't' | b' '))
            && digits(11..13)
            && at(13, b':')
            && digits(14..16)
            && at(16, b':')
            && digits(17..19);
        if !date_time {
            return Err(bad());
        }
        let mut end = 19;
        if at(end, b'.') {
            let fraction = b
                .get(end + 1..)
                .map_or(0, |s| s.iter().take_while(|c| c.is_ascii_digit()).count());
            if fraction == 0 {
                return Err(bad());
            }
            end += 1 + fraction;
        }
        let offset = text.get(end..).ok_or_else(bad)?;
        let zulu = matches!(offset, "Z" | "z");
        let numeric = offset.len() == 6
            && matches!(offset.as_bytes().first(), Some(b'+' | b'-'))
            && digits(end + 1..end + 3)
            && at(end + 3, b':')
            && digits(end + 4..end + 6);
        if !zulu && !numeric {
            return Err(bad());
        }
        let date = text.get(..10).ok_or_else(bad)?;
        let time = text.get(11..end).ok_or_else(bad)?;
        let offset_out = if zulu { "Z" } else { offset };
        Ok(Self {
            normalised: format!("{date}T{time}{offset_out}"),
            strict: b.get(10) == Some(&b'T') && offset == "Z",
        })
    }
}

impl PartialEq for Timestamp {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
    }
}

impl Eq for Timestamp {}

impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Timestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        self.at.cmp(&other.at)
    }
}

impl Hash for Timestamp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.at.hash(state);
    }
}

impl FromStr for Timestamp {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        Self::parse(text)
    }
}

impl fmt::Display for Timestamp {
    /// UTC with `Z`, with as many fraction digits as the moment needs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.at, f)
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({self})")
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<str>::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Timestamp {
    fn schema_name() -> Cow<'static, str> {
        "Timestamp".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        crate::serde_util::schema(json!({
            "type": "string",
            "format": "date-time",
            "description": "RFC 3339 in UTC with Z, e.g. 2026-12-15T10:00:00Z (SPEC §3)"
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_read_a_moment_to_the_minute_in_utc() {
        for (text, read) in [
            ("2026-12-15T11:02:00Z", "2026-12-15 11:02 UTC"),
            ("2026-12-15T13:02:00+02:00", "2026-12-15 11:02 UTC"),
            ("2026-12-15T11:02:30Z", "2026-12-15 11:02:30 UTC"),
            ("2026-12-15T11:02:00.5Z", "2026-12-15 11:02 UTC"),
            ("2026-12-15T11:02:30.9Z", "2026-12-15 11:02:30 UTC"),
            ("2026-12-15T23:33:15.430118129Z", "2026-12-15 23:33:15 UTC"),
            ("2026-12-15T00:00:00Z", "2026-12-15 00:00 UTC"),
        ] {
            assert_eq!(Timestamp::parse(text).unwrap().utc_minute(), read, "{text}");
        }
    }

    #[test]
    fn spec_forms_read_strictly_and_write_back_the_same() {
        for text in ["2026-12-15T10:00:00Z", "2026-12-15T10:00:00.123Z"] {
            let t = Timestamp::parse_strict(text).unwrap();
            assert!(t.came_strict());
            assert_eq!(t.to_string(), text);
        }
        // Trailing zeros of a fraction are dropped: the same moment, in fewer digits.
        let t = Timestamp::parse_strict("2026-12-15T10:00:00.000100Z").unwrap();
        assert_eq!(t.to_string(), "2026-12-15T10:00:00.0001Z");
    }

    #[test]
    fn other_offsets_are_read_converted_and_flagged() {
        for (text, utc) in [
            ("2026-12-15T12:00:00+02:00", "2026-12-15T10:00:00Z"),
            ("2026-12-15T10:00:00-00:00", "2026-12-15T10:00:00Z"),
            ("2026-12-15t10:00:00z", "2026-12-15T10:00:00Z"),
            ("2026-12-15 10:00:00Z", "2026-12-15T10:00:00Z"),
            ("2026-12-15T10:00:00.5+00:00", "2026-12-15T10:00:00.5Z"),
        ] {
            let t = Timestamp::parse(text).unwrap();
            assert!(!t.came_strict(), "{text}");
            assert_eq!(t.to_string(), utc);
            assert!(Timestamp::parse_strict(text).is_err());
            assert_eq!(t, Timestamp::parse(utc).unwrap());
        }
    }

    #[test]
    fn what_isnt_rfc_3339_is_refused() {
        for text in [
            "",
            "2026-12-15",
            "2026-12-15T10:00Z",
            "2026-12-15T10:00:00",
            "2026-12-15T10:00:00.Z",
            "2026-12-15T10:00:00+0200",
            "20261215T100000Z",
            "2026-13-15T10:00:00Z",
            "2026-12-15T25:00:00Z",
            "2026-12-15T10:00:00ZZ",
            "1734259200",
        ] {
            assert!(Timestamp::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn serde_writes_z_and_compares_moments() {
        let t: Timestamp = serde_json::from_str("\"2026-12-15T11:00:00+01:00\"").unwrap();
        assert_eq!(
            serde_json::to_string(&t).unwrap(),
            "\"2026-12-15T10:00:00Z\""
        );
        assert!(t < Timestamp::parse("2026-12-15T10:00:01Z").unwrap());
    }
}
