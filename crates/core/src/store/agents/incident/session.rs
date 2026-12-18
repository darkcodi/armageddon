//! One permanent owner for an observed generation. No generic agent tools,
//! turn or process. Recovery uses the original receipt even after removal.
mod close;
pub(in crate::store) mod finish;
pub(in crate::store::agents) mod permission;
pub(in crate::store) mod request;
pub use close::{IncidentClosed, IncidentEnd, IncidentPending};

use super::{IncidentEvidence, IncidentKey, corrupt, evidence};
use crate::store::{
    AgentsError, MayPropose, Saved, SessionRecord, Store, StoreError,
    agents::{conflict, known_session, ns, sessions},
};
use armageddon_proto::{
    EventId, EventKind, RequestId, ScopeId, Timestamp,
    events::Severity,
    local_api::{
        IncidentMappingId, WorkstreamId,
        agents::{Held, SessionState, settings::RoleSettings},
        ids::SessionId,
        proposals::AgentRole,
    },
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Number;
use sha2::{Digest, Sha256};
use std::num::NonZeroU64;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentObservation {
    pub event: EventId,
    pub revision: u32,
    pub revised_at: Timestamp,
    pub kind: EventKind,
    pub at: Timestamp,
    pub severity: Option<Severity>,
    pub value: Option<Number>,
    pub threshold: Option<Number>,
    pub reported: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentClaim {
    pub key: IncidentKey,
    pub session: SessionId,
    pub claude: String,
    pub role: RoleSettings,
    pub at: Timestamp,
    pub workstream: WorkstreamId,
    pub registration: [u8; 16],
    pub scope: ScopeId,
    pub alert: IncidentObservation,
    pub settings_revision: u32,
    pub mapping_id: Option<IncidentMappingId>,
    pub mapping_revision: Option<NonZeroU64>,
}

pub enum IncidentClaimed {
    Existing(SessionId),
    New(Box<IncidentClaim>, Box<Saved>),
}

#[derive(Clone, PartialEq, Eq)]
pub struct IncidentPlan {
    pub request: RequestId,
    pub deadline: Timestamp,
}
pub struct IncidentStarted {
    pub evidence: IncidentEvidence,
    pub saved: Saved,
}

const MAX_RECORD: usize = 64 * 1024;
const BINDING: &str = "SELECT binding FROM incident_sessions WHERE generation=?1";
const READY: &str = "SELECT 1 FROM incident_intake WHERE seq=?1 AND bridge_id=?2
 AND subject=?3 AND stage='ready' AND owner_digest IS NULL";
const QUEUED: &str = "SELECT 1 FROM incident_sessions WHERE session_id=?1 AND binding=?2
 AND run IS NULL AND terminal IS NULL";
const USED: &str = "SELECT 1 FROM requests WHERE request_id=?1
 UNION ALL SELECT 1 FROM incident_sessions WHERE request=?1";
const BEGIN: &str = "UPDATE incident_sessions SET run=?2,ledger=?3,as_of=?4,
 request=?5,deadline=?6,search_key=?7,window_from=?8,window_to=?9,writer=?10 WHERE session_id=?1";
const LIVE: &str = "SELECT 1 FROM incident_sessions i JOIN agent_runs r ON r.run_id=i.run
 JOIN agent_sessions s ON s.id=i.session_id AND s.seq=r.session_seq
 JOIN agent_ledger l ON l.run_id=i.ledger AND l.session=s.claude
 WHERE i.session_id=?1 AND i.terminal IS NULL AND r.ended_at IS NULL AND r.n=1
 AND i.run=(s.id||'/'||i.ledger) AND s.running_since=r.started_at
 AND l.role='investigator' AND l.most=0";
const RESERVED: &str =
    "SELECT 1 FROM agent_ledger WHERE run_id=?1 AND session=?2 AND role='investigator'
 AND most=0 AND charged_at IS NULL AND at BETWEEN ?3 AND ?4
 AND NOT EXISTS (SELECT 1 FROM agent_ledger WHERE session=?2 AND run_id<>?1)";

pub(in crate::store) fn bound(conn: &Connection, id: &SessionId) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM incident_sessions WHERE session_id=?1")?
        .exists([id.as_str()])?)
}
pub(in crate::store) fn ordinary(conn: &Connection, seq: i64) -> Result<(), AgentsError> {
    let sql = "SELECT 1 FROM agent_sessions s JOIN incident_sessions i ON i.session_id=s.id
             WHERE s.seq=?1";
    if conn.prepare_cached(sql)?.exists([seq])? {
        return Err(conflict("reserved incident session"));
    }
    Ok(())
}

fn encode(c: &IncidentClaim) -> Result<String, StoreError> {
    serde_json::to_string(c).map_err(|_| corrupt())
}
// The host record deliberately omits the key and observation. The original
// intake stamp authenticates the entire claim independently of that record
// and remains available after the alert or its registration disappears.
const OWNER: &str = "SELECT 1 FROM incident_intake i JOIN incident_sessions s ON s.generation=i.seq
 WHERE i.seq=?1 AND i.owner_digest=?2 AND s.session_id=?3 AND i.bridge_id=?4 AND i.subject=?5
 AND i.registration=?6 AND i.scope=?7 AND i.event_id=?8 AND i.revision=?9
 AND i.occurred_at=?10 AND i.settings_revision=?11 AND i.mapping IS ?12
 AND i.generation IS ?13 AND i.workstream=?14";

fn owner(conn: &Connection, c: &IncidentClaim) -> Result<bool, StoreError> {
    let hash: [u8; 32] = Sha256::digest(encode(c)?).into();
    let seq = i64::try_from(c.key.generation).map_err(|_| corrupt())?;
    let generation = c
        .mapping_revision
        .map(|n| i64::try_from(n.get()))
        .transpose()
        .map_err(|_| corrupt())?;
    Ok(conn.prepare_cached(OWNER)?.exists(params![
        seq,
        hash,
        c.session.as_str(),
        c.key.bridge.as_str(),
        c.key.subject.as_str(),
        c.registration,
        c.scope.as_str(),
        c.alert.event.as_str(),
        c.alert.revision,
        ns(c.alert.at)?,
        c.settings_revision,
        c.mapping_id.as_ref().map(IncidentMappingId::as_str),
        generation,
        c.workstream.as_str()
    ])?)
}
fn decode(conn: &Connection, raw: &str) -> Result<IncidentClaim, StoreError> {
    let c = serde_json::from_str(raw).map_err(|_| corrupt())?;
    if !owner(conn, &c)? {
        return Err(corrupt());
    }
    Ok(c)
}

fn uuid(s: &str, version: u8) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            14 => c == version,
            19 => matches!(c, b'8' | b'9' | b'a' | b'b'),
            _ => c.is_ascii_hexdigit() && !c.is_ascii_uppercase(),
        })
}
fn observation(
    e: &IncidentEvidence,
    reported: Option<String>,
) -> Result<IncidentObservation, StoreError> {
    let t = &e.trigger;
    let event = &t.event;
    let fields = event.fields.operations().map_err(|_| corrupt())?;
    Ok(IncidentObservation {
        event: event.id.clone(),
        revision: t.revision,
        revised_at: t.revised_at,
        kind: event.kind.clone(),
        at: event.occurred_at,
        severity: fields.severity,
        value: fields.value,
        threshold: fields.threshold,
        reported,
    })
}
fn matches_role(e: &IncidentEvidence, role: &RoleSettings) -> bool {
    e.settings
        .roles
        .iter()
        .filter(|r| r.role == AgentRole::Investigator)
        .eq([role])
}
fn original(e: &IncidentEvidence, reported: Option<&str>) -> bool {
    reported.is_none_or(|s| {
        s.len() <= 4096
            && e.trigger
                .event
                .text
                .as_ref()
                .is_some_and(|text| text.as_str() == s)
            && crate::token::mask_all(s) == s
    })
}
fn current(
    conn: &Connection,
    c: &IncidentClaim,
    now: Timestamp,
) -> Result<Option<IncidentEvidence>, StoreError> {
    let Some(e) = evidence::read(conn, &c.key, now)? else {
        return Ok(None);
    };
    Ok((now >= c.at
        && e.settings.revision == c.settings_revision
        && matches_role(&e, &c.role)
        && e.registration == c.registration
        && e.scope == c.scope
        && e.workstream == c.workstream
        && e.mapping.as_ref().map(|m| &m.id) == c.mapping_id.as_ref()
        && e.mapping.as_ref().map(|m| m.revision) == c.mapping_revision
        && original(&e, c.alert.reported.as_deref())
        && observation(&e, c.alert.reported.clone())? == c.alert)
        .then_some(e))
}
fn fixed(r: &SessionRecord, c: &IncidentClaim) -> bool {
    r.id == c.session
        && r.claude == c.claude
        && r.started_at == c.at
        && r.role == AgentRole::Investigator
        && r.model == c.role.model
        && r.thread.is_none()
        && r.cwd == "incident"
        && r.workstream.as_ref() == Some(&c.workstream)
        && r.proposes == MayPropose::Any
        && r.host.len() <= MAX_RECORD
}
fn initial(r: &SessionRecord, c: &IncidentClaim) -> bool {
    fixed(r, c) && r.ran_ms == 0 && r.ended_at.is_none() && r.cost_micros.is_none()
}

impl Store {
    /// The daemon maps the immutable private receipt to its typed claim.
    pub fn incident_claim(&self, session: &SessionId) -> Result<Option<IncidentClaim>, StoreError> {
        let raw: Option<String> = self
            .conn
            .prepare_cached("SELECT binding FROM incident_sessions WHERE session_id=?1")?
            .query_row([session.as_str()], |r| r.get(0))
            .optional()?;
        raw.as_deref()
            .map(|raw| decode(&self.conn, raw))
            .transpose()
    }

    /// The pure factory checks the host's masked observation and returns the
    /// queued record and the optional whole, safe source statement.
    pub fn claim_incident(
        &mut self,
        key: &IncidentKey,
        role: &RoleSettings,
        now: Timestamp,
        make: impl FnOnce(&IncidentEvidence) -> Result<(SessionRecord, Option<String>), AgentsError>,
    ) -> Result<IncidentClaimed, AgentsError> {
        let seq =
            i64::try_from(key.generation).map_err(|_| conflict("invalid incident generation"))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .prepare_cached(BINDING)?
            .query_row([seq], |r| r.get(0))
            .optional()?;
        if let Some(raw) = raw {
            let old = decode(&tx, &raw)?;
            if &old.key != key {
                return Err(conflict("different incident target"));
            }
            return Ok(IncidentClaimed::Existing(old.session));
        }
        if !self.incident_intake_enabled
            || !tx.prepare_cached(READY)?.exists(params![
                seq,
                key.bridge.as_str(),
                key.subject.as_str()
            ])?
        {
            return Err(conflict("incident is not ready"));
        }
        let Some(e) = evidence::read(&tx, key, now)? else {
            tx.execute(
                "UPDATE incident_intake SET stage='stale' WHERE seq=?1",
                [seq],
            )?;
            tx.commit()?;
            return Err(conflict("incident evidence changed"));
        };
        if !matches_role(&e, role) {
            return Err(conflict("investigator settings changed"));
        }
        let (r, reported) = make(&e)?;
        if !original(&e, reported.as_deref()) {
            return Err(conflict("invalid incident statement"));
        }
        let c = IncidentClaim {
            key: key.clone(),
            session: r.id.clone(),
            claude: r.claude.clone(),
            role: role.clone(),
            at: r.started_at,
            workstream: e.workstream.clone(),
            registration: e.registration,
            scope: e.scope.clone(),
            alert: observation(&e, reported)?,
            settings_revision: e.settings.revision,
            mapping_id: e.mapping.as_ref().map(|m| m.id.clone()),
            mapping_revision: e.mapping.as_ref().map(|m| m.revision),
        };
        if !initial(&r, &c)
            || !uuid(&c.claude, b'4')
            || c.at > now
            || c.at < c.alert.at
            || c.at < c.alert.revised_at
            || r.running_since.is_some()
            || r.state
                != (SessionState::Queued {
                    why: Held::AtOnce,
                    since: c.at,
                })
            || tx
                .prepare_cached("SELECT 1 FROM agent_sessions WHERE id=?1 OR claude=?2")?
                .exists(params![r.id.as_str(), r.claude])?
            || tx
                .prepare_cached("SELECT 1 FROM agent_ledger WHERE session=?1")?
                .exists([&c.claude])?
        {
            return Err(conflict("a fresh queued investigation is required"));
        }
        let mut saved = sessions::save_in(&tx, &r, now)?;
        tx.execute(
            "INSERT INTO incident_sessions(generation,session_id,binding) VALUES(?1,?2,?3)",
            params![seq, c.session.as_str(), encode(&c)?],
        )?;
        let hash: [u8; 32] = Sha256::digest(encode(&c)?).into();
        tx.execute(
            "UPDATE incident_intake SET owner_digest=?2 WHERE seq=?1",
            params![seq, hash],
        )?;
        saved.brief.automatic_incident = true;
        saved.brief.fit();
        tx.commit()?;
        Ok(IncidentClaimed::New(
            Box::new(c),
            Box::new(Saved {
                brief: saved.brief,
                asks: Default::default(),
                pins: saved.pins,
            }),
        ))
    }

    /// No request is issued here. The one future read identity and its
    /// deadline are frozen together with the run and its exact grant.
    pub fn begin_incident(
        &mut self,
        c: &IncidentClaim,
        run: &str,
        r: &SessionRecord,
        now: Timestamp,
        plan: Option<&IncidentPlan>,
    ) -> Result<Option<IncidentStarted>, AgentsError> {
        let Some((id, ledger)) = run.split_once('/') else {
            return Ok(None);
        };
        let Some(at) = r.running_since else {
            return Ok(None);
        };
        if !self.incident_intake_enabled
            || id != c.session.as_str()
            || !uuid(ledger, b'7')
            || !initial(r, c)
            || at < c.at
            || at > now
            || !matches!(r.state, SessionState::Working { doing: None })
        {
            return Ok(None);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx.prepare_cached(QUEUED)?.exists(params![id, encode(c)?])?
            || !tx.prepare_cached(RESERVED)?.exists(params![
                ledger,
                c.claude,
                ns(c.at)?,
                ns(at)?
            ])?
        {
            return Ok(None);
        }
        if !owner(&tx, c)? {
            return Err(corrupt().into());
        }
        let Some(e) = current(&tx, c, now)? else {
            return Ok(None);
        };
        let key = match (&e.mapping, plan) {
            (None, None) => None,
            (Some(m), Some(p))
                if p.deadline > now
                    && !tx.prepare_cached(USED)?.exists([p.request.as_str()])? =>
            {
                let Some(key) = permission::search_key(c, &e, m, p)? else {
                    return Ok(None);
                };
                Some(key)
            }
            _ => return Ok(None),
        };
        let seq = known_session(&tx, &c.session)?;
        tx.execute(
            "INSERT INTO agent_runs(session_seq,n,run_id,started_at) VALUES(?1,1,?2,?3)",
            params![seq, run, ns(at)?],
        )?;
        // An admission from a previous process can only be interrupted.
        let writer = match self.incident_writer {
            Some(w) => w,
            None => tx.query_row("SELECT randomblob(16)", [], |r| r.get(0))?,
        };
        tx.execute(
            BEGIN,
            params![
                id,
                run,
                ledger,
                ns(now)?,
                plan.map(|p| p.request.as_str()),
                plan.map(|p| ns(p.deadline)).transpose()?,
                key.as_ref().map(|k| &k.0),
                key.as_ref().map(|k| ns(k.1.from())).transpose()?,
                key.as_ref().map(|k| ns(k.1.to())).transpose()?,
                writer
            ],
        )?;
        let mut saved = sessions::save_in(&tx, r, at)?;
        saved.brief.fit();
        tx.commit()?;
        self.incident_writer = Some(writer);
        Ok(Some(IncidentStarted {
            evidence: e,
            saved: Saved {
                brief: saved.brief,
                asks: Default::default(),
                pins: saved.pins,
            },
        }))
    }
}
