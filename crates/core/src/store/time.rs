//! Times in the store: integer nanoseconds since 1970 in UTC, so that ordering and comparing by
//! column is ordering and comparing by time, exactly.
//!
//! An `i64` of nanoseconds spans 1677-09-21 to 2262-04-11. A time outside it can't be stored:
//! the item that carries it is rejected, by its field.

use armageddon_proto::Timestamp;

/// The nanoseconds of `at`, or `None` outside 1677–2262.
pub fn to_ns(at: Timestamp) -> Option<i64> {
    i64::try_from(at.as_jiff().as_nanosecond()).ok()
}

/// The moment `ns` nanoseconds after 1970.
pub fn from_ns(ns: i64) -> Timestamp {
    // Every i64 of nanoseconds is inside jiff's range (years -9999 to 9999), so the fallback is
    // never taken.
    jiff::Timestamp::from_nanosecond(i128::from(ns))
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .into()
}

/// Nanoseconds in `seconds` seconds, saturating.
pub fn seconds(seconds: u64) -> i64 {
    i64::try_from(seconds)
        .unwrap_or(i64::MAX)
        .saturating_mul(1_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_exactly_at_the_ends_of_the_range() {
        for ns in [i64::MIN, -1, 0, 1, 1_734_256_800_123_456_789, i64::MAX] {
            assert_eq!(to_ns(from_ns(ns)), Some(ns));
        }
    }

    #[test]
    fn a_time_outside_the_range_has_no_nanoseconds() {
        let early = Timestamp::parse("1600-01-01T00:00:00Z").unwrap();
        let late = Timestamp::parse("2300-01-01T00:00:00Z").unwrap();
        assert_eq!(to_ns(early), None);
        assert_eq!(to_ns(late), None);
    }
}
