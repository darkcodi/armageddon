//! An alert earns a single generation at first ingest. Triage creates the
//! investigation. Only the matching scan can confirm the observed event.
//! No session, permission, search or action is created here.
mod evidence;
pub(in crate::store) mod session;
mod source;

use std::num::NonZeroU64;

use super::{AgentsError, IntakeEvent, ns};
use crate::{
    effects::Executed,
    store::{Store, StoreError, proposals},
};
use armageddon_proto::{
    BridgeId, Event, Ref, ScopeId, Timestamp,
    events::Severity,
    local_api::{
        IncidentMappingId, ScopeCoverage, WorkstreamId,
        agents::{incident::IncidentConfig, settings::AgentSettings},
        events::FoundEvent,
    },
};
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IncidentKey {
    pub bridge: BridgeId,
    pub subject: Ref,
    pub generation: u64,
}

pub struct IncidentSearch {
    pub id: IncidentMappingId,
    pub revision: NonZeroU64,
    pub config: IncidentConfig,
    pub channel_registration: Option<[u8; 16]>,
}

/// Private input for the deterministic incident playbook. Every change
/// and the scan evidence are from this registration and watched scope.
pub struct IncidentEvidence {
    pub key: IncidentKey,
    pub workstream: WorkstreamId,
    pub registration: [u8; 16],
    pub scope: ScopeId,
    pub watched_since: Timestamp,
    pub coverage_from: Timestamp,
    pub trigger: FoundEvent,
    pub changes: Vec<FoundEvent>,
    pub coverage: ScopeCoverage,
    pub settings: AgentSettings,
    pub mapping: Option<IncidentSearch>,
}

#[derive(Default)]
pub struct IncidentPage {
    pub keys: Vec<IncidentKey>,
    pub scanned: usize,
    pub through: Option<u64>,
}

fn corrupt() -> StoreError {
    StoreError::decode("incident", "invalid intake binding")
}

fn serious(e: &Event) -> bool {
    matches!(e.kind.as_str(), "alert.fired" | "query.threshold_breached")
        && e.fields
            .operations()
            .is_ok_and(|f| !matches!(f.severity, Some(Severity::Low | Severity::Info)))
}

const STAMP: &str = "INSERT INTO incident_intake
 (seq,bridge_id,registration,subject,scope,event_id,revision,occurred_at,watched_since,
 settings_revision,mapping,generation,scan_id,after_scan,expires,stage)
 SELECT change_seq,bridge_id,?3,subject,scope,id,revision,occurred_at,?4,?5,?6,?7,scan_id,(SELECT coalesce(max(seq),0) FROM scan_reports),?8,'intake'
 FROM events WHERE bridge_id=?1 AND id=?2 AND revision=1
 AND EXISTS(SELECT 1 FROM agent_intake WHERE only=1 AND cursor<change_seq)
 AND NOT EXISTS(SELECT 1 FROM scan_reports r WHERE r.bridge_id=?1 AND r.scan_id=events.scan_id)";

// A valid resolution is different from a missing report. A tie or
// ambiguous sender cannot establish how the previous episode ended.
const END: &str = "UPDATE incident_intake SET stage=CASE
 WHEN occurred_at=?4 OR scope IS NOT ?3 THEN 'stale' ELSE ?5 END
 WHERE bridge_id=?1 AND subject=?2 AND occurred_at<=?4 AND event_id<>?6
 AND stage IN ('intake','waiting','ready')";

pub(in crate::store) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    e: &Event,
    now: jiff::Timestamp,
    new: bool,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if e.subject.ref_type() != "search" {
        return Ok(());
    }
    let transition = matches!(
        e.kind.as_str(),
        "alert.fired" | "alert.resolved" | "query.threshold_breached"
    );
    let mine = e.actor.as_ref().is_some_and(|a| a.is_me);
    if !transition && !mine {
        return Ok(());
    }
    let at = ns(e.occurred_at)?;
    let valid = transition
        && !mine
        && !e.deleted
        && !e.truncated
        && e.request_id.is_none()
        && e.id.system() == "splunk"
        && e.fields.operations().is_ok()
        && e.occurred_at.as_jiff() <= now
        && e.observed_at.is_none_or(|t| t.as_jiff() <= now);
    let end = if !valid {
        "stale"
    } else if e.kind.as_str() == "alert.resolved" {
        "resolved"
    } else {
        "superseded"
    };
    conn.prepare_cached(END)?.execute(params![
        bridge.as_str(),
        e.subject.as_str(),
        e.scope.as_ref().map(ScopeId::as_str),
        at,
        end,
        e.id.as_str()
    ])?;
    if valid
        && e.kind.as_str() == "alert.resolved"
        && let Some(scope) = &e.scope
    {
        crate::store::pins::rest_oncall_resolved(conn, bridge, &e.subject, scope, at, now, out)?;
    }
    if !new || !valid || !serious(e) || e.edited_at.is_some() {
        return Ok(());
    }
    let Some(source) = source::current(conn, bridge, e)? else {
        return Ok(());
    };
    // Keep the same upper bound as the search window. No late report
    // can schedule work after this observation has aged out.
    let expires = at.saturating_add(evidence::WINDOW);
    if expires <= crate::store::now_ns(now)? {
        return Ok(());
    }
    conn.prepare_cached(STAMP)?.execute(params![
        bridge.as_str(),
        e.id.as_str(),
        source.registration,
        source.since,
        source.settings.revision,
        source.mapping.as_ref().map(|m| m.id.as_str()),
        source
            .mapping
            .as_ref()
            .map(|m| i64::try_from(m.revision.get()))
            .transpose()
            .map_err(|_| corrupt())?,
        expires
    ])?;
    Ok(())
}

const LINKS: &str =
    "SELECT l.workstream_id,w.state,l.source_bridge,l.source_identity FROM workstream_links l
 JOIN workstreams w ON w.id=l.workstream_id WHERE l.ref=?1 LIMIT 2";

enum Link {
    New,
    Active(WorkstreamId),
    Blocked,
}
fn link(
    conn: &Connection,
    bridge: &BridgeId,
    r: &Ref,
    identity: &[u8],
) -> Result<Link, StoreError> {
    let mut stmt = conn.prepare_cached(LINKS)?;
    let mut rows = stmt.query([r.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(Link::New);
    };
    let id: String = row.get(0)?;
    if !matches!(
        row.get::<_, String>(1)?.as_str(),
        "next" | "doing" | "waiting"
    ) || row.get::<_, Option<String>>(2)?.as_deref() != Some(bridge.as_str())
        || row.get::<_, Option<Vec<u8>>>(3)?.as_deref() != Some(identity)
        || rows.next()?.is_some()
    {
        return Ok(Link::Blocked);
    }
    Ok(Link::Active(id.try_into().map_err(|_| corrupt())?))
}

// The event may have arrived before its report, while the cursor
// commits afterwards. Never walk untriaged alerts at scan ingest.
const FIRST_REPORT: &str = "UPDATE incident_intake SET confirmed=CASE WHEN scan_id IS NULL THEN
 (SELECT r.seq FROM scan_reports r WHERE r.bridge_id=incident_intake.bridge_id
  AND r.scope=incident_intake.scope AND r.seq>incident_intake.after_scan ORDER BY r.seq LIMIT 1)
 ELSE (SELECT r.seq FROM scan_reports r WHERE r.bridge_id=incident_intake.bridge_id
  AND r.scan_id=incident_intake.scan_id AND r.seq>incident_intake.after_scan) END
 WHERE seq=?1 AND stage='intake' AND confirmed IS NULL";

pub(super) fn select(
    conn: &Connection,
    row: &IntakeEvent,
    at: Timestamp,
    out: &mut Executed,
) -> Result<bool, StoreError> {
    let e = &row.event.event;
    if !serious(e) || row.history || row.answered {
        return Ok(false);
    }
    conn.prepare_cached(FIRST_REPORT)?.execute([row.seq])?;
    let Some(bound) = source::binding(conn, row.seq, "intake", at)? else {
        return Ok(false);
    };
    let bridge = &row.event.bridge;
    let Some(source) = source::verified(conn, bridge, e, &bound)? else {
        return Ok(false);
    };
    if evidence::changes(conn, bridge, e, &source, at)?.is_none() {
        return Ok(false);
    }
    let workstream = match link(conn, bridge, &e.subject, &source.identity)? {
        Link::Blocked => return Ok(false),
        Link::Active(id) => id,
        Link::New => {
            proposals::incident_workstream(conn, bridge, e, source.identity, at.as_jiff(), out)?
        }
    };
    // Keep the workstream even under pressure. Bound pending scan joins
    // independently of the number of historic investigations.
    let stage = if bound.confirmed {
        "ready"
    } else if conn
        .prepare_cached("SELECT 1 FROM incident_intake WHERE stage='waiting' LIMIT 1 OFFSET 255")?
        .exists([])?
    {
        "expired"
    } else {
        "waiting"
    };
    conn.execute(
        "UPDATE incident_intake SET stage=?2,workstream=?3 WHERE seq=?1 AND stage='intake'",
        params![row.seq, stage, workstream.as_str()],
    )?;
    Ok(stage == "ready")
}

const PAGE: &str = "SELECT seq,bridge_id,subject FROM incident_intake INDEXED BY incident_unclaimed WHERE stage='ready' AND owner_digest IS NULL AND seq>?1 ORDER BY seq LIMIT ?2";
impl Store {
    /// Opt in on this writer only, before begin_intake. Never restored by reopening.
    pub fn enable_incident_intake(&mut self) {
        self.incident_intake_enabled = true;
    }

    /// Ascending exclusive sequence. Continue from through even when
    /// subsequent validation rejects the entire page.
    pub fn incident_work(
        &self,
        after: Option<u64>,
        limit: usize,
    ) -> Result<IncidentPage, AgentsError> {
        let mut page = IncidentPage::default();
        if !self.incident_intake_enabled {
            return Ok(page);
        }
        let cursor = super::u64_col(after.unwrap_or(0), "after")?;
        let mut stmt = self.conn.prepare_cached(PAGE)?;
        let mut rows = stmt.query(params![
            cursor,
            i64::try_from(limit.clamp(1, 25)).map_err(|_| corrupt())?
        ])?;
        while let Some(row) = rows.next()? {
            let generation = super::from_col(row.get(0)?, "incident generation")?;
            page.through = Some(generation);
            page.scanned += 1;
            page.keys.push(IncidentKey {
                bridge: row.get::<_, String>(1)?.try_into().map_err(|_| corrupt())?,
                subject: row.get::<_, String>(2)?.try_into().map_err(|_| corrupt())?,
                generation,
            });
        }
        Ok(page)
    }

    /// Private, consistent evidence for a ready generation. Missing,
    /// expired or no longer eligible work returns None.
    pub fn incident_evidence(
        &self,
        key: &IncidentKey,
        now: jiff::Timestamp,
    ) -> Result<Option<IncidentEvidence>, AgentsError> {
        if !self.incident_intake_enabled {
            return Ok(None);
        }
        let tx = self.conn.unchecked_transaction()?;
        let result = evidence::read(&tx, key, now.into())?;
        tx.commit()?;
        Ok(result)
    }
}

// Expiry is latched by the same wake sweep as the triage cursor's records.
// Bound each sweep and leave the next deadline due if there's more.
const EXPIRING: &str = "SELECT seq FROM incident_intake INDEXED BY incident_expiry WHERE stage IN ('intake','waiting','ready')
 AND expires<=?1 ORDER BY expires LIMIT 500";

pub(in crate::store) fn expire(conn: &Connection, now: jiff::Timestamp) -> Result<(), StoreError> {
    conn.prepare_cached(&format!(
        "UPDATE incident_intake SET stage='expired' WHERE seq IN ({EXPIRING})"
    ))?
    .execute([crate::store::now_ns(now)?])?;
    Ok(())
}
pub(in crate::store) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn.query_row(
        "SELECT min(expires) FROM incident_intake INDEXED BY incident_expiry WHERE stage IN ('intake','waiting','ready')",
        [],
        |r| r.get(0),
    )?)
}

#[test]
fn investigation_read_and_invalidation_use_bounded_indexes() {
    let s = crate::store::tests::blank();
    let plans = [
        (STAMP, "sqlite_autoindex_events"),
        (END, "incident_active"),
        (LINKS, "PRIMARY KEY"),
        (PAGE, "incident_unclaimed"),
        (EXPIRING, "incident_expiry"),
        (FIRST_REPORT,"scan_reports_by_scope"),
        (FIRST_REPORT,"sqlite_autoindex_scan_reports"),
        (source::SOURCE, "PRIMARY KEY"),
        (source::CHANNEL, "sqlite_autoindex_scopes"),
        (evidence::CHANGES, "incident_transitions"),
        (evidence::REPORTS, "incident_reports"),
        (evidence::LAST, "incident_latest"),
        (evidence::TRIGGER, "events_by_change"),
        ("SELECT 1 FROM incident_intake WHERE confirmed=?1 AND stage='ready'", "incident_confirmed"),
        ("SELECT seq FROM incident_intake WHERE bridge_id=?1 AND scope=?2 AND (scan_id IS NULL OR scan_id=?3)
           AND stage='waiting'", "incident_waiting"),
    ];
    for (sql, index) in plans {
        let sql = sql.replace("{EVENT_COLUMNS}", crate::store::events::EVENT_COLUMNS);
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = stmt
            .query_map(
                rusqlite::params_from_iter(vec![0; stmt.parameter_count()]),
                |r| r.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains(index)
                && !plan.contains("TEMP B-TREE")
                && !plan
                    .lines()
                    .any(|l| l.starts_with("SCAN ") && !l.contains("VIRTUAL TABLE")),
            "{sql}\n{plan}"
        );
    }
}
