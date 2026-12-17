//! After a restart. One process adopts the open runs' writer, and each begun run's frozen
//! plan is read back so it can carry on where it was. Nothing here reserves or sends.
use super::*;

/// A begun run as the restart found it.
pub struct IncidentResume {
    pub claim: IncidentClaim,
    pub run: String,
    /// When the run began: its permission's asked_at.
    pub as_of: Timestamp,
    /// The watched source and settings now, or none once they no longer allow the run.
    pub evidence: Option<IncidentEvidence>,
    pub plan: Option<IncidentResumePlan>,
}

/// The one read frozen at begin, and how far it got.
pub struct IncidentResumePlan {
    pub request: RequestId,
    pub deadline: Timestamp,
    pub window: Window,
    pub key: String,
    /// Its permission, in whatever state it is.
    pub ask: Option<AskRow>,
    /// The read was reserved.
    pub reserved: bool,
}

const WRITERS: &str = "SELECT DISTINCT writer FROM incident_sessions
 WHERE terminal IS NULL AND run IS NOT NULL LIMIT 2";
const RESUME: &str =
    "SELECT i.binding,i.run,i.as_of,i.request,i.deadline,i.window_from,i.window_to,
 i.search_key,i.ask FROM incident_sessions i JOIN agent_ledger l ON l.run_id=i.ledger
 WHERE i.session_id=?1 AND i.terminal IS NULL AND i.run IS NOT NULL AND i.writer=?2
 AND l.charged_at IS NULL";
const RESERVED: &str = "SELECT d.started,d.request FROM incident_reads d
 JOIN requests q ON q.request_id=d.request
 WHERE d.session_id=?1 AND d.state='pending' AND q.state IN ('created','sent') AND q.deadline>?2";

impl Store {
    /// After a restart, before this process begins any run of its own: become the writer of
    /// the runs a stopped daemon left open, so they can resume. Only when they all share one
    /// writer; with none, two or more, or a writer of this process's own already, nothing is
    /// adopted and they can only be interrupted. Adopting again changes nothing.
    ///
    /// Sound only because the data folder's lock keeps the previous process dead before this
    /// one opens the store: one live process still writes each run, as V41 requires.
    pub fn adopt_incident_writer(&mut self) -> Result<bool, StoreError> {
        let writers = self
            .conn
            .prepare_cached(WRITERS)?
            .query_map([], |r| r.get::<_, Option<[u8; 16]>>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let [Some(only)] = writers[..] else {
            return Ok(false);
        };
        Ok(match self.incident_writer {
            None => {
                self.incident_writer = Some(only);
                true
            }
            Some(w) => w == only,
        })
    }

    /// A begun run of this process's writer as the restart left it: none for any other, or
    /// once its ledger run is charged.
    pub fn incident_resume(
        &self,
        session: &SessionId,
        now: Timestamp,
    ) -> Result<Option<IncidentResume>, AgentsError> {
        let Some(writer) = self.incident_writer else {
            return Ok(None);
        };
        let tx = self.conn.unchecked_transaction()?;
        let row = tx
            .prepare_cached(RESUME)?
            .query_row(params![session.as_str(), writer], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })
            .optional()?;
        let Some((binding, run, as_of, request, deadline, from, to, key, asked)) = row else {
            return Ok(None);
        };
        let c = decode(&tx, &binding)?;
        let saved = sessions::read(&tx, session)?.ok_or_else(corrupt)?.record;
        if c.session != *session
            || !initial(&saved, &c)
            || !tx.prepare_cached(LIVE)?.exists([session.as_str()])?
        {
            return Err(corrupt().into());
        }
        let plan = match (request, deadline, from, to, key) {
            (None, None, None, None, None) => None,
            (Some(request), Some(deadline), Some(from), Some(to), Some(key)) => {
                let ask = close::ask(&tx, &c)?;
                if ask.as_ref().map(|a| a.id.as_str()) != asked.as_deref() {
                    return Err(corrupt().into());
                }
                Some(IncidentResumePlan {
                    request: RequestId::try_from(request).map_err(|_| corrupt())?,
                    deadline: from_ns(deadline),
                    window: Window::new(from_ns(from), from_ns(to)).map_err(|_| corrupt())?,
                    key,
                    ask,
                    reserved: tx
                        .prepare_cached("SELECT 1 FROM incident_reads WHERE session_id=?1")?
                        .exists([session.as_str()])?,
                })
            }
            _ => return Err(corrupt().into()),
        };
        Ok(Some(IncidentResume {
            evidence: current(&tx, &c, now)?,
            claim: c,
            run,
            as_of: from_ns(as_of),
            plan,
        }))
    }

    /// The grant of the read this writer reserved before the restart, for `authorize` to
    /// rebuild its dispatch with: only while it is still pending and before its deadline.
    /// Read only.
    pub fn incident_reserved<T>(
        &self,
        claim: &IncidentClaim,
        run: &str,
        ask: Option<&AskId>,
        key: &str,
        now: Timestamp,
        authorize: impl FnOnce(IncidentGrant) -> Option<T>,
    ) -> Result<Option<T>, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        if !tx
            .prepare_cached("SELECT 1 FROM incident_sessions WHERE session_id=?1 AND writer=?2")?
            .exists(params![claim.session.as_str(), self.incident_writer])?
        {
            return Ok(None);
        }
        let Some((started, request)) = tx
            .prepare_cached(RESERVED)?
            .query_row(params![claim.session.as_str(), ns(now)?], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        else {
            return Ok(None);
        };
        let Some(g) = grant(&tx, &claim.session, from_ns(started), now)? else {
            return Ok(None);
        };
        let consent = match &g.consent {
            IncidentConsent::Preallowed => None,
            IncidentConsent::You(a) => Some(&a.id),
        };
        if g.claim != *claim
            || g.run != run
            || ask != consent
            || key != g.key
            || g.call.request_id.as_str() != request
            || now >= g.call.deadline
            || !matches_queue(&tx, &g)?
        {
            return Ok(None);
        }
        Ok(authorize(g))
    }

    /// How far the reserved read's delivery got: its attempts so far, and whether the
    /// bridge took it. None once it is no longer pending.
    pub fn incident_delivery(
        &self,
        session: &SessionId,
        request: &RequestId,
    ) -> Result<Option<(u32, bool)>, StoreError> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT d.attempts,q.state='sent' FROM incident_reads d
                 JOIN requests q ON q.request_id=d.request
                 WHERE d.session_id=?1 AND d.request=?2 AND d.state='pending'
                 AND q.state IN ('created','sent')",
            )?
            .query_row(params![session.as_str(), request.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }
}
