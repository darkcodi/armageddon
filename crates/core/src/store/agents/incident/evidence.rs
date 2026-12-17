//! Bounded, current facts for one observation. Never infer a resolution
//! from an incomplete scan or the absence of another firing.
use super::source::Source;
use super::*;
use crate::{
    coverage::{self, Health, HealthInput, Interval},
    store::{events::EVENT_COLUMNS, report, scans::status_of, time::from_ns},
};
use armageddon_proto::{ScanStatus, local_api::ScopeHealth, scans::LastReport};
use std::collections::HashSet;

pub(super) const WINDOW: i64 =
    armageddon_proto::local_api::agents::incident::MAX_WINDOW_SECONDS as i64 * 1_000_000_000;
pub(super) const CHANGES: &str =
    "SELECT {EVENT_COLUMNS},length(CAST(e.event AS BLOB)) FROM events e
 WHERE e.bridge_id=?1 AND e.link_source=?2 AND e.subject=?3 AND e.occurred_at>=?4
 AND e.kind IN ('alert.fired','query.threshold_breached','alert.resolved')
 AND e.id<>?5 ORDER BY e.occurred_at LIMIT 101";
pub(super) const TRIGGER: &str = "SELECT {EVENT_COLUMNS} FROM events e WHERE e.change_seq=?1";
pub(super) const REPORTS: &str = "SELECT seq,window_from,window_to,status FROM scan_reports
 WHERE bridge_id=?1 AND scope=?2 AND request_id IS NULL AND window_to>?3
 AND seq>?4 AND window_from<?5 LIMIT 513";
pub(super) const LAST: &str = "SELECT scan_id,status,received_at FROM scan_reports
 WHERE bridge_id=?1 AND scope=?2 AND seq>?3 AND request_id IS NULL ORDER BY seq DESC LIMIT 3";

pub(super) fn changes(
    conn: &Connection,
    bridge: &BridgeId,
    e: &Event,
    source: &Source,
    at: Timestamp,
) -> Result<Option<Vec<FoundEvent>>, StoreError> {
    let mut stmt = conn.prepare_cached(&CHANGES.replace("{EVENT_COLUMNS}", EVENT_COLUMNS))?;
    let mut rows = stmt.query(params![
        bridge.as_str(),
        source.identity,
        e.subject.as_str(),
        source.since,
        e.id.as_str()
    ])?;
    let mut out = Vec::new();
    let mut times = HashSet::new();
    let mut bytes = 0usize;
    while let Some(r) = rows.next()? {
        bytes = bytes.saturating_add(usize::try_from(r.get::<_, i64>(8)?).unwrap_or(usize::MAX));
        if out.len() >= 100 || bytes > super::super::MAX_INTAKE_BYTES {
            return Ok(None);
        }
        let row = proposals::found(r)?;
        let other = &row.event;
        if other.scope != e.scope
            || other.occurred_at >= e.occurred_at
            || !times.insert(other.occurred_at)
            || other.deleted
            || other.truncated
            || other.request_id.is_some()
            || other.id.system() != "splunk"
            || other.actor.as_ref().is_some_and(|a| a.is_me)
            || other.fields.operations().is_err()
            || other
                .edited_at
                .is_some_and(|t| t < other.occurred_at || t > at)
            || row.observed_at > at
            || row.revised_at > at
            || row.received_at > row.revised_at
        {
            return Ok(None);
        }
        out.push(row);
    }
    Ok(Some(out))
}

fn coverage(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &ScopeId,
    source: &Source,
    range: Interval,
) -> Result<Option<ScopeCoverage>, StoreError> {
    let mut latest = Vec::new();
    let mut last_report = None;
    let mut stmt = conn.prepare_cached(LAST)?;
    let mut rows = stmt.query(params![bridge.as_str(), scope.as_str(), source.after_scan])?;
    while let Some(r) = rows.next()? {
        let status = status_of(&r.get::<_, String>(1)?)?;
        if latest.is_empty() {
            last_report = Some(LastReport {
                scan_id: r.get::<_, String>(0)?.try_into().map_err(|_| corrupt())?,
                received_at: from_ns(r.get(2)?),
                status,
            });
        }
        latest.push(status);
    }
    let until = source.complete_until;
    let input = HealthInput {
        latest: &latest,
        interval_seconds: source.interval,
        complete_until: until,
        declared_at: source.since,
        watched_since: source.since,
        now: range.to,
    };
    let health = match coverage::health(input) {
        Health::Fresh => ScopeHealth::Fresh,
        Health::Stale { since } => ScopeHealth::Stale { since },
        Health::Broken => ScopeHealth::Broken,
    };
    let mut stmt = conn.prepare_cached(REPORTS)?;
    let mut rows = stmt.query(params![
        bridge.as_str(),
        scope.as_str(),
        range.from,
        source.after_scan,
        range.to
    ])?;
    let mut windows = [Vec::new(), Vec::new(), Vec::new()];
    let mut n = 0;
    while let Some(r) = rows.next()? {
        n += 1;
        if n > 512 {
            return Ok(None);
        }
        let slot = match status_of(&r.get::<_, String>(3)?)? {
            ScanStatus::Complete => 0,
            ScanStatus::Partial => 1,
            ScanStatus::Failed => 2,
        };
        windows[slot].push(Interval::new(r.get(1)?, r.get(2)?));
    }
    let failed_scans = u64::try_from(windows[2].len()).map_err(|_| corrupt())?;
    // Explicitly include the uncovered tail even when the normal UI is
    // still inside a fresh scope's grace period.
    let (timeline, gaps) = report::segments(windows, range, false, until);
    if timeline.len() > 512 || gaps.len() > 513 {
        return Ok(None);
    }
    let (events, late): (u32, u32) = conn
        .prepare_cached(
            "SELECT count(*),coalesce(sum(late),0)
        FROM (SELECT late FROM events WHERE bridge_id=?1 AND scope=?2 AND occurred_at>=?3
        AND occurred_at<?4 AND link_source=?5 AND deleted=0 LIMIT 10001)",
        )?
        .query_row(
            params![
                bridge.as_str(),
                scope.as_str(),
                range.from,
                range.to,
                source.identity
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
    if events > 10000 {
        return Ok(None);
    }
    Ok(Some(ScopeCoverage {
        bridge: bridge.clone(),
        scope: scope.clone(),
        interval_seconds: source.interval,
        health,
        complete_until: until.map(from_ns),
        last_report,
        timeline,
        gaps,
        events: events.into(),
        late: late.into(),
        failed_scans,
    }))
}

pub(super) fn read(
    conn: &Connection,
    key: &IncidentKey,
    at: Timestamp,
) -> Result<Option<IncidentEvidence>, StoreError> {
    let Ok(seq) = i64::try_from(key.generation) else {
        return Ok(None);
    };
    let Some(bound) = source::binding(conn, seq, "ready", at)? else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(&TRIGGER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS))?;
    let mut rows = stmt.query([seq])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let mut trigger = proposals::found(r)?;
    // A duplicate delivery refreshes the public transport tag. Only
    // this investigation's authenticated echo is still a watched alert.
    if let Some(request) = trigger.event.request_id.take()
        && !session::request::receipt::echo(conn, seq, &request, &trigger.event.id)?
    {
        return Ok(None);
    }
    let e = &trigger.event;
    if trigger.bridge != key.bridge
        || e.subject != key.subject
        || trigger.observed_at > at
        || trigger.revised_at > at
        || trigger.received_at > trigger.revised_at
        || !serious(e)
    {
        return Ok(None);
    }
    let Some(source) = source::verified(conn, &key.bridge, e, &bound)? else {
        return Ok(None);
    };
    let Link::Active(workstream) = link(conn, &key.bridge, &key.subject, &source.identity)? else {
        return Ok(None);
    };
    if bound.workstream.as_deref() != Some(workstream.as_str()) {
        return Ok(None);
    }
    let Some(changes) = changes(conn, &key.bridge, e, &source, at)? else {
        return Ok(None);
    };
    let scope = e.scope.clone().ok_or_else(corrupt)?;
    let range = Interval::new(source.since.max(ns(at)?.saturating_sub(WINDOW)), ns(at)?);
    let Some(coverage) = coverage(conn, &key.bridge, &scope, &source, range)? else {
        return Ok(None);
    };
    if !coverage
        .timeline
        .iter()
        .any(|s| s.status != ScanStatus::Failed && s.from <= e.occurred_at && e.occurred_at < s.to)
    {
        return Ok(None);
    }
    Ok(Some(IncidentEvidence {
        key: key.clone(),
        workstream,
        registration: source.registration,
        scope,
        watched_since: from_ns(source.since),
        coverage_from: from_ns(range.from),
        trigger,
        changes,
        coverage,
        settings: source.settings,
        mapping: source.mapping,
    }))
}
