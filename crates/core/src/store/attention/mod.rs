//! Attention is a view of the Inbox. Its clock and zone come from the caller.
//! A snapshot reads the settings, Focus interval and all counts in one transaction.

mod rules;
pub(super) use rules::{Rules, sources};

use armageddon_proto::local_api::attention::{
    Attention, BriefingTime, FocusOn, NotificationSettings, OutsideHours, Person, SetAttention,
    StartFocus,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, BreakThrough, ProposalId};
use armageddon_proto::{Actor, Timestamp};
use jiff::tz::TimeZone;
use rusqlite::{Connection, TransactionBehavior, params};

use super::proposals::invalid_all;
use super::time::{from_ns, to_ns};
use super::{CallError, Store, StoreError};
use crate::attention::Calendar;

/// Facts for one notice, including those without a proposal (asks and health).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeAttention {
    pub breaks_through: Option<BreakThrough>,
    pub focused: bool,
    pub in_working_hours: bool,
    pub outside_hours: OutsideHours,
    pub notifications: NotificationSettings,
}

fn ns(now: jiff::Timestamp) -> Result<i64, StoreError> {
    to_ns(now.into()).ok_or(StoreError::Clock(now.into()))
}

fn conflict(message: &str) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
}

pub(super) fn read(conn: &Connection) -> Result<Attention, StoreError> {
    let (revision, config): (u32, Option<String>) = conn
        .prepare_cached("SELECT revision, settings FROM attention WHERE singleton = 1")?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut a: Attention = match config {
        Some(json) => {
            serde_json::from_str(&json).map_err(|e| StoreError::decode("attention", e))?
        }
        None => Attention::default(),
    };
    a.revision = revision;
    let mut stmt = conn.prepare_cached(
        "SELECT bridge_id, actor_id, actor FROM attention_people ORDER BY position",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let bridge = row
            .get::<_, String>(0)?
            .parse()
            .map_err(|e| StoreError::decode("bridge", e))?;
        let actor: Actor = serde_json::from_str(&row.get::<_, String>(2)?)
            .map_err(|e| StoreError::decode("attention actor", e))?;
        if actor.id.as_str() != row.get::<_, String>(1)? {
            return Err(StoreError::decode("attention actor", "id does not match"));
        }
        a.focus.people.people.push(Person { bridge, actor });
    }
    let set = SetAttention { attention: a };
    set.check()
        .map_err(|_| StoreError::decode("attention", "invalid settings"))?;
    Ok(set.attention)
}

// Keep the anchor when a form changes only the order of the days or unrelated
// settings. A disabled slot or an unfinished first run has no eligible time.
fn anchor(
    old: &BriefingTime,
    new: &BriefingTime,
    days_changed: bool,
    since: Option<i64>,
    at: i64,
) -> Option<i64> {
    if !new.on {
        None
    } else if days_changed || old != new {
        Some(at)
    } else {
        since
    }
}

impl Store {
    pub fn attention(&self) -> Result<Attention, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let settings = read(&tx)?;
        tx.commit()?;
        Ok(settings)
    }

    /// Save one complete form against exactly the revision the person saw.
    pub fn set_attention(
        &mut self,
        set: &SetAttention,
        now: jiff::Timestamp,
    ) -> Result<Attention, CallError> {
        self.set_attention_in(set, now, &TimeZone::system())
    }

    /// Account for the last elapsed slots of the old schedule before replacing it.
    pub fn set_attention_in(
        &mut self,
        set: &SetAttention,
        at: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<Attention, CallError> {
        set.check().map_err(invalid_all)?;
        let now = ns(at)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = read(&tx)?;
        let mut new = set.attention.clone();
        if new.revision != old.revision || old.revision == u32::MAX {
            return Err(conflict(
                "Attention settings changed or the revision is exhausted",
            ));
        }
        super::briefings::sync(&tx, &old, at, zone)?;
        let days_changed = armageddon_proto::local_api::attention::Weekday::ALL
            .iter()
            .any(|day| {
                new.working_hours.days.contains(day) != old.working_hours.days.contains(day)
            });
        let (done, morning, evening): (bool, Option<i64>, Option<i64>) = tx.query_row(
            "SELECT first_run_done_at IS NOT NULL, morning_since, evening_since
             FROM attention WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let since = |before, after, previous| {
            if done {
                anchor(before, after, days_changed, previous, now)
            } else {
                None
            }
        };
        let morning = since(&old.briefings.morning, &new.briefings.morning, morning);
        let evening = since(
            &old.briefings.end_of_day,
            &new.briefings.end_of_day,
            evening,
        );
        tx.execute("DELETE FROM attention_people", [])?;
        for (pos, person) in std::mem::take(&mut new.focus.people.people)
            .into_iter()
            .enumerate()
        {
            let actor =
                serde_json::to_string(&person.actor).map_err(|e| StoreError::decode("actor", e))?;
            let added = tx
                .prepare_cached(
                    "INSERT INTO attention_people (position, bridge_id, actor_id, actor)
                 SELECT ?1, bridge_id, ?3, ?4 FROM bridges WHERE bridge_id = ?2 AND removing = 0",
                )?
                .execute(params![
                    pos as i64,
                    person.bridge.as_str(),
                    person.actor.id.as_str(),
                    actor
                ])?;
            if added == 0 {
                return Err(conflict(
                    "A selected person's bridge is missing or being removed",
                ));
            }
        }
        // SQL owns the revision, including advances on removal.
        new.revision = 0;
        let json = serde_json::to_string(&new).map_err(|e| StoreError::decode("attention", e))?;
        tx.execute(
            "UPDATE attention SET revision = revision + 1, settings = ?1, settings_changed_at = ?2,
             morning_since = ?3, evening_since = ?4 WHERE singleton = 1",
            params![json, now, morning, evening],
        )?;
        let answer = read(&tx)?;
        tx.commit()?;
        Ok(answer)
    }

    pub fn first_run_done_at(&self) -> Result<Option<Timestamp>, StoreError> {
        first_run(&self.conn)
    }

    /// Completing first run again returns the original instant, even across a restart.
    pub fn finish_first_run(&mut self, now: jiff::Timestamp) -> Result<Timestamp, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(done) = first_run(&tx)? {
            return Ok(done);
        }
        let at = ns(now)?;
        let slots = read(&tx)?.briefings;
        tx.execute(
            "UPDATE attention SET first_run_done_at = ?1, morning_since = ?2, evening_since = ?3
                    WHERE singleton = 1",
            params![
                at,
                slots.morning.on.then_some(at),
                slots.end_of_day.on.then_some(at)
            ],
        )?;
        tx.commit()?;
        Ok(now.into())
    }

    /// Start or replace Focus. Its real duration is independent of wall-clock transitions.
    pub fn start_focus(
        &mut self,
        start: &StartFocus,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<FocusOn, CallError> {
        start.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = read(&tx)?;
        let minutes = start.minutes.unwrap_or(settings.focus.minutes);
        let until = now
            .checked_add(jiff::SignedDuration::from_mins(i64::from(minutes)))
            .map_err(|_| StoreError::Clock(now.into()))?;
        tx.execute(
            "UPDATE attention SET focus_start = ?1, focus_end = ?2 WHERE singleton = 1",
            params![ns(now)?, ns(until)?],
        )?;
        let rules = Rules::new(&settings, Calendar::new(&settings, zone).date(now))?;
        let (_, asks) = super::agents::asks::waiting(&tx, 0)?;
        let events = super::agents::triage::inbox_events_count(&tx)?;
        let held = rules.held(&tx, asks.saturating_add(events))?;
        tx.commit()?;
        Ok(FocusOn {
            started_at: now.into(),
            until: until.into(),
            held,
        })
    }

    /// Whether an interval was removed.
    pub fn stop_focus(&mut self) -> Result<bool, StoreError> {
        clear(&self.conn)
    }

    /// Run at startup and on a timer or clock change. Recheck the stored interval
    /// so a timer for a replaced focus never cancels its replacement.
    pub fn expire_focus(&mut self, now: jiff::Timestamp) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let expired = observe(&tx, now)?.1;
        tx.commit()?;
        Ok(expired)
    }

    pub fn next_attention_wake(
        &self,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<Option<Timestamp>, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let focus = observe(&tx, now)?.0;
        let next = Calendar::new(&read(&tx)?, zone)
            .next_wake(now)
            .map(Timestamp::from);
        tx.commit()?;
        Ok(next.into_iter().chain(focus.map(|f| f.until)).min())
    }

    /// The same rules as the Inbox, for just one proposal or a non-proposal notice.
    pub fn attention_for(
        &self,
        id: Option<&ProposalId>,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<NoticeAttention, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let settings = read(&tx)?;
        let calendar = Calendar::new(&settings, zone);
        let focused = observe(&tx, now)?.0.is_some();
        let rules = Rules::new(&settings, calendar.date(now))?;
        let breaks_through = id.map(|id| rules.reason(&tx, id)).transpose()?.flatten();
        tx.commit()?;
        Ok(NoticeAttention {
            breaks_through,
            focused,
            in_working_hours: calendar.in_working_hours(now),
            outside_hours: settings.outside_hours,
            notifications: settings.notifications,
        })
    }
}

fn first_run(conn: &Connection) -> Result<Option<Timestamp>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT first_run_done_at FROM attention WHERE singleton = 1",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )?
        .map(from_ns))
}

fn clear(conn: &Connection) -> Result<bool, StoreError> {
    Ok(conn.execute(
        "UPDATE attention SET focus_start = NULL, focus_end = NULL
        WHERE singleton = 1 AND focus_end IS NOT NULL",
        [],
    )? != 0)
}

/// Every observation retires an elapsed interval permanently. A clock moved
/// before its start cannot lengthen it or bring it back. The caller fills held.
pub(super) fn observe(
    conn: &Connection,
    now: jiff::Timestamp,
) -> Result<(Option<FocusOn>, bool), StoreError> {
    let now = ns(now)?;
    let (start, end): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT focus_start, focus_end FROM attention WHERE singleton = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (Some(start), Some(end)) = (start, end) else {
        return Ok((None, false));
    };
    if !(start..end).contains(&now) {
        return Ok((None, clear(conn)?));
    }
    Ok((
        Some(FocusOn {
            started_at: from_ns(start),
            until: from_ns(end),
            held: 0,
        }),
        false,
    ))
}
