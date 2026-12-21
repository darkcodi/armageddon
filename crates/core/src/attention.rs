//! The local calendar for Attention and briefings (plan M5).
//!
//! Every answer uses the supplied settings and zone. The caller takes a fresh snapshot after
//! travel or a settings change. Only the store knows when scheduling began, which slots really
//! ran under earlier settings or zones, which were seen and when the app last acted.
//!
//! Searches consider today and at most 14 local dates in either direction. That covers a
//! one-day work week even if a clock change skipped a whole working date or merged its two
//! briefings. A missing boundary, exhausted search or date outside the clock's range gives
//! `None`. No arithmetic assumes a day lasts 24 hours.

use armageddon_proto::local_api::attention::{Attention, ClockTime, Weekday};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::{AmbiguousOffset, TimeZone};

#[cfg(test)]
mod tests;

const SEARCH_DAYS: usize = 14;

/// One snapshot of the person's local calendar, before applying seen or notification state.
pub struct Calendar<'a> {
    settings: &'a Attention,
    zone: &'a TimeZone,
}

impl<'a> Calendar<'a> {
    /// Use the validated Attention settings and the zone in effect for this calculation.
    pub fn new(settings: &'a Attention, zone: &'a TimeZone) -> Self {
        Self { settings, zone }
    }

    /// The local date containing this instant.
    pub fn date(&self, at: Timestamp) -> Date {
        at.to_zoned_datetime(self.zone.clone()).date()
    }

    /// The first instant of this date, even when midnight is skipped or repeated.
    /// A date skipped altogether has no start.
    pub fn start_of_day(&self, day: Date) -> Option<Timestamp> {
        let local = day.to_zoned_datetime(self.zone.clone()).ok()?;
        if local.date() != day {
            return None;
        }
        Some(local.start_of_day().ok()?.timestamp())
    }

    /// Exclusive end of this date, the first instant of the next real local date.
    /// A skipped date has no end either.
    pub fn end_of_day(&self, day: Date) -> Option<Timestamp> {
        self.start_of_day(day)?;
        std::iter::successors(Some(day), |d| d.tomorrow().ok())
            .skip(1)
            .take(SEARCH_DAYS)
            .find_map(|d| self.start_of_day(d))
    }

    fn works_on(&self, day: Date) -> bool {
        self.settings
            .working_hours
            .days
            .contains(&Weekday::of(day.weekday()))
    }

    /// The last real working date strictly before `before`.
    pub fn previous_working_day(&self, before: Date) -> Option<Date> {
        std::iter::successors(Some(before), |d| d.yesterday().ok())
            .skip(1)
            .take(SEARCH_DAYS)
            .find(|&d| self.works_on(d) && self.start_of_day(d).is_some())
    }

    /// The first occurrence of a repeated minute. For a gap, advance to the first real
    /// wall minute on this date, never by the gap's length or into another date.
    fn at(&self, day: Date, time: ClockTime) -> Option<Timestamp> {
        let start = i16::from(time.hour()) * 60 + i16::from(time.minute());
        for minute in start..24 * 60 {
            let local = day.at((minute / 60) as i8, (minute % 60) as i8, 0, 0);
            let candidate = self.zone.to_ambiguous_timestamp(local);
            if !matches!(candidate.offset(), AmbiguousOffset::Gap { .. }) {
                return candidate.earlier().ok();
            }
        }
        None
    }

    // When a jump skips the rest of the day, hours that already started end at
    // the date boundary. A briefing in that gap has no window on this date.
    fn close(&self, day: Date) -> Option<Timestamp> {
        self.at(day, self.settings.working_hours.to)
            .or_else(|| self.end_of_day(day))
    }

    /// Working hours include the start and exclude the end. Compare instants so a fold
    /// cannot reopen an interval after its end.
    pub fn in_working_hours(&self, now: Timestamp) -> bool {
        let day = self.date(now);
        let hours = &self.settings.working_hours;
        self.works_on(day)
            && self.at(day, hours.from).is_some_and(|from| from <= now)
            && self.close(day).is_some_and(|to| now < to)
    }

    // A fold just after midnight can put us back on a date that already ended.
    fn rolled_back_from(&self, day: Date, now: Timestamp) -> Option<Date> {
        let next = day.tomorrow().ok()?;
        (self.start_of_day(next)? <= now).then_some(next)
    }

    /// Next strictly future working-hours edge or local day rollover.
    pub fn next_wake(&self, now: Timestamp) -> Option<Timestamp> {
        let day = self.date(now);
        let hours = &self.settings.working_hours;
        let edges = [hours.from, hours.to]
            .into_iter()
            .filter(|_| self.works_on(day))
            .filter_map(|time| self.at(day, time));
        let transition = self
            .zone
            .following(now)
            .next()
            .map(|change| change.timestamp())
            .filter(|&at| self.date(at) != day);
        let rollover = match self.rolled_back_from(day, now) {
            Some(next) => self
                .zone
                .to_ambiguous_timestamp(next.at(0, 0, 0, 0))
                .later()
                .ok(),
            None => self.end_of_day(day),
        };
        edges
            .chain(rollover)
            .chain(transition)
            .filter(|&at| at > now)
            .min()
    }
}
