//! What the local API asks of the store (plan §3.3): each scope now, its timeline over a range,
//! and the counts `status` gives. Only registered bridges' scopes: a removed bridge's are gone
//! from the app, though its reports stay.

use armageddon_proto::local_api::{ScopeCoverage, ScopeHealth, ScopeSummary, Segment};
use armageddon_proto::scans::{LastReport, Window};
use armageddon_proto::{BridgeId, ScanId, ScanStatus, ScopeId, Timestamp};
use rusqlite::{Connection, params};

use super::scans::{complete_until, saturating_ns, status_of};
use super::time::from_ns;
use super::{Store, StoreError, now_ns};
use crate::coverage::{self, Health, HealthInput, Interval};

/// A scope now, and when it goes stale by time alone, for the daemon to look again then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeNow {
    pub summary: ScopeSummary,
    /// `None` when time alone won't change its health.
    pub stale_at: Option<Timestamp>,
}

/// A scope of a bridge: declared by its current hello, or archived (reports, but no longer
/// declared).
pub(super) struct Place {
    pub(super) scope: ScopeId,
    /// Its watch; `None` when archived.
    pub(super) declared: Option<Declared>,
}

/// A declared scope's watch: its interval, when it was first declared, and when the person last
/// turned its bridge on.
#[derive(Clone, Copy, Debug)]
pub(super) struct Declared {
    pub(super) interval_seconds: Option<u32>,
    pub(super) declared_at: i64,
    pub(super) watched_since: i64,
}

fn decode<T: std::fmt::Display>(what: &'static str) -> impl Fn(T) -> StoreError {
    move |e| StoreError::decode(what, e)
}

/// The bridges that are registered and not being removed, in the order they were added.
fn registered(conn: &Connection) -> Result<Vec<BridgeId>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT bridge_id FROM bridges WHERE removing = 0 ORDER BY created_at, bridge_id",
    )?;
    let ids = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.into_iter()
        .map(|id| BridgeId::try_from(id).map_err(decode("bridge id")))
        .collect()
}

/// A bridge's declared scopes by id, each with its watch.
pub(super) const DECLARED_PLACES: &str =
    "SELECT s.scope, s.interval_seconds, s.declared_at, coalesce(b.watched_since, s.declared_at)
     FROM scopes s LEFT JOIN bridges b ON b.bridge_id = s.bridge_id
     WHERE s.bridge_id = ?1 ORDER BY s.scope";

/// `bridge`'s scopes: the declared ones by id, then the archived ones by id.
fn places(conn: &Connection, bridge: &BridgeId) -> Result<Vec<Place>, StoreError> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare_cached(DECLARED_PLACES)?;
    let mut rows = stmt.query([bridge.as_str()])?;
    while let Some(row) = rows.next()? {
        out.push(Place {
            scope: ScopeId::try_from(row.get::<_, String>(0)?).map_err(decode("scope"))?,
            declared: Some(Declared {
                interval_seconds: row.get(1)?,
                declared_at: row.get(2)?,
                watched_since: row.get(3)?,
            }),
        });
    }
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT scope FROM scan_reports
         WHERE bridge_id = ?1
           AND scope NOT IN (SELECT scope FROM scopes WHERE bridge_id = ?1)
         ORDER BY scope",
    )?;
    let mut rows = stmt.query([bridge.as_str()])?;
    while let Some(row) = rows.next()? {
        out.push(Place {
            scope: ScopeId::try_from(row.get::<_, String>(0)?).map_err(decode("scope"))?,
            declared: None,
        });
    }
    Ok(out)
}

/// When a broken scope's run of failed reports began: the oldest of its latest three, which
/// are all `failed` when it is broken.
pub(super) fn failing_since(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &str,
) -> Result<i64, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT min(received_at) FROM (SELECT received_at FROM scan_reports
             WHERE bridge_id = ?1 AND scope = ?2 ORDER BY seq DESC LIMIT 3)",
        )?
        .query_row(params![bridge.as_str(), scope], |row| row.get(0))?)
}

/// The place's summary now, and when it goes stale: the one reading of a scope's health, for
/// `status`, coverage and Activity's lapses.
pub(super) fn summary(
    conn: &Connection,
    bridge: &BridgeId,
    place: &Place,
    now: i64,
) -> Result<ScopeNow, StoreError> {
    let until = complete_until(conn, bridge, &place.scope)?;
    let mut latest = Vec::with_capacity(3);
    let mut last_report = None;
    let mut stmt = conn.prepare_cached(
        "SELECT scan_id, status, received_at FROM scan_reports
         WHERE bridge_id = ?1 AND scope = ?2 ORDER BY seq DESC LIMIT 3",
    )?;
    let mut rows = stmt.query(params![bridge.as_str(), place.scope.as_str()])?;
    while let Some(row) = rows.next()? {
        let status = status_of(&row.get::<_, String>(1)?)?;
        if last_report.is_none() {
            last_report = Some(LastReport {
                scan_id: ScanId::try_from(row.get::<_, String>(0)?).map_err(decode("scan id"))?,
                status,
                received_at: from_ns(row.get(2)?),
            });
        }
        latest.push(status);
    }
    let (interval_seconds, health, stale_at) = match place.declared {
        None => (None, ScopeHealth::Archived, None),
        Some(Declared {
            interval_seconds,
            declared_at,
            watched_since,
        }) => {
            let input = HealthInput {
                latest: &latest,
                interval_seconds,
                complete_until: until,
                declared_at,
                watched_since,
                now,
            };
            let health = match coverage::health(input) {
                Health::Fresh => ScopeHealth::Fresh,
                Health::Stale { since } => ScopeHealth::Stale { since },
                Health::Broken => ScopeHealth::Broken,
            };
            (
                interval_seconds,
                health,
                coverage::stale_at(input).map(from_ns),
            )
        }
    };
    Ok(ScopeNow {
        summary: ScopeSummary {
            bridge: bridge.clone(),
            scope: place.scope.clone(),
            interval_seconds,
            health,
            complete_until: until.map(from_ns),
            last_report,
        },
        stale_at,
    })
}

/// The scope's timeline over `range`: each status's windows merged, complete winning over
/// partial and partial over failed; and what no window covers, as [`coverage::scope_gaps`]
/// has a scope's gaps: none after `complete_until` while it is `fresh`.
fn timeline(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &ScopeId,
    range: Interval,
    fresh: bool,
    complete_until: Option<i64>,
) -> Result<(Vec<Segment>, Vec<Window>), StoreError> {
    let mut by_status: [Vec<Interval>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut stmt = conn.prepare_cached(
        "SELECT window_from, window_to, status FROM scan_reports
         WHERE bridge_id = ?1 AND scope = ?2 AND window_to > ?3 AND window_from < ?4",
    )?;
    let mut rows = stmt.query(params![
        bridge.as_str(),
        scope.as_str(),
        range.from,
        range.to
    ])?;
    while let Some(row) = rows.next()? {
        let window = Interval::new(row.get(0)?, row.get(1)?);
        let slot = match status_of(&row.get::<_, String>(2)?)? {
            ScanStatus::Complete => 0,
            ScanStatus::Partial => 1,
            ScanStatus::Failed => 2,
        };
        by_status[slot].push(window);
    }
    Ok(segments(by_status, range, fresh, complete_until))
}

pub(super) fn segments(
    by_status: [Vec<Interval>; 3],
    range: Interval,
    fresh: bool,
    complete_until: Option<i64>,
) -> (Vec<Segment>, Vec<Window>) {
    let [complete, partial, failed] = by_status.map(|w| coverage::clip(&coverage::merge(w), range));
    let partial_only = coverage::subtract(&partial, &complete);
    let above_failed = coverage::merge(complete.iter().chain(&partial).copied().collect());
    let failed_only = coverage::subtract(&failed, &above_failed);
    let mut segments: Vec<Segment> = [
        (ScanStatus::Complete, &complete),
        (ScanStatus::Partial, &partial_only),
        (ScanStatus::Failed, &failed_only),
    ]
    .into_iter()
    .flat_map(|(status, spans)| {
        spans.iter().map(move |w| Segment {
            from: from_ns(w.from),
            to: from_ns(w.to),
            status,
        })
    })
    .collect();
    segments.sort_by_key(|s| s.from);
    let everything = coverage::merge(above_failed.into_iter().chain(failed).collect());
    let gaps = coverage::scope_gaps(&everything, range, fresh, complete_until)
        .into_iter()
        .filter_map(|g| Window::new(from_ns(g.from), from_ns(g.to)).ok())
        .collect();
    (segments, gaps)
}

impl Store {
    /// Every scope of `bridge` now, with when each goes stale by time alone. Empty for a bridge
    /// that isn't registered.
    pub fn coverage_now(
        &self,
        bridge: &BridgeId,
        now: jiff::Timestamp,
    ) -> Result<Vec<ScopeNow>, StoreError> {
        let now = now_ns(now)?;
        if !registered(&self.conn)?.contains(bridge) {
            return Ok(Vec::new());
        }
        places(&self.conn, bridge)?
            .iter()
            .map(|place| summary(&self.conn, bridge, place, now))
            .collect()
    }

    /// `coverage` (plan §3.3): every registered bridge's scopes, one bridge's, or one scope,
    /// each with its timeline and counts over `[from, to)`.
    pub fn coverage_report(
        &self,
        bridge: Option<&BridgeId>,
        scope: Option<&ScopeId>,
        from: Timestamp,
        to: Timestamp,
        now: jiff::Timestamp,
    ) -> Result<Vec<ScopeCoverage>, StoreError> {
        let now = now_ns(now)?;
        let range = Interval::new(saturating_ns(from), saturating_ns(to));
        let bridges = match bridge {
            Some(b) => vec![b.clone()],
            None => registered(&self.conn)?,
        };
        let mut out = Vec::new();
        for bridge in &bridges {
            for place in places(&self.conn, bridge)? {
                if scope.is_some_and(|s| *s != place.scope) {
                    continue;
                }
                let now = summary(&self.conn, bridge, &place, now)?.summary;
                let fresh = matches!(now.health, ScopeHealth::Fresh);
                let until = now.complete_until.map(saturating_ns);
                let (timeline, gaps) =
                    timeline(&self.conn, bridge, &place.scope, range, fresh, until)?;
                let (events, late): (i64, Option<i64>) = self
                    .conn
                    .prepare_cached(
                        "SELECT count(*), sum(late) FROM events
                         WHERE bridge_id = ?1 AND scope = ?2 AND deleted = 0
                           AND occurred_at >= ?3 AND occurred_at < ?4",
                    )?
                    .query_row(
                        params![bridge.as_str(), place.scope.as_str(), range.from, range.to],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                let failed: i64 = self
                    .conn
                    .prepare_cached(
                        "SELECT count(*) FROM scan_reports
                         WHERE bridge_id = ?1 AND scope = ?2 AND status = 'failed'
                           AND window_to > ?3 AND window_from < ?4",
                    )?
                    .query_row(
                        params![bridge.as_str(), place.scope.as_str(), range.from, range.to],
                        |row| row.get(0),
                    )?;
                let count = |n: i64| u64::try_from(n).unwrap_or(0);
                out.push(ScopeCoverage {
                    bridge: now.bridge,
                    scope: now.scope,
                    interval_seconds: now.interval_seconds,
                    health: now.health,
                    complete_until: now.complete_until,
                    last_report: now.last_report,
                    timeline,
                    gaps,
                    events: count(events),
                    late: count(late.unwrap_or(0)),
                    failed_scans: count(failed),
                });
            }
        }
        Ok(out)
    }

    /// The events stored, deleted ones included.
    pub fn event_count(&self) -> Result<u64, StoreError> {
        let n: i64 = self
            .conn
            .prepare_cached("SELECT count(*) FROM events")?
            .query_row([], |row| row.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}
