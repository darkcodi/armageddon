//! First observation and cursor commit are separate gates. A later grant
//! never adopts a pipeline that arrived without both eligible links.
use super::{FixLink, resolve};
use crate::store::{Store, StoreError, events, time::to_ns};
use armageddon_proto::{BridgeId, Event};
use rusqlite::{Connection, params};

impl Store {
    /// Enable new move-on-fix candidates for this store only. Call before
    /// `begin_intake` when the worker is present. Repeated calls do nothing.
    /// The shared triage cursor survives a restart even without this worker.
    pub fn enable_fix_intake(&mut self) {
        self.fix_intake_enabled = true;
    }
}

// Store only the latest observation, even before the first triage. An
// identical report is neutral. A second observation at the same source
// instant destroys certainty until a strictly later one arrives.
const OBSERVE: &str = "INSERT INTO fix_pipelines(gitlab,change_ref,source,at,winner)
 SELECT bridge_id,?3,link_source,occurred_at,change_seq FROM events
 WHERE bridge_id=?1 AND id=?2 AND link_source IS NOT NULL
 ON CONFLICT(gitlab,change_ref) DO UPDATE SET
  winner=CASE WHEN source<>excluded.source OR excluded.at>at THEN excluded.winner END,
  source=excluded.source,at=excluded.at
 WHERE source<>excluded.source OR excluded.at>at
 OR (excluded.at=at AND winner IS NOT NULL AND winner<>excluded.winner)";

const INVALID_PIPELINE: &str = "UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE gitlab=?1 AND change_ref=?2 AND stage NOT IN ('stale','failed','expired')
 AND seq IS NOT (SELECT winner FROM fix_pipelines WHERE gitlab=?1 AND change_ref=?2)";

// The V30 head update has already ignored older observations and
// accounted for contrary reports on the same clock tick.
const INVALID_CHANGE: &str = "UPDATE fix_intake AS f SET stage='stale',waiting=NULL
 WHERE gitlab=?1 AND change_ref=?2 AND stage NOT IN ('stale','failed','expired')
 AND (NOT EXISTS(SELECT 1 FROM change_heads h WHERE h.bridge_id=f.gitlab AND h.subject=f.change_ref
       AND h.link_source=f.gitlab_source AND h.sha=f.head)
  OR EXISTS(SELECT 1 FROM events e WHERE e.bridge_id=f.gitlab AND e.subject=f.change_ref
       AND e.link_source=f.gitlab_source AND e.deleted=0 AND e.kind='change.opened'
       AND e.change_seq<>f.opening_seq)
  OR EXISTS(SELECT 1 FROM events e WHERE e.bridge_id=f.gitlab AND e.subject=f.change_ref
       AND e.link_source=f.gitlab_source AND e.deleted=0 AND e.kind GLOB 'change.*'
       AND (e.kind IN ('change.closed','change.merged') OR json_extract(e.event,'$.fields.state') IN ('closed','merged'))
       AND e.occurred_at>=(SELECT occurred_at FROM events WHERE change_seq=f.opening_seq)))";

const INVALID_TICKET: &str = "UPDATE fix_intake SET stage='stale',waiting=NULL
 WHERE jira=?1 AND ticket=?2 AND stage NOT IN ('stale','failed','expired')
 AND ?3>=(SELECT occurred_at FROM events WHERE change_seq=seq)
 AND ?4<>(SELECT id FROM events WHERE change_seq=ticket_seq)";

// Bind one specific current ticket observation. Ordinary comments
// arriving later need not replace the evidence for the chosen link.
const STAMP: &str = "INSERT INTO fix_intake
 (seq,gitlab,gitlab_source,gitlab_scope,jira,jira_source,jira_scope,change_ref,ticket,head,
  opening_seq,ticket_seq,workstream,stage)
 SELECT p.change_seq,p.bridge_id,p.link_source,p.scope,t.bridge_id,t.link_source,t.scope,
  o.subject,t.subject,?5,o.change_seq,t.change_seq,?6,'intake'
 FROM events p JOIN events o ON o.bridge_id=p.bridge_id AND o.subject=?2 AND o.link_source=p.link_source
 JOIN bridges b ON b.bridge_id=?3 JOIN hellos h ON h.bridge_id=b.bridge_id
 JOIN events t ON t.bridge_id=b.bridge_id AND t.subject=?4 AND t.link_source=b.link_source
 JOIN scopes s ON s.bridge_id=b.bridge_id AND s.scope=t.scope
 WHERE p.change_seq=?1 AND o.kind='change.opened' AND o.deleted=0
 AND t.kind GLOB 'ticket.*' AND t.deleted=0 AND t.request_id IS NULL
 AND t.kind IN (SELECT value FROM json_each(h.hello,'$.event_kinds'))
 AND NOT EXISTS(SELECT 1 FROM agent_investigator_ask WHERE bridge_id IN (p.bridge_id,b.bridge_id))
 ORDER BY t.occurred_at DESC,t.change_seq DESC LIMIT 1
 ON CONFLICT(gitlab,gitlab_source,change_ref,jira,jira_source,ticket,head) DO NOTHING";

pub(in crate::store) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    can_stamp: bool,
) -> Result<(), StoreError> {
    if event.deleted {
        return Ok(());
    }
    let kind = event.kind.as_str();
    if kind.starts_with("change.") && event.subject.ref_type() == "mr" {
        conn.prepare_cached(INVALID_CHANGE)?
            .execute(params![bridge.as_str(), event.subject.as_str()])?;
    } else if matches!(kind, "ticket.assigned" | "ticket.transitioned") {
        conn.prepare_cached(INVALID_TICKET)?.execute(params![
            bridge.as_str(),
            event.subject.as_str(),
            to_ns(event.occurred_at),
            event.id.as_str()
        ])?;
    } else if kind.starts_with("pipeline.") {
        for mr in event
            .refs
            .iter()
            .filter(|r| r.system() == "gitlab" && r.ref_type() == "mr")
        {
            if conn.prepare_cached(OBSERVE)?.execute(params![
                bridge.as_str(),
                event.id.as_str(),
                mr.as_str()
            ])? != 0
            {
                conn.prepare_cached(INVALID_PIPELINE)?
                    .execute(params![bridge.as_str(), mr.as_str()])?;
            }
        }
        if can_stamp
            && kind == "pipeline.succeeded"
            && event.edited_at.is_none()
            && conn
                .prepare_cached("SELECT 1 FROM agent_intake WHERE only=1")?
                .exists([])?
        {
            let seq = events::last_change(conn)?;
            if let Some(link) = resolve(conn, seq)? {
                stamp(conn, seq, &link)?;
            }
        }
    }
    Ok(())
}

fn stamp(conn: &Connection, seq: i64, link: &FixLink) -> Result<(), StoreError> {
    conn.prepare_cached(STAMP)?.execute(params![
        seq,
        link.change.as_str(),
        link.jira.as_str(),
        link.ticket.as_str(),
        link.head.as_str(),
        link.workstream.as_str()
    ])?;
    Ok(())
}

const BOUND: &str = "SELECT 1 FROM fix_intake f
 JOIN events p ON p.change_seq=f.seq AND p.link_source=f.gitlab_source AND p.scope=f.gitlab_scope
 JOIN events o ON o.change_seq=f.opening_seq AND o.link_source=f.gitlab_source AND o.scope=f.gitlab_scope
 JOIN events t ON t.change_seq=f.ticket_seq AND t.link_source=f.jira_source AND t.scope=f.jira_scope
 JOIN bridges b ON b.bridge_id=f.jira AND b.link_source=f.jira_source
 JOIN scopes s ON s.bridge_id=b.bridge_id AND s.scope=t.scope
 JOIN hellos h ON h.bridge_id=b.bridge_id
 WHERE f.seq=?1 AND f.stage NOT IN ('stale','failed','expired')
 AND f.gitlab=?2 AND f.change_ref=?3 AND f.head=?4 AND f.jira=?5 AND f.ticket=?6 AND f.workstream=?7
 AND t.kind IN (SELECT value FROM json_each(h.hello,'$.event_kinds'))
 AND NOT EXISTS(SELECT 1 FROM agent_investigator_ask WHERE bridge_id IN (f.gitlab,f.jira))";

/// For the queue, dispatch guard and publication transaction. Recheck
/// the exact original pair, not a new resolution of the same names.
pub(super) fn current(conn: &Connection, seq: i64) -> Result<bool, StoreError> {
    let Some(link) = resolve(conn, seq)? else {
        return Ok(false);
    };
    bound(conn, seq, &link)
}

/// Reuse a link resolved inside this same transaction.
pub(super) fn bound(conn: &Connection, seq: i64, link: &FixLink) -> Result<bool, StoreError> {
    Ok(conn.prepare_cached(BOUND)?.exists(params![
        seq,
        link.gitlab.as_str(),
        link.change.as_str(),
        link.head.as_str(),
        link.jira.as_str(),
        link.ticket.as_str(),
        link.workstream.as_str()
    ])?)
}

pub(in crate::store) fn select(conn: &Connection, seq: i64) -> Result<bool, StoreError> {
    if !conn
        .prepare_cached("SELECT 1 FROM fix_intake WHERE seq=?1 AND stage='intake'")?
        .exists([seq])?
        || !current(conn, seq)?
    {
        return Ok(false);
    }
    Ok(conn
        .prepare_cached("UPDATE fix_intake SET stage='work' WHERE seq=?1 AND stage='intake'")?
        .execute([seq])?
        == 1)
}

#[test]
fn fix_observations_and_exact_rechecks_do_not_scan_history() {
    let s = crate::store::tests::blank();
    for (sql, indexes) in [
        (OBSERVE, &["events"] as &[&str]),
        (INVALID_PIPELINE, &["fix_mr", "PRIMARY KEY"]),
        (INVALID_CHANGE, &["fix_mr", "fix_openings", "review_closed"]),
        (INVALID_TICKET, &["fix_issue"]),
        (
            "UPDATE fix_intake SET stage='stale',waiting=NULL WHERE
              (seq=?1 OR opening_seq=?1 OR ticket_seq=?1) AND stage NOT IN ('stale','failed','expired')",
            &["fix_opened","fix_observed","INTEGER PRIMARY KEY"],
        ),
        (STAMP, &["fix_tickets", "fix_openings"]),
        (BOUND, &["INTEGER PRIMARY KEY"]),
        (super::LATEST, &["PRIMARY KEY"]),
        (super::PAIR, &["SEARCH g USING PRIMARY KEY", "SEARCH j USING PRIMARY KEY"]),
        (super::CLOSED, &["review_closed"]),
        (super::JIRA, &["fix_tickets"]),
        (
            "UPDATE fix_intake SET stage='work',waiting=NULL WHERE waiting=?1",
            &["sqlite_autoindex_fix_intake"],
        ),
        (
            "SELECT seq FROM fix_intake WHERE stage='work' AND seq>?1 ORDER BY seq LIMIT 25",
            &["fix_stage"],
        ),
    ] {
        let mut st = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = st
            .query_map(
                rusqlite::params_from_iter(vec![0; st.parameter_count()]),
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            indexes.iter().all(|idx| plan.contains(idx))
                && !plan.contains("TEMP B-TREE")
                && !plan
                    .lines()
                    .any(|l| l.starts_with("SCAN ") && !l.contains("VIRTUAL TABLE")),
            "{sql}\n{plan}"
        );
    }
}
