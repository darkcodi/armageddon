//! Persist the calendar occurrences, never the contents of a briefing.
//! A late start needs only the latest eligible slot of each kind. A settings
//! change settles the old schedule first, with the zone supplied by the caller.

mod gaps;
mod lists;

pub(super) use gaps::{close_watches, open_watches};

use armageddon_proto::local_api::Attention;
use armageddon_proto::local_api::briefings::{
    Briefing, BriefingKind, BriefingsDue, DueBriefing, GetBriefing, SeenBriefing,
};
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::time::from_ns;
use super::{CallError, Store, StoreError, attention, now_ns, proposals};
use crate::attention::Calendar;

fn name(kind: BriefingKind) -> &'static str {
    match kind {
        BriefingKind::Morning => "morning",
        BriefingKind::EndOfDay => "end_of_day",
    }
}

const PREVIOUS: &str = "SELECT at FROM app_actions WHERE at < ?1 ORDER BY at DESC LIMIT 1";
const LAST: &str = "SELECT at, since FROM briefing_slots
    WHERE kind = ?1 AND at <= ?2 ORDER BY at DESC LIMIT 1";

/// The instant and period at the first observation. An occurrence may already
/// exist under another zone or revision. Do not recompute its period.
fn remember(
    conn: &Connection,
    calendar: &Calendar<'_>,
    slot: &DueBriefing,
) -> Result<bool, StoreError> {
    let kind = name(slot.kind);
    let at = now_ns(slot.at.as_jiff())?;
    let date = calendar.date(slot.at.as_jiff());
    let day = date.to_string();
    if conn
        .prepare_cached("SELECT 1 FROM briefing_slots WHERE kind=?1 AND seen_on=?2")?
        .exists(params![kind, day])?
    {
        return Ok(false);
    }
    if let Some(unseen) = conn
        .prepare_cached("SELECT seen_at IS NULL FROM briefing_slots WHERE kind=?1 AND at=?2")?
        .query_row(params![kind, at], |r| r.get(0))
        .optional()?
    {
        return Ok(unseen);
    }
    let last = if slot.kind == BriefingKind::Morning {
        let start = calendar
            .start_of_day(date)
            .ok_or(StoreError::Clock(slot.at))?;
        conn.prepare_cached(PREVIOUS)?
            .query_row([now_ns(start)?], |r| r.get::<_, i64>(0))
            .optional()?
            .map(|n| from_ns(n).as_jiff())
    } else {
        None
    };
    let since = calendar
        .since(slot, last)
        .ok_or(StoreError::Clock(slot.at))?;
    conn.prepare_cached(
        "INSERT INTO briefing_slots (kind,at,local_date,since) VALUES (?1,?2,?3,?4)",
    )?
    .execute(params![kind, at, day, now_ns(since)?])?;
    Ok(true)
}

pub(super) fn sync(
    conn: &Connection,
    settings: &Attention,
    now: jiff::Timestamp,
    zone: &TimeZone,
) -> Result<BriefingsDue, StoreError> {
    now_ns(now)?;
    let (morning, evening): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT morning_since, evening_since FROM attention WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let calendar = Calendar::new(settings, zone);
    let active = calendar.active(now);
    let mut due = None;
    for (kind, eligible) in [
        (BriefingKind::Morning, morning),
        (BriefingKind::EndOfDay, evening),
    ] {
        let Some(from) = eligible else { continue };
        let Some(slot) = calendar.latest(kind, now) else {
            continue;
        };
        if slot.at >= from_ns(from)
            && remember(conn, &calendar, &slot)?
            && active.as_ref() == Some(&slot)
        {
            due = Some(slot);
        }
    }
    Ok(BriefingsDue { due })
}

impl Store {
    /// The caller has authenticated the app and classified this as an operate
    /// or decide call. Equal instants give exactly the same morning boundary.
    pub fn record_app_action(&mut self, at: jiff::Timestamp) -> Result<(), StoreError> {
        self.conn
            .prepare_cached("INSERT OR IGNORE INTO app_actions(at) VALUES (?1)")?
            .execute([now_ns(at)?])?;
        Ok(())
    }

    /// Refresh at startup, calendar wakes and changes of clock, zone or settings.
    pub fn briefings_due(
        &mut self,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<BriefingsDue, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = sync(&tx, &attention::read(&tx)?, now, zone)?;
        tx.commit()?;
        Ok(result)
    }

    /// Only the exact currently due occurrence can be marked seen. Return the
    /// resulting topic snapshot in the same job, including for stale sheets.
    pub fn see_briefing(
        &mut self,
        seen: &SeenBriefing,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<BriefingsDue, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = attention::read(&tx)?;
        let mut result = sync(&tx, &settings, now, zone)?;
        if result
            .due
            .as_ref()
            .is_some_and(|s| s.kind == seen.kind && s.at == seen.at)
        {
            let day = Calendar::new(&settings, zone).date(now);
            tx.execute(
                "UPDATE briefing_slots SET seen_at=?3, seen_on=?4 WHERE kind=?1 AND at=?2",
                params![
                    name(seen.kind),
                    now_ns(seen.at.as_jiff())?,
                    now_ns(now)?,
                    day.to_string()
                ],
            )?;
            result.due = None;
        }
        tx.commit()?;
        Ok(result)
    }

    /// Prefer the active unseen slot over a more recent instant from another
    /// zone. Otherwise show the last actual occurrence, even if now disabled.
    pub fn briefing(
        &mut self,
        get: &GetBriefing,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<Briefing, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = attention::read(&tx)?;
        let current = sync(&tx, &settings, now, zone)?;
        let until = current
            .due
            .filter(|s| s.kind == get.kind)
            .map_or(now, |s| s.at.as_jiff());
        let (at, since) = tx
            .prepare_cached(LAST)?
            .query_row(params![name(get.kind), now_ns(until)?], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?
            .ok_or_else(|| proposals::not_found("There has been no such briefing"))?;
        let today = Calendar::new(&settings, zone).date(now);
        let rules = attention::Rules::new(&settings, today)?;
        let mut result = Briefing {
            kind: get.kind,
            at: from_ns(at),
            since: from_ns(since),
            needs_you: Default::default(),
            new_events: 0,
            changed: Default::default(),
            promises: Default::default(),
            waiting_on: Default::default(),
            gaps: Default::default(),
            done: Default::default(),
        };
        lists::fill(&tx, &mut result, now_ns(now)?, today, &rules)?;
        tx.commit()?;
        result.fit();
        Ok(result)
    }
}
