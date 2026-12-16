//! Money in micro-dollars, and the person's local day.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

/// Whole micro-dollars: sums that decide who starts must not drift.
pub type Micros = u64;

/// `usd` in micro-dollars, rounded up so spending is never undercounted. A float's noise
/// (0.1 × 10⁶ = 100000.00000000001) is not a micro-dollar: within a millionth of a whole
/// micro-dollar, the whole one is taken. `None` for NaN, infinite or negative.
pub fn micros(usd: f64) -> Option<Micros> {
    if !usd.is_finite() || usd < 0.0 {
        return None;
    }
    let x = usd * 1e6;
    let near = x.round();
    let m = if (x - near).abs() < 1e-6 {
        near
    } else {
        x.ceil()
    };
    if m >= u64::MAX as f64 {
        return Some(u64::MAX);
    }
    // In range and whole: the cast is exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(m as u64)
}

/// Micro-dollars as dollars, for showing.
#[allow(clippy::cast_precision_loss)]
pub fn usd(m: Micros) -> f64 {
    m as f64 / 1e6
}

/// The local date `at` falls on.
pub fn day_of(at: Timestamp, tz: &TimeZone) -> Date {
    at.to_zoned_datetime(tz.clone()).date()
}

/// The first instant of the local day `day`: midnight, or the first instant that exists
/// where midnight doesn't.
pub fn start_of(day: Date, tz: &TimeZone) -> Option<Timestamp> {
    day.to_zoned_datetime(tz.clone())
        .and_then(|z| z.start_of_day())
        .map(|z| z.timestamp())
        .ok()
}

/// The first instant of the local day after the one `at` falls on: midnight, or the first
/// instant that exists where midnight doesn't. 23- and 25-hour days turn where they should.
pub fn next_day(at: Timestamp, tz: &TimeZone) -> Timestamp {
    let z = at.to_zoned_datetime(tz.clone());
    z.tomorrow()
        .and_then(|t| t.start_of_day())
        .map(|t| t.timestamp())
        // Only at the end of jiff's range: a day that never turns.
        .unwrap_or(Timestamp::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dollars_become_whole_micro_dollars_rounded_up() {
        assert_eq!(micros(0.1), Some(100_000));
        assert_eq!(micros(1.0), Some(1_000_000));
        assert_eq!(micros(0.000_000_1), Some(1));
        assert_eq!(micros(0.001_272_6), Some(1_273));
        // 0.000123 × 10⁶ is 123.00000000000001 in f64: a float's noise, not a micro-dollar.
        assert_eq!(micros(0.000_123), Some(123));
        assert_eq!(micros(0.000_249), Some(249));
        assert_eq!(micros(0.0), Some(0));
        assert_eq!(micros(f64::NAN), None);
        assert_eq!(micros(f64::INFINITY), None);
        assert_eq!(micros(-0.01), None);
        assert_eq!(micros(1e30), Some(u64::MAX));
        assert_eq!(
            (0..10).map(|_| micros(0.1).unwrap()).sum::<u64>(),
            1_000_000
        );
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn the_next_day_starts_at_its_first_instant() {
        let cet = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        let gap = TimeZone::posix("<-03>3<-02>,M9.1.6/24,M4.1.6/24").unwrap();
        for (tz, at, next) in [
            (
                &cet,
                "2027-01-10T00:00:00+01:00",
                "2027-01-11T00:00:00+01:00",
            ),
            (
                &cet,
                "2027-01-10T23:59:59+01:00",
                "2027-01-11T00:00:00+01:00",
            ),
            (
                &cet,
                "2027-03-28T12:00:00+02:00",
                "2027-03-29T00:00:00+02:00",
            ),
            (
                &cet,
                "2027-10-31T12:00:00+01:00",
                "2027-11-01T00:00:00+01:00",
            ),
            (
                &gap,
                "2027-09-04T12:00:00-03:00",
                "2027-09-05T01:00:00-02:00",
            ),
        ] {
            assert_eq!(next_day(ts(at), tz), ts(next), "{at}");
        }
        assert_eq!(
            day_of(ts("2027-01-10T23:30:00Z"), &cet),
            jiff::civil::date(2027, 1, 11)
        );
    }
}
