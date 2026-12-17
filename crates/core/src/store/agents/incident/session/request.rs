//! Private one-shot Investigator grant. The only path to POST takes the
//! original dispatch through a fresh check after obtaining capacity.
pub(in crate::store) mod receipt;
pub(in crate::store) mod resume;
use super::*;
use crate::store::{NewRequest, requests, time::from_ns};
use armageddon_proto::{
    RequestCall, RequestOutcome, ScanStatus, Window,
    local_api::{
        agents::asks::{Answer, AskRow, AskState, PermissionChoice},
        events::FoundEvent,
        ids::AskId,
    },
};

pub enum IncidentConsent {
    Preallowed,
    You(Box<AskRow>),
}

/// Snapshot at `now`. `started_at` stays fixed at reservation, including
/// across delivery attempts. The key is also the exact human permission key.
pub struct IncidentGrant {
    pub claim: IncidentClaim,
    pub run: String,
    pub evidence: IncidentEvidence,
    pub consent: IncidentConsent,
    pub call: RequestCall,
    pub key: String,
    pub window: Window,
    pub started_at: Timestamp,
    pub now: Timestamp,
}

pub enum IncidentResolution {
    Pending,
    Ready(Box<IncidentReceipt>),
    Stale,
    Expired,
    Failed,
}

pub struct IncidentReceipt {
    pub grant: IncidentGrant,
    pub received_at: Timestamp,
    pub outcome: RequestOutcome,
    pub hits: Vec<FoundEvent>,
}

const PLAN: &str =
    "SELECT i.binding,i.run,i.as_of,i.request,i.deadline,i.window_from,i.window_to,i.ask,i.search_key
 FROM incident_sessions i JOIN agent_ledger l ON l.run_id=i.ledger
 WHERE i.session_id=?1 AND i.request IS NOT NULL AND i.terminal IS NULL AND (l.charged_at IS NOT NULL)=?2";

fn covered(e: &IncidentEvidence, window: Window) -> bool {
    let mut next = window.from();
    for span in &e.coverage.timeline {
        if span.to <= next {
            continue;
        }
        if span.from > next || span.status == ScanStatus::Failed {
            return false;
        }
        next = span.to;
        if next >= window.to() {
            return true;
        }
    }
    false
}

// The receipt uses the time of the first settlement. Checking a receipt
// later is never a reason to move the deadline or to sample a new window.
fn grant(
    conn: &Connection,
    session: &SessionId,
    started: Timestamp,
    now: Timestamp,
) -> Result<Option<IncidentGrant>, AgentsError> {
    checked_grant(conn, session, started, now, false)
}

fn checked_grant(
    conn: &Connection,
    session: &SessionId,
    started: Timestamp,
    now: Timestamp,
    charged: bool,
) -> Result<Option<IncidentGrant>, AgentsError> {
    let mut stmt = conn.prepare_cached(PLAN)?;
    let mut rows = stmt.query(params![session.as_str(), charged])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let at = from_ns(row.get(2)?);
    let deadline = from_ns(row.get(4)?);
    if started < at
        || started >= deadline
        || now < started
        || !conn.prepare_cached(LIVE)?.exists([session.as_str()])?
    {
        return Ok(None);
    }
    let c = decode(conn, &row.get::<_, String>(0)?)?;
    let saved = sessions::read(conn, session)?.ok_or_else(corrupt)?.record;
    if c.session != *session
        || !initial(&saved, &c)
        || !matches!(saved.state, SessionState::Working { doing: None })
    {
        return Ok(None);
    }
    let Some(e) = current(conn, &c, now)? else {
        return Ok(None);
    };
    let Some(m) = e.mapping.as_ref() else {
        return Ok(None);
    };
    let p = IncidentPlan {
        request: RequestId::try_from(row.get::<_, String>(3)?).map_err(|_| corrupt())?,
        deadline,
    };
    let window = Window::new(from_ns(row.get(5)?), from_ns(row.get(6)?)).map_err(|_| corrupt())?;
    let (key, call) = permission::frozen(&c, &e, m, &p, window)?;
    if !covered(&e, window)
        || window.to() > at
        || !window.contains(c.alert.at)
        || key != row.get::<_, String>(8)?
    {
        return Ok(None);
    }
    let asked: Option<String> = row.get(7)?;
    let consent = match (
        e.settings.investigator_ask.contains(&c.key.bridge),
        asked,
        close::ask(conn, &c)?,
    ) {
        (false, None, None) => IncidentConsent::Preallowed,
        (true, Some(id), Some(a))
            if a.id.as_str() == id
                && a.asked_at == at
                && !a.needs_you
                && a.session == *session
                && a.role == AgentRole::Investigator
                && a.workstream.as_ref().map(|w| &w.id) == Some(&c.workstream)
                && matches!(a.state,AskState::Answered{answer:Answer::Permission(PermissionChoice::AllowOnce),at:answered} if answered>=at && answered<=started)
                && permission::matches_prompt(&c, m, &a.what, window.from(), window.to())? =>
        {
            IncidentConsent::You(Box::new(a))
        }
        _ => return Ok(None),
    };
    Ok(Some(IncidentGrant {
        claim: c,
        run: row.get(1)?,
        evidence: e,
        consent,
        call,
        key,
        window,
        started_at: started,
        now,
    }))
}

const DELIVERY: &str =
    "SELECT d.started FROM incident_reads d JOIN requests q ON q.request_id=d.request
 JOIN incident_sessions i ON i.session_id=d.session_id
 WHERE d.session_id=?1 AND d.request=?2 AND i.writer=?3 AND d.state='pending'
 AND q.state='created' AND q.deadline>?4";

fn matches_queue(conn: &Connection, g: &IncidentGrant) -> Result<bool, StoreError> {
    let call = &g.call;
    let sql = "SELECT 1 FROM requests WHERE request_id=?1 AND bridge_id=?2 AND kind='search'
      AND params=?3 AND deadline=?4 AND created_at=?5 AND agent_session IS NULL AND agent_key IS NULL";
    Ok(conn.prepare_cached(sql)?.exists(params![
        call.request_id.as_str(),
        g.claim.key.bridge.as_str(),
        serde_json::to_string(&call.params).map_err(|_| corrupt())?,
        ns(call.deadline)?,
        ns(g.started_at)?
    ])?)
}

fn deliver(
    conn: &Connection,
    writer: Option<[u8; 16]>,
    session: &SessionId,
    request: &RequestId,
    now: Timestamp,
    current: impl FnOnce(&IncidentGrant) -> bool,
) -> Result<bool, AgentsError> {
    let Some(started) = conn
        .prepare_cached(DELIVERY)?
        .query_row(
            params![session.as_str(), request.as_str(), writer, ns(now)?],
            |r| r.get(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let Some(g) = grant(conn, session, from_ns(started), now)? else {
        return Ok(false);
    };
    Ok(g.call.request_id == *request && matches_queue(conn, &g)? && current(&g))
}

impl Store {
    /// The callback only authorizes. No transport until the commit returns.
    pub fn reserve_incident<T>(
        &mut self,
        claim: &IncidentClaim,
        run: &str,
        ask: Option<&AskId>,
        key: &str,
        now: Timestamp,
        authorize: impl FnOnce(&IncidentGrant) -> Option<T>,
    ) -> Result<Option<T>, AgentsError> {
        if !self.incident_intake_enabled {
            return Ok(None);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx
            .prepare_cached("SELECT 1 FROM incident_sessions WHERE session_id=?1 AND writer=?2")?
            .exists(params![claim.session.as_str(), self.incident_writer])?
        {
            return Ok(None);
        }
        let Some(g) = grant(&tx, &claim.session, now, now)? else {
            return Ok(None);
        };
        let consent_id = match &g.consent {
            IncidentConsent::Preallowed => None,
            IncidentConsent::You(a) => Some(&a.id),
        };
        if g.claim != *claim
            || g.run != run
            || ask != consent_id
            || key != g.key
            || now >= g.call.deadline
            || tx
                .prepare_cached("SELECT 1 FROM requests WHERE request_id=?1")?
                .exists([g.call.request_id.as_str()])?
        {
            return Ok(None);
        }
        let Some(dispatch) = authorize(&g) else {
            return Ok(None);
        };
        let req = NewRequest {
            id: g.call.request_id,
            bridge: claim.key.bridge.clone(),
            kind: g.call.kind,
            params: g.call.params,
            deadline: g.call.deadline,
        };
        requests::insert(&tx, &req, None, now.as_jiff())?;
        tx.execute(
            "INSERT INTO incident_reads(request,session_id,started) VALUES(?1,?2,?3)",
            params![req.id.as_str(), claim.session.as_str(), ns(now)?],
        )?;
        tx.commit()?;
        Ok(Some(dispatch))
    }

    /// Read-only revocation check. Polling never consumes a delivery.
    pub fn incident_request_current(
        &self,
        session: &SessionId,
        request: &RequestId,
        now: Timestamp,
        current: impl FnOnce(&IncidentGrant) -> bool,
    ) -> Result<bool, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        deliver(&tx, self.incident_writer, session, request, now, current)
    }

    /// Call exactly once immediately before each POST, including retries.
    /// SPEC §17.2 permits the first call and three retries of the same id.
    /// Ordinals are one-based. Never advance after a lost acknowledgement.
    pub fn attempt_incident_request(
        &mut self,
        session: &SessionId,
        request: &RequestId,
        ordinal: u32,
        now: Timestamp,
        current: impl FnOnce(&IncidentGrant) -> bool,
    ) -> Result<bool, AgentsError> {
        if !(1..=4).contains(&ordinal) {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !deliver(&tx, self.incident_writer, session, request, now, current)? {
            return Ok(false);
        }
        let allowed = tx.execute(
            "UPDATE incident_reads SET attempts=?2 WHERE request=?1 AND attempts=?2-1",
            params![request.as_str(), ordinal],
        )? == 1;
        tx.commit()?;
        Ok(allowed)
    }
}

const READ: &str =
    "SELECT d.state,d.started,d.received,d.outcome,q.deadline
 FROM incident_reads d JOIN requests q ON q.request_id=d.request WHERE d.request=?1 AND d.session_id=?2";
const HITS: &str = "SELECT body FROM incident_hits WHERE request=?1 ORDER BY event_id LIMIT 51";
fn hits(conn: &Connection, request: &RequestId) -> Result<Vec<FoundEvent>, StoreError> {
    let mut stmt = conn.prepare_cached(HITS)?;
    let mut rows = stmt.query([request.as_str()])?;
    let mut out = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let raw: String = row.get(0)?;
        bytes += raw.len();
        if bytes > crate::store::MAX_INTAKE_BYTES || out.len() >= 50 {
            return Err(corrupt());
        }
        out.push(serde_json::from_str(&raw).map_err(|_| corrupt())?);
    }
    Ok(out)
}

impl Store {
    /// Check for a first resolution without opening a second delivery path.
    pub fn incident_resolution(
        &self,
        session: &SessionId,
        request: &RequestId,
        now: Timestamp,
    ) -> Result<IncidentResolution, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        resolution(&tx, session, request, now, false)
    }
}

pub(super) fn resolution(
    tx: &Connection,
    session: &SessionId,
    request: &RequestId,
    now: Timestamp,
    charged: bool,
) -> Result<IncidentResolution, AgentsError> {
    use IncidentResolution::*;
    let mut stmt = tx.prepare_cached(READ)?;
    let mut rows = stmt.query(params![request.as_str(), session.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(Stale);
    };
    let state: String = row.get(0)?;
    match state.as_str() {
        "failed" => return Ok(Failed),
        "expired" => return Ok(Expired),
        "stale" => return Ok(Stale),
        "pending" if now >= from_ns(row.get(4)?) => return Ok(Expired),
        _ => {}
    }
    let Some(g) = checked_grant(tx, session, from_ns(row.get(1)?), now, charged)? else {
        return Ok(Stale);
    };
    if g.call.request_id != *request || !matches_queue(tx, &g)? {
        return Ok(Stale);
    }
    if state == "pending" {
        return Ok(Pending);
    }
    let received_at = from_ns(row.get(2)?);
    if now < received_at || received_at >= g.call.deadline {
        return Ok(Stale);
    }
    Ok(Ready(Box::new(IncidentReceipt {
        grant: g,
        received_at,
        outcome: serde_json::from_str(&row.get::<_, String>(3)?).map_err(|_| corrupt())?,
        hits: hits(tx, request)?,
    })))
}
