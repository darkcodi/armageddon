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

use armageddon_proto::local_api::attention::{Attention, BriefingTime, ClockTime, Weekday};
use armageddon_proto::local_api::briefings::{BriefingKind, DueBriefing};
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

    /// Both enabled slots in time order. If a gap moves the two to the same instant,
    /// end of day wins and there is no morning slot on this date.
    fn slots(&self, day: Date) -> impl Iterator<Item = DueBriefing> {
        let times = &self.settings.briefings;
        let working = self.works_on(day);
        let slot = |kind, time: &BriefingTime| {
            if !working || !time.on {
                return None;
            }
            Some(DueBriefing {
                kind,
                at: self.at(day, time.at)?.into(),
            })
        };
        let morning = slot(BriefingKind::Morning, &times.morning);
        let end = slot(BriefingKind::EndOfDay, &times.end_of_day);
        let morning = morning.filter(|m| end.as_ref().is_none_or(|e| m.at < e.at));
        morning.into_iter().chain(end)
    }

    // A fold just after midnight can put us back on a date that already ended.
    fn rolled_back_from(&self, day: Date, now: Timestamp) -> Option<Date> {
        let next = day.tomorrow().ok()?;
        (self.start_of_day(next)? <= now).then_some(next)
    }

    /// The slot from its instant up to the next enabled slot or local midnight, whichever
    /// comes first. The caller still checks scheduling eligibility and seen state.
    pub fn active(&self, now: Timestamp) -> Option<DueBriefing> {
        let day = self.date(now);
        // A return to yesterday cannot reopen a briefing that expired at midnight.
        if self.rolled_back_from(day, now).is_some() {
            return None;
        }
        self.slots(day)
            .filter(|slot| slot.at.as_jiff() <= now)
            .last()
    }

    /// Most recent possible slot of this kind at or before `now` under the current
    /// settings and zone. This is not evidence that it was actually scheduled.
    pub fn latest(&self, kind: BriefingKind, now: Timestamp) -> Option<DueBriefing> {
        let day = self.date(now);
        let past = std::iter::successors(Some(day), |d| d.yesterday().ok()).take(SEARCH_DAYS + 1);
        // A slot before the rollback is still the latest, even on the later local date.
        self.rolled_back_from(day, now)
            .into_iter()
            .chain(past)
            .flat_map(|day| self.slots(day))
            .find(|slot| slot.kind == kind && slot.at.as_jiff() <= now)
    }

    /// First enabled briefing strictly after `now`, across nonworking days.
    pub fn next_briefing(&self, now: Timestamp) -> Option<DueBriefing> {
        std::iter::successors(Some(self.date(now)), |d| d.tomorrow().ok())
            .take(SEARCH_DAYS + 1)
            .flat_map(|day| self.slots(day))
            .find(|slot| slot.at.as_jiff() > now)
    }

    /// Next strictly future briefing, working-hours edge or local day rollover. Even
    /// without briefings or work tomorrow, the promises due today can change at midnight.
    pub fn next_wake(&self, now: Timestamp) -> Option<Timestamp> {
        let day = self.date(now);
        let hours = &self.settings.working_hours;
        let edges = [hours.from, hours.to]
            .into_iter()
            .filter(|_| self.works_on(day))
            .filter_map(|time| self.at(day, time));
        // A clock transition can take us back across midnight. Wake at that jump,
        // then at the second midnight, keeping the first occurrence for every slot.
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
        self.slots(day)
            .map(|slot| slot.at.as_jiff())
            .chain(edges)
            .chain(rollover)
            .chain(transition)
            .filter(|&at| at > now)
            .min()
    }

    /// Start of the briefing period in the schedule and zone of this occurrence.
    /// For a morning the caller supplies the last app `operate` or `decide` strictly before
    /// that date began. Without one, use the previous working day's close. End of day always
    /// starts at the morning time (even in a tie), or at opening if morning was disabled.
    pub fn since(
        &self,
        briefing: &DueBriefing,
        last_app_action_before_day: Option<Timestamp>,
    ) -> Option<Timestamp> {
        let day = self.date(briefing.at.as_jiff());
        let hours = &self.settings.working_hours;
        match briefing.kind {
            BriefingKind::Morning => {
                let start = self.start_of_day(day)?;
                last_app_action_before_day
                    .filter(|&at| at < start)
                    .or_else(|| self.close(self.previous_working_day(day)?))
            }
            BriefingKind::EndOfDay => {
                let morning = &self.settings.briefings.morning;
                self.at(day, if morning.on { morning.at } else { hours.from })
            }
        }
    }
}
