//! Private host adapter. Only Saved and the workstream marks are published.
//! Ownership bytes are checked by the daemon against the typed checkout
//! binding. The store keeps them write-once and never interprets a path.

pub mod finish;

use super::{ReviewEvidence, ReviewId, acquire};
use crate::effects::Executed;
use crate::store::{
    AgentsError, MayPropose, Saved, SessionRecord, Store, StoreError, StoredSession,
    agents::{RunOutcome, conflict, invalid, known_session, ns, runs, sessions, settings},
    proposals,
    time::from_ns,
};
use armageddon_proto::local_api::{
    agents::{Failure, Held, SessionState, settings::RoleSettings},
    proposals::AgentRole,
};
use armageddon_proto::{
    BridgeId, CommitSha, EventId, Ref, RequestId, Timestamp,
    local_api::{ReviewMappingId, WorkstreamId, agents::review::ReviewProject, ids::SessionId},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewKey {
    pub bridge: BridgeId,
    pub change: Ref,
    pub sequence: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewClaim {
    pub key: ReviewKey,
    pub registered_at: Timestamp,
    pub project: Ref,
    pub mapping: ReviewMappingId,
    pub repository: [u8; 32],
    pub head: CommitSha,
    pub session: SessionId,
    pub claude: String,
    pub source: Vec<u8>,
    pub trigger: EventId,
    pub workstream: Option<WorkstreamId>,
    pub object_read: RequestId,
    pub diff_read: RequestId,
}

/// Only a fresh or freshly revalidated job includes the private directory.
/// The immutable claim itself contains only the repository fingerprint.
pub struct ReviewJob {
    pub claim: ReviewClaim,
    pub record: StoredSession,
    pub evidence: ReviewEvidence,
    pub project: ReviewProject,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the new job returns its ordinary publication marks together"
)]
pub enum ReviewClaimed {
    Existing(SessionId),
    New(Box<ReviewJob>, Saved, Executed),
}

#[derive(Clone, PartialEq, Eq)]
pub enum ReviewSnapshot {
    Creating(Vec<u8>),
    Prepared(Vec<u8>),
}

pub enum ReviewPhase {
    Preparing(Option<Vec<u8>>),
    Queued(Vec<u8>),
    Started(String),
    Cleanup(ReviewSnapshot),
}

pub struct ReviewPending {
    pub claim: ReviewClaim,
    pub record: StoredSession,
    pub phase: ReviewPhase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReviewEnd {
    Failed,
    Stopped,
    /// Recovery established that the run never started.
    Interrupted,
    /// The launch might have succeeded. Retain the receipt indefinitely.
    Uncertain,
}

pub struct ReviewClosed {
    pub saved: Option<Saved>,
    /// The host may try verified cleanup, subject to its exclusive lock.
    pub cleanup: bool,
}

const MAX_RECORD_BYTES: usize = 64 * 1024;
const ELIGIBLE: &str = "SELECT 1 FROM review_intake WHERE seq=?1 AND bridge_id=?2
 AND subject=?3 AND stage='ready' AND claimed=0";
const OWNED: &str =
    "SELECT 1 FROM agent_sessions s JOIN review_sessions r ON r.session_id=s.id WHERE s.seq=?1";
const END: &str = "SELECT phase,owner IS NOT NULL FROM review_sessions
 WHERE generation=?1 AND binding=?2 AND run IS ?3";
const BINDING: &str = "SELECT binding FROM review_sessions WHERE generation=?1";
const MAPPING: &str =
    "SELECT b.created_at,p.project,p.directory,p.repository FROM review_projects p
 JOIN bridges b ON b.bridge_id=p.bridge_id AND b.link_source=p.link_source
 WHERE p.id=?1 AND p.bridge_id=?2 AND p.link_source=?3";
// Never choose the first of several or mistake a historical chip for a
// current source. Check both the request's timeline and the exact MR link.
const LINKS: &str = "SELECT l.workstream_id,w.state,k.ref,k.source_bridge,k.source_identity
 FROM workstream_events l LEFT JOIN workstreams w ON w.id=l.workstream_id
 LEFT JOIN workstream_links k ON k.workstream_id=l.workstream_id AND k.ref=?2
 WHERE l.event=(SELECT rowid FROM events WHERE change_seq=?1) LIMIT 2";

fn corrupt() -> StoreError {
    StoreError::decode("review session", "inconsistent review receipt")
}

fn encode(value: &impl Serialize) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|_| corrupt())
}

fn sequence(key: &ReviewKey) -> Result<i64, AgentsError> {
    i64::try_from(key.sequence)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("review", "invalid generation"))
}

pub(in crate::store) fn bound(conn: &Connection, id: &SessionId) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM review_sessions WHERE session_id=?1")?
        .exists([id.as_str()])?)
}

pub(in crate::store) fn ordinary(conn: &Connection, seq: i64) -> Result<(), AgentsError> {
    if conn.prepare_cached(OWNED)?.exists([seq])? {
        return Err(conflict("reserved review session"));
    }
    Ok(())
}

fn links_match(
    conn: &Connection,
    e: &ReviewEvidence,
    expected: Option<&WorkstreamId>,
) -> Result<bool, StoreError> {
    let mut stmt = conn.prepare_cached(LINKS)?;
    let mut rows = stmt.query(params![e.trigger.seq, e.change.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(expected.is_none()
            && !conn
                .prepare_cached("SELECT 1 FROM workstream_links WHERE ref=?1")?
                .exists([e.change.as_str()])?);
    };
    let Some(id) = expected else { return Ok(false) };
    let bridge: Option<String> = row.get(3)?;
    let source: Option<Vec<u8>> = row.get(4)?;
    Ok(row.get::<_, String>(0)? == id.as_str()
        && matches!(
            row.get::<_, Option<String>>(1)?.as_deref(),
            Some("next" | "doing" | "waiting")
        )
        && row.get::<_, Option<String>>(2)?.is_some()
        && ((bridge.is_none() && source.is_none())
            || (bridge.as_deref() == Some(e.bridge.as_str())
                && source.as_ref() == Some(&e.source)))
        && rows.next()?.is_none())
}

fn job(
    conn: &Connection,
    e: ReviewEvidence,
    record: StoredSession,
) -> Result<ReviewJob, StoreError> {
    let (at, project, directory, repository): (i64, String, String, [u8; 32]) =
        conn.prepare_cached(MAPPING)?.query_row(
            params![e.mapping.as_str(), e.bridge.as_str(), e.source],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let project = ReviewProject {
        id: e.mapping.clone(),
        project: project.try_into().map_err(|_| corrupt())?,
        directory: directory.try_into().map_err(|_| corrupt())?,
    };
    let claim = ReviewClaim {
        key: ReviewKey {
            bridge: e.bridge.clone(),
            change: e.change.clone(),
            sequence: e.id.sequence(),
        },
        registered_at: from_ns(at),
        project: project.project.clone(),
        mapping: e.mapping.clone(),
        repository,
        head: e.head.clone(),
        session: record.record.id.clone(),
        claude: record.record.claude.clone(),
        source: e.source.clone(),
        trigger: e.trigger.event.event.id.clone(),
        workstream: record.record.workstream.clone(),
        object_read: e.object.call.request_id.clone(),
        diff_read: e.diff.call.request_id.clone(),
    };
    Ok(ReviewJob {
        claim,
        record,
        project,
        evidence: e,
    })
}

fn valid_candidate(r: &SessionRecord, role: &RoleSettings, ws: &WorkstreamId) -> bool {
    r.role == AgentRole::Reviewer
        && r.workstream.as_ref() == Some(ws)
        && r.thread.is_none()
        && r.proposes == MayPropose::Any
        && r.cwd == "review"
        && r.model == role.model
        && r.state
            == (SessionState::Queued {
                why: Held::AtOnce,
                since: r.started_at,
            })
        && r.ended_at.is_none()
        && r.running_since.is_none()
        && r.ran_ms == 0
        && r.cost_micros.is_none()
        && r.host.len() <= MAX_RECORD_BYTES
        && r.claude.len() == 36
        && r.claude.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            14 => c == b'4',
            19 => matches!(c, b'8' | b'9' | b'a' | b'b'),
            _ => c.is_ascii_hexdigit() && !c.is_ascii_uppercase(),
        })
}

fn save(tx: &Transaction, r: &SessionRecord, at: Timestamp) -> Result<Saved, AgentsError> {
    if r.host.len() > MAX_RECORD_BYTES {
        return Err(invalid("host", "review record too large"));
    }
    let mut saved = sessions::save_in(tx, r, at)?;
    if !saved.withdrawn.is_empty() {
        return Err(corrupt().into());
    }
    saved.brief.automatic_review = true;
    saved.brief.fit();
    Ok(Saved {
        brief: saved.brief,
        asks: Default::default(),
        pins: saved.pins,
    })
}

impl Store {
    /// Duplicates return only the original id. Neither a duplicate nor a
    /// different triple can invoke the candidate factory.
    /// The factory runs in the writer and must not perform I/O. New
    /// workstreams and displaced suggestions are in the returned Executed.
    pub fn claim_review(
        &mut self,
        key: &ReviewKey,
        role: &RoleSettings,
        make: impl FnOnce(Option<WorkstreamId>) -> Result<SessionRecord, AgentsError>,
    ) -> Result<ReviewClaimed, AgentsError> {
        let seq = sequence(key)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old: Option<String> = tx
            .prepare_cached(BINDING)?
            .query_row([seq], |r| r.get(0))
            .optional()?;
        if let Some(raw) = old {
            let old: ReviewClaim = serde_json::from_str(&raw).map_err(|_| corrupt())?;
            if &old.key != key {
                return Err(conflict("different review target"));
            }
            return Ok(ReviewClaimed::Existing(old.session));
        }
        if !tx.prepare_cached(ELIGIBLE)?.exists(params![
            seq,
            key.bridge.as_str(),
            key.change.as_str()
        ])? {
            return Err(conflict("review is not ready"));
        }
        let evidence = acquire::ready(&tx, ReviewId(seq))?;
        let linked = evidence
            .as_ref()
            .and_then(|e| e.trigger.workstream.as_ref().map(|w| w.id.clone()));
        let valid = match &evidence {
            Some(e) => links_match(&tx, e, linked.as_ref())?,
            None => false,
        };
        if !valid {
            // This exact generation can no longer be claimed. Retire it even if
            // the interrupted scheduler next starts again from the first page.
            tx.execute("UPDATE review_intake SET stage='stale' WHERE seq=?1", [seq])?;
            tx.commit()?;
            return Err(conflict("review evidence or workstream changed"));
        }
        let e = evidence.ok_or_else(corrupt)?;
        if settings::reviewer(&tx)?.as_ref() != Some(role) {
            return Err(conflict("review settings changed"));
        }
        let id = match &linked {
            Some(id) => id.clone(),
            None => crate::ids::workstream_id(e.trigger.event.received_at.as_jiff())
                .map_err(StoreError::from)?,
        };
        let r = make(Some(id.clone()))?;
        if !valid_candidate(&r, role, &id)
            || tx
                .prepare_cached("SELECT 1 FROM agent_sessions WHERE id=?1 OR claude=?2")?
                .exists(params![r.id.as_str(), r.claude])?
        {
            return Err(conflict("a fresh queued review is required"));
        }
        let mut marks = Executed::default();
        if linked.is_none() {
            proposals::review_workstream(&tx, &id, &e, r.started_at.as_jiff(), &mut marks)?;
            if !links_match(&tx, &e, Some(&id))? {
                return Err(corrupt().into());
            }
        }
        let saved = save(&tx, &r, r.started_at)?;
        let job = job(&tx, e, sessions::read(&tx, &r.id)?.ok_or_else(corrupt)?)?;
        tx.execute(
            "INSERT INTO review_sessions(generation,session_id,binding,settings,phase)
 VALUES(?1,?2,?3,?4,'preparing')",
            params![seq, r.id.as_str(), encode(&job.claim)?, encode(role)?],
        )?;
        tx.execute("UPDATE review_intake SET claimed=1 WHERE seq=?1", [seq])?;
        tx.commit()?;
        Ok(ReviewClaimed::New(Box::new(job), saved, marks))
    }
}

// Every transition, including cleanup after a registration has gone, must
// address the original immutable receipt. No lookup by MR or session alone.
const PENDING: &str = "SELECT session_id,binding,phase,owner,receipt,run FROM review_sessions
 WHERE phase IN ('preparing','creating','queued','started','cleanup') AND session_id>?1
 ORDER BY session_id LIMIT ?2";
const RESERVED: &str = "SELECT 1 FROM agent_ledger WHERE run_id=?1 AND session=?2
 AND role='reviewer' AND most IS ?3 AND charged_at IS NULL";

fn live(conn: &Connection, c: &ReviewClaim, phase: &str) -> Result<Option<ReviewJob>, AgentsError> {
    let seq = sequence(&c.key)?;
    let Some(role) = settings::reviewer(conn)? else {
        return Ok(None);
    };
    if !conn
        .prepare_cached(
            "SELECT 1 FROM review_sessions j JOIN review_intake i ON i.seq=j.generation
 WHERE j.generation=?1 AND j.binding=?2 AND j.settings=?3 AND j.phase=?4 AND i.claimed=1",
        )?
        .exists(params![seq, encode(c)?, encode(&role)?, phase])?
    {
        return Ok(None);
    }
    let Some(e) = acquire::ready(conn, ReviewId(seq))? else {
        return Ok(None);
    };
    let Some(ws) = c.workstream.as_ref() else {
        return Ok(None);
    };
    if !links_match(conn, &e, Some(ws))? {
        return Ok(None);
    }
    let record = sessions::read(conn, &c.session)?.ok_or_else(corrupt)?;
    if phase == "started" {
        if record.record.model != role.model
            || record.record.running_since.is_none()
            || !matches!(record.record.state, SessionState::Working { doing: None })
        {
            return Ok(None);
        }
    } else if !valid_candidate(&record.record, &role, ws) {
        return Ok(None);
    }
    let job = job(conn, e, record)?;
    Ok((&job.claim == c).then_some(job))
}

impl Store {
    /// Each checkout step is permitted once. A lost answer leaves recovery
    /// the original owner or the verified receipt, never a second copy permit.
    pub fn prepare_review(
        &mut self,
        c: &ReviewClaim,
        snapshot: &ReviewSnapshot,
    ) -> Result<bool, AgentsError> {
        let (before, bytes, sql) = match snapshot {
            ReviewSnapshot::Creating(bytes) => (
                "preparing",
                bytes,
                "UPDATE review_sessions SET phase='creating',owner=?2 WHERE session_id=?1",
            ),
            ReviewSnapshot::Prepared(bytes) => (
                "creating",
                bytes,
                "UPDATE review_sessions SET phase='queued',receipt=?2 WHERE session_id=?1",
            ),
        };
        if !(1..=16384).contains(&bytes.len()) {
            return Err(invalid("checkout", "invalid review receipt size"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if live(&tx, c, before)?.is_none() {
            return Ok(false);
        }
        tx.execute(sql, params![c.session.as_str(), bytes])?;
        tx.commit()?;
        Ok(true)
    }

    /// Current evidence and the live private mapping, only before launch.
    pub fn fresh_review(&self, c: &ReviewClaim) -> Result<Option<ReviewJob>, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let result = live(&tx, c, "queued")?;
        tx.commit()?;
        Ok(result)
    }

    /// The caller holds the exclusive checkout lease. Only this commit
    /// returns authority to launch, even for two perfectly identical calls.
    pub fn begin_review(
        &mut self,
        c: &ReviewClaim,
        run: &str,
        r: &SessionRecord,
        role: &RoleSettings,
    ) -> Result<Option<Saved>, AgentsError> {
        let Some((session, ledger)) = run.split_once('/') else {
            return Ok(None);
        };
        let Some(at) = r.running_since else {
            return Ok(None);
        };
        if session != c.session.as_str()
            || ledger.is_empty()
            || run.len() > 128
            || r.id != c.session
            || r.model != role.model
            || !matches!(r.state, SessionState::Working { doing: None })
            || r.ran_ms != 0
            || r.ended_at.is_some()
            || r.cost_micros.is_some()
        {
            return Ok(None);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if settings::reviewer(&tx)?.as_ref() != Some(role)
            || live(&tx, c, "queued")?.is_none()
            || !tx.prepare_cached(RESERVED)?.exists(params![
                ledger,
                c.claude,
                role.per_run_micros
                    .map(|n| super::super::u64_col(n, "most"))
                    .transpose()?
            ])?
        {
            return Ok(None);
        }
        let seq = known_session(&tx, &c.session)?;
        tx.execute(
            "INSERT INTO agent_runs(session_seq,n,run_id,started_at) VALUES(?1,1,?2,?3)",
            params![seq, run, ns(at)?],
        )?;
        tx.execute(
            "UPDATE review_sessions SET phase='started',run=?2,ledger=?3 WHERE session_id=?1",
            params![session, run, ledger],
        )?;
        let saved = save(&tx, r, at)?;
        tx.commit()?;
        Ok(Some(saved))
    }

    /// Non-success only. An uncertain launch retains ownership permanently.
    /// A successor cannot receive this run's completion or checkout.
    pub fn close_review(
        &mut self,
        c: &ReviewClaim,
        run: Option<&str>,
        r: &SessionRecord,
        end: ReviewEnd,
    ) -> Result<ReviewClosed, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (phase, owner): (String, bool) = tx
            .prepare_cached(END)?
            .query_row(params![sequence(&c.key)?, encode(c)?, run], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?
            .ok_or_else(|| conflict("different review or run"))?;
        if matches!(phase.as_str(), "closed" | "cleanup" | "uncertain") {
            return Ok(ReviewClosed {
                saved: None,
                cleanup: phase == "cleanup",
            });
        }
        let (state, outcome) = match end {
            ReviewEnd::Failed => (
                SessionState::Failed {
                    why: Failure::Error {
                        text: "Could not complete this review.".into(),
                    },
                    retry: false,
                },
                RunOutcome::Failed,
            ),
            ReviewEnd::Stopped => (SessionState::Stopped, RunOutcome::Stopped),
            ReviewEnd::Interrupted | ReviewEnd::Uncertain => (
                SessionState::Failed {
                    why: Failure::Interrupted,
                    retry: false,
                },
                RunOutcome::Interrupted,
            ),
        };
        let at = r.ended_at.ok_or_else(|| conflict("review has no end"))?;
        if r.id != c.session
            || r.state != state
            || r.running_since.is_some()
            || (run.is_some() && end == ReviewEnd::Interrupted)
            || (run.is_none() && end == ReviewEnd::Uncertain)
            || sessions::read(&tx, &c.session)?
                .ok_or_else(corrupt)?
                .record
                .model
                != r.model
        {
            return Err(conflict("invalid review end"));
        }
        if run.is_some() {
            runs::end_in(&tx, known_session(&tx, &c.session)?, outcome, at, None)?;
        }
        let saved = save(&tx, r, at)?;
        let phase = if end == ReviewEnd::Uncertain {
            "uncertain"
        } else if owner {
            "cleanup"
        } else {
            "closed"
        };
        tx.execute(
            "UPDATE review_sessions SET phase=?2 WHERE session_id=?1",
            params![c.session.as_str(), phase],
        )?;
        tx.commit()?;
        Ok(ReviewClosed {
            saved: Some(saved),
            cleanup: phase == "cleanup",
        })
    }

    /// Exclusive keyset. The host freezes this scan before accepting starts.
    /// Returns at most eight jobs, including cleanup after a terminal failure.
    pub fn pending_reviews(
        &self,
        after: Option<&SessionId>,
        limit: usize,
    ) -> Result<Vec<ReviewPending>, AgentsError> {
        let mut stmt = self.conn.prepare_cached(PENDING)?;
        let mut rows = stmt.query(params![
            after.map_or("", SessionId::as_str),
            u32::try_from(limit).unwrap_or(u32::MAX).min(8)
        ])?;
        let mut page = Vec::new();
        while let Some(row) = rows.next()? {
            let claim: ReviewClaim =
                serde_json::from_str(&row.get::<_, String>(1)?).map_err(|_| corrupt())?;
            if claim.session.as_str() != row.get::<_, String>(0)? {
                return Err(corrupt().into());
            }
            let record = sessions::read(&self.conn, &claim.session)?.ok_or_else(corrupt)?;
            let phase = match row.get::<_, String>(2)?.as_str() {
                "preparing" => ReviewPhase::Preparing(None),
                "creating" => ReviewPhase::Preparing(Some(row.get(3)?)),
                "queued" => ReviewPhase::Queued(row.get(4)?),
                "started" => ReviewPhase::Started(row.get(5)?),
                "cleanup" => ReviewPhase::Cleanup(match row.get(4)? {
                    Some(bytes) => ReviewSnapshot::Prepared(bytes),
                    None => ReviewSnapshot::Creating(row.get(3)?),
                }),
                _ => return Err(corrupt().into()),
            };
            page.push(ReviewPending {
                claim,
                record,
                phase,
            });
        }
        Ok(page)
    }

    /// Acknowledge only after verified deletion or confirmed absence.
    pub fn review_cleaned(&mut self, c: &ReviewClaim) -> Result<(), AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE review_sessions SET phase='closed',owner=NULL,receipt=NULL
 WHERE generation=?1 AND binding=?2 AND phase IN ('cleanup','closed')",
            params![sequence(&c.key)?, encode(c)?],
        )? != 1
        {
            return Err(conflict("no matching review cleanup"));
        }
        tx.commit()?;
        Ok(())
    }
}

#[test]
fn recovery_and_admission_use_only_their_index_ranges() {
    let store = Store::open_in_memory().unwrap();
    for (query, name) in [
        (PENDING, "review_recovery"),
        (LINKS, "workstream_events_by_event"),
        (MAPPING, "review_projects"),
        (BINDING, "PRIMARY KEY"),
        (OWNED, "review_sessions"),
        (RESERVED, "agent_ledger"),
    ] {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
            .unwrap();
        let args = vec![0; stmt.parameter_count()];
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            rows.iter()
                .all(|s| !s.contains("SCAN") && !s.contains("TEMP B-TREE"))
                && rows.iter().any(|s| s.contains(name)),
            "{query} {rows:?}"
        );
    }
}
