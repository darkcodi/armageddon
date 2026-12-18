//! The board's foot (V46): how many workstreams were done this week.
//!
//! - `workstreams.done_at` is kept by V46's triggers: set on entering done, kept when archived
//!   afterwards, cleared on going back to next, doing or waiting.
//! - The week, `done_week.since`, is Monday 00:00 in the machine's zone as it is at the call.
//!   The store's start and its wakes move it forward, never back, so a zone that changed since
//!   can't reopen a week already counted.
//! - The store wakes at the next Monday only while it has something to reset: with nothing done
//!   since `since`, the count at any later Monday is the same.

use armageddon_proto::local_api::workstreams::DoneCount;
use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension};

use super::super::ns;
use crate::effects::Executed;
use crate::store::StoreError;
use crate::store::time::from_ns;

/// A week has 7 days; a few more let a skipped date or a changed zone still find a Monday.
const SEARCH_DAYS: usize = 22;

/// The first instant of `day` in `zone`: a skipped midnight goes forward past its gap, and a
/// repeated one is its first.
fn start_of(day: Date, zone: &TimeZone) -> Option<jiff::Timestamp> {
    Some(day.to_zoned_datetime(zone.clone()).ok()?.timestamp())
}

/// The Monday 00:00 that begins `at`'s week in `zone`: the start of a day no later than `at`'s
/// own is never after it.
pub(in crate::store) fn week_start(
    at: jiff::Timestamp,
    zone: &TimeZone,
) -> Option<jiff::Timestamp> {
    std::iter::successors(Some(at.to_zoned_datetime(zone.clone()).date()), |d| {
        d.yesterday().ok()
    })
    .take(SEARCH_DAYS)
    .filter(|d| d.weekday() == Weekday::Monday)
    .find_map(|d| start_of(d, zone))
}

/// The first Monday 00:00 in `zone` after `since`.
pub(in crate::store) fn next_week(
    since: jiff::Timestamp,
    zone: &TimeZone,
) -> Option<jiff::Timestamp> {
    std::iter::successors(Some(since.to_zoned_datetime(zone.clone()).date()), |d| {
        d.tomorrow().ok()
    })
    .take(SEARCH_DAYS)
    .filter(|d| d.weekday() == Weekday::Monday)
    .find_map(|d| start_of(d, zone).filter(|s| *s > since))
}

fn since(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT since FROM done_week")?
        .query_row([], |r| r.get(0))
        .optional()?)
}

/// Moves the week forward to the one `now` is in, never back: `board` when it moved. The first
/// week, set at the store's start before anyone reads the list, changes nothing shown.
pub(in crate::store) fn roll(
    conn: &Connection,
    now: jiff::Timestamp,
    zone: &TimeZone,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let Some(start) = week_start(now, zone) else {
        return Ok(());
    };
    let start = ns(start.into())?;
    let Some(since) = since(conn)? else {
        conn.prepare_cached("INSERT INTO done_week(one,since) VALUES(1,?1)")?
            .execute([start])?;
        return Ok(());
    };
    if start > since {
        conn.prepare_cached("UPDATE done_week SET since=?1")?
            .execute([start])?;
        out.board = true;
    }
    Ok(())
}

/// When the week must move for the count to stay true: the next Monday after `since`, while
/// anything counted since; at once while there's no week yet and something is done.
pub(in crate::store) fn next(
    conn: &Connection,
    zone: &TimeZone,
) -> Result<Option<i64>, StoreError> {
    let since = since(conn)?;
    let counted = conn
        .prepare_cached("SELECT 1 FROM workstreams WHERE done_at>=?1 LIMIT 1")?
        .exists([since.unwrap_or(i64::MIN)])?;
    if !counted {
        return Ok(None);
    }
    let Some(since) = since else {
        return Ok(Some(i64::MIN));
    };
    next_week(from_ns(since).into(), zone)
        .map(|at| ns(at.into()))
        .transpose()
}

/// The board's foot, once the store has a week.
pub(in crate::store) fn count(conn: &Connection) -> Result<Option<DoneCount>, StoreError> {
    let Some(since) = since(conn)? else {
        return Ok(None);
    };
    let count: u32 = conn
        .prepare_cached("SELECT count(*) FROM workstreams WHERE done_at>=?1")?
        .query_row([since], |r| r.get(0))?;
    Ok(Some(DoneCount {
        count,
        since: from_ns(since),
    }))
}
