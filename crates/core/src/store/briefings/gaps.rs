//! Only watched time can be missing. Snapshot freshness on closing a watch,
//! but read complete coverage live, so a later backfill can close a gap.

use armageddon_proto::local_api::ScopeHealth;
use armageddon_proto::local_api::briefings::{Gap, Listed, MAX_BRIEFING_ROWS};
use armageddon_proto::{BridgeId, ScopeId};
use rusqlite::{Connection, params};

use super::{StoreError, from_ns};
use crate::store::{
    report::{self, Declared, Place},
    scans::complete_until,
};

pub(in crate::store) fn open_watches(conn: &Connection, id: &BridgeId) -> Result<(), StoreError> {
    conn.prepare_cached(
        "INSERT OR IGNORE INTO scope_watches (bridge_id,scope,from_at)
        SELECT b.bridge_id,s.scope,max(b.watched_since,s.declared_at)
        FROM bridges b JOIN scopes s ON s.bridge_id=b.bridge_id
        WHERE b.bridge_id=?1 AND b.enabled=1 AND b.removing=0",
    )?
    .execute([id.as_str()])?;
    Ok(())
}

fn fresh(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &ScopeId,
    start: i64,
    now: i64,
) -> Result<bool, StoreError> {
    let interval_seconds = conn
        .prepare_cached("SELECT interval_seconds FROM scopes WHERE bridge_id=?1 AND scope=?2")?
        .query_row(params![bridge.as_str(), scope.as_str()], |r| r.get(0))?;
    let place = Place {
        scope: scope.clone(),
        declared: Some(Declared {
            interval_seconds,
            declared_at: start,
            watched_since: start,
        }),
    };
    Ok(report::summary(conn, bridge, &place, now)?.summary.health == ScopeHealth::Fresh)
}

pub(in crate::store) fn close_watches(
    conn: &Connection,
    id: &BridgeId,
    scope: Option<&str>,
    now: i64,
) -> Result<(), StoreError> {
    let watches = conn
        .prepare_cached(
            "SELECT seq,scope,from_at FROM scope_watches
        WHERE until IS NULL AND bridge_id=?1 AND (?2 IS NULL OR scope=?2)",
        )?
        .query_map(params![id.as_str(), scope], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (seq, scope, start) in watches {
        let scope = scope.parse().map_err(|e| StoreError::decode("scope", e))?;
        let was_fresh = fresh(conn, id, &scope, start, now)?;
        conn.prepare_cached(
            "UPDATE scope_watches SET until=max(from_at,?2), fresh_at_close=?3 WHERE seq=?1",
        )?
        .execute(params![seq, now, was_fresh])?;
    }
    Ok(())
}

// Keep only the oldest bounded prefix across sources while counting every gap.
fn add(gaps: &mut Listed<Gap>, bridge: &BridgeId, scope: Option<&ScopeId>, from: i64, to: i64) {
    if from >= to {
        return;
    }
    let from = from_ns(from);
    let to = from_ns(to);
    let pos = gaps.rows.partition_point(|g| {
        (
            g.from,
            g.bridge.as_str(),
            g.scope.as_ref().map(ScopeId::as_str),
            g.to,
        ) <= (from, bridge.as_str(), scope.map(ScopeId::as_str), to)
    });
    if pos < MAX_BRIEFING_ROWS {
        gaps.rows.insert(
            pos,
            Gap {
                bridge: bridge.clone(),
                scope: scope.cloned(),
                from,
                to,
            },
        );
    }
    if pos == MAX_BRIEFING_ROWS || gaps.rows.len() > MAX_BRIEFING_ROWS {
        gaps.rows.truncate(MAX_BRIEFING_ROWS);
        gaps.more = gaps.more.saturating_add(1);
    }
}

const WATCHES: &str = "SELECT bridge_id, scope, from_at, until, fresh_at_close FROM scope_watches
   WHERE until > ?1 AND from_at < ?2
   UNION ALL SELECT w.bridge_id,w.scope,w.from_at,NULL,NULL FROM scope_watches w
   JOIN bridges b ON b.bridge_id=w.bridge_id
   WHERE w.until IS NULL AND w.from_at < ?2 AND b.enabled=1 AND b.removing=0";
pub(super) const COVERED: &str = "SELECT window_from, window_to FROM scan_reports
   WHERE bridge_id=?1 AND scope=?2 AND status='complete' AND window_to>?3 AND window_from<?4
   ORDER BY window_to DESC,window_from DESC";

pub(super) fn read(conn: &Connection, since: i64, now: i64) -> Result<Listed<Gap>, StoreError> {
    let mut gaps = Listed::default();
    let mut periods = conn.prepare_cached(WATCHES)?;
    let mut rows = periods.query([since, now])?;
    let mut covered = conn.prepare_cached(COVERED)?;
    while let Some(r) = rows.next()? {
        let bridge: BridgeId = r
            .get::<_, String>(0)?
            .parse()
            .map_err(|e| StoreError::decode("bridge", e))?;
        let scope: ScopeId = r
            .get::<_, String>(1)?
            .parse()
            .map_err(|e| StoreError::decode("scope", e))?;
        let start = r.get::<_, i64>(2)?;
        let from = start.max(since);
        let mut end = r.get::<_, Option<i64>>(3)?.unwrap_or(now).min(now);
        let is_fresh = match r.get::<_, Option<bool>>(4)? {
            Some(v) => v,
            None => fresh(conn, &bridge, &scope, start, now)?,
        };
        if is_fresh {
            end = end.min(complete_until(conn, &bridge, &scope)?.unwrap_or(from));
        }
        if from >= end {
            continue;
        }
        // Walk the union backwards in index order. Never retain the report history.
        let mut spans = covered.query(params![bridge.as_str(), scope.as_str(), from, end])?;
        while let Some(span) = spans.next()? {
            let a: i64 = span.get(0)?;
            let b: i64 = span.get(1)?;
            if a >= b {
                continue;
            }
            add(&mut gaps, &bridge, Some(&scope), b, end);
            end = end.min(a);
            if end <= from {
                break;
            }
        }
        add(&mut gaps, &bridge, Some(&scope), from, end);
    }
    // A bridge being unreachable is a separate fact. A complete scope scan
    // cannot erase it. A lapse closed unwatched ends at the turn-off itself.
    let mut lapses = conn.prepare_cached(
        "SELECT bridge_id,from_at,until FROM lapses
        WHERE scope IS NULL AND from_at<?2 AND (until IS NULL OR until>?1)",
    )?;
    let mut rows = lapses.query([since, now])?;
    while let Some(r) = rows.next()? {
        let bridge = r
            .get::<_, String>(0)?
            .parse()
            .map_err(|e| StoreError::decode("bridge", e))?;
        add(
            &mut gaps,
            &bridge,
            None,
            r.get::<_, i64>(1)?.max(since),
            r.get::<_, Option<i64>>(2)?.unwrap_or(now).min(now),
        );
    }
    Ok(gaps)
}

#[test]
fn the_oldest_gaps_survive_a_full_page_in_any_arrival_order() {
    let mut page = Listed::default();
    let bridge = "gitlab".parse().unwrap();
    for i in (0..105).rev().chain(105..110) {
        add(&mut page, &bridge, None, i, i + 1);
    }
    assert_eq!((page.rows.len(), page.more, page.total()), (100, 10, 110));
    for (i, gap) in page.rows.iter().enumerate() {
        assert_eq!(gap.from, from_ns(i as i64));
    }
}
