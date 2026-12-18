//! Recovery never depends on a still-live setting or alert. No pending
//! phase is permission to relaunch, even before admission.
use super::*;
use crate::store::{
    RunOutcome, StoredSession,
    agents::{asks, entries, runs},
};
use armageddon_proto::local_api::agents::{
    Failure,
    asks::{Answer, AskRow, AskState, PermissionChoice},
    transcript::{Entry, EntryWhat},
};
use armageddon_proto::local_api::pins::PinsChange;
use sha2::{Digest, Sha256};

pub struct IncidentPending {
    pub claim: IncidentClaim,
    pub record: StoredSession,
    pub run: Option<String>,
    pub waiting: Option<Box<AskRow>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IncidentEnd {
    Observed,
    Denied,
    Expired,
    Failed,
    Stopped,
    Interrupted,
}
pub struct IncidentClosed {
    pub saved: Option<Saved>,
    pub entries: Vec<Entry>,
    pub(super) activity: Vec<armageddon_proto::local_api::ActivityId>,
    pub pins: Vec<PinsChange>,
}

const PENDING: &str = "SELECT session_id,binding,run FROM incident_sessions
 WHERE terminal IS NULL AND session_id>?1 ORDER BY session_id LIMIT ?2";
const ASK: &str = "SELECT a.seq,a.id IS i.ask AND r.run_id=i.run AND a.rule IS NULL
 AND a.kind='permission' AND a.ask_key=i.search_key AND a.asked_at=i.as_of
 AND (a.answered_by IS NULL OR a.answered_by='you') FROM agent_asks a
 JOIN agent_sessions s ON s.seq=a.session_seq JOIN incident_sessions i ON i.session_id=s.id
 JOIN agent_runs r ON r.seq=a.run_seq AND r.session_seq=a.session_seq WHERE a.session_seq=?1 LIMIT 2";
const SETTLED: &str = "SELECT 1 FROM incident_sessions i JOIN agent_ledger l ON l.run_id=i.ledger
 WHERE i.session_id=?1 AND l.session=?2 AND l.role='investigator' AND l.most=0
 AND l.usd=0 AND l.session_total=0 AND l.estimated=0 AND l.failed=?3 AND l.charged_at>=l.at AND l.charged_at<=?4";

pub(super) fn ask(conn: &Connection, c: &IncidentClaim) -> Result<Option<AskRow>, AgentsError> {
    let seq = known_session(conn, &c.session)?;
    let mut stmt = conn.prepare_cached(ASK)?;
    let mut rows = stmt.query([seq])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let seq = row.get(0)?;
    if !row.get::<_, bool>(1)? || rows.next()?.is_some() {
        return Err(corrupt().into());
    }
    Ok(Some(asks::by_seq(conn, seq)?))
}

impl IncidentEnd {
    fn state(self) -> SessionState {
        let done = |s: &str| SessionState::Done {
            summary: Some(s.to_owned()),
        };
        match self {
            Self::Observed => done("Alert observed. No search configured."),
            Self::Denied => done("Search declined."),
            Self::Expired => done("Search permission expired."),
            Self::Failed => SessionState::Failed {
                why: Failure::Error {
                    text: "Could not complete this investigation.".into(),
                },
                retry: false,
            },
            Self::Stopped => SessionState::Stopped,
            Self::Interrupted => SessionState::Failed {
                why: Failure::Interrupted,
                retry: false,
            },
        }
    }
    fn outcome(self) -> RunOutcome {
        match self {
            Self::Failed => RunOutcome::Failed,
            Self::Stopped => RunOutcome::Stopped,
            Self::Interrupted => RunOutcome::Interrupted,
            _ => RunOutcome::Rested,
        }
    }
    fn proven(self, c: &IncidentClaim, ask: Option<&AskRow>) -> bool {
        match self {
            Self::Observed => c.mapping_id.is_none() && ask.is_none(),
            Self::Denied => matches!(
                ask.map(|a| &a.state),
                Some(AskState::Answered {
                    answer: Answer::Permission(
                        PermissionChoice::Deny | PermissionChoice::DenyAndExplain { .. }
                    ),
                    ..
                })
            ),
            Self::Expired => matches!(ask.map(|a| &a.state), Some(AskState::Expired { .. })),
            _ => false,
        }
    }
}

pub(super) fn valid_end(c: &IncidentClaim, r: &SessionRecord, end: IncidentEnd) -> bool {
    fixed(r, c)
        && r.state == end.state()
        && r.ended_at.is_some()
        && r.running_since.is_none()
        && r.cost_micros == Some(0)
}

impl Store {
    pub fn pending_incidents(
        &self,
        after: Option<&SessionId>,
        limit: usize,
    ) -> Result<Vec<IncidentPending>, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let mut out = Vec::new();
        {
            let mut stmt = tx.prepare_cached(PENDING)?;
            let mut rows = stmt.query(params![
                after.map_or("", SessionId::as_str),
                u32::try_from(limit).unwrap_or(u32::MAX).min(8)
            ])?;
            while let Some(row) = rows.next()? {
                let claim = decode(&tx, &row.get::<_, String>(1)?)?;
                let run: Option<String> = row.get(2)?;
                let mut record = sessions::read(&tx, &claim.session)?.ok_or_else(corrupt)?;
                let waiting = ask(&tx, &claim)?.filter(|a| a.needs_you).map(Box::new);
                let r = &record.record;
                let consistent = match (&r.state, &waiting, &run) {
                    (
                        SessionState::Queued {
                            why: Held::AtOnce,
                            since,
                        },
                        None,
                        None,
                    ) => *since == claim.at && r.running_since.is_none(),
                    (SessionState::Working { doing: None }, None, Some(_)) => {
                        r.running_since.is_some()
                    }
                    (SessionState::NeedsYou { ask }, Some(w), Some(_)) => {
                        r.running_since.is_some()
                            && **ask == armageddon_proto::local_api::agents::asks::AskBrief::of(w)
                    }
                    _ => false,
                };
                if !consistent
                    || !initial(r, &claim)
                    || claim.session.as_str() != row.get::<_, String>(0)?
                    || run.is_some() != tx.prepare_cached(LIVE)?.exists([claim.session.as_str()])?
                {
                    return Err(corrupt().into());
                }
                // The stored brief may abbreviate a long query. Restore the full
                // permission from the independently verified waiting row.
                if let (SessionState::NeedsYou { ask }, Some(w)) =
                    (&mut record.record.state, &waiting)
                {
                    ask.what.clone_from(&w.what);
                }
                out.push(IncidentPending {
                    claim,
                    record,
                    run,
                    waiting,
                });
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// Supply the canonical failed host record alongside a normal completion.
    /// Never commit a successful host record on a stale or unproven result.
    pub fn close_incident(
        &mut self,
        c: &IncidentClaim,
        run: Option<&str>,
        end: IncidentEnd,
        r: &SessionRecord,
        failed: Option<&SessionRecord>,
        now: Timestamp,
    ) -> Result<IncidentClosed, AgentsError> {
        let reject = || conflict("invalid incident completion");
        if !valid_end(c, r, end) || r.ended_at.is_some_and(|at| at > now) {
            return Err(reject());
        }
        let at = r.ended_at.ok_or_else(reject)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !owner(&tx, c)? {
            return Err(reject());
        }
        let sql = "SELECT terminal FROM incident_sessions
 WHERE session_id=?1 AND binding=?2 AND run IS ?3";
        let terminal: Option<[u8; 32]> = tx
            .query_row(sql, params![c.session.as_str(), encode(c)?, run], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(reject)?;
        let digest: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&(end, at, r.ran_ms, &r.host)).map_err(|_| corrupt())?,
        )
        .into();
        if let Some(previous) = terminal {
            if previous != digest {
                return Err(reject());
            }
            return Ok(IncidentClosed {
                saved: None,
                entries: Vec::new(),
                activity: Vec::new(),
                pins: Vec::new(),
            });
        }
        let old = sessions::read(&tx, &c.session)?.ok_or_else(corrupt)?.record;
        let elapsed = old.running_since.map_or(0, |since| {
            u64::try_from(
                at.as_jiff()
                    .as_millisecond()
                    .saturating_sub(since.as_jiff().as_millisecond()),
            )
            .unwrap_or(0)
        });
        if r.ran_ms != elapsed
            || !initial(&old, c)
            || run.is_some() != tx.prepare_cached(LIVE)?.exists([c.session.as_str()])?
        {
            return Err(reject());
        }
        let row = ask(&tx, c)?;
        let (r, outcome) = if end.outcome() == RunOutcome::Rested {
            let fallback = failed
                .filter(|f| {
                    valid_end(c, f, IncidentEnd::Failed)
                        && f.ended_at == Some(at)
                        && f.ran_ms == elapsed
                })
                .ok_or_else(reject)?;
            if run.is_none() || !end.proven(c, row.as_ref()) {
                return Err(reject());
            }
            if current(&tx, c, now)?.is_some()
                && tx.prepare_cached(SETTLED)?.exists(params![
                    c.session.as_str(),
                    c.claude,
                    end != IncidentEnd::Observed,
                    ns(at)?
                ])?
            {
                (r, end.outcome())
            } else {
                (fallback, RunOutcome::Failed)
            }
        } else {
            (r, end.outcome())
        };
        let mut closed = complete(&tx, c, run.is_some(), r, outcome, digest)?;
        if matches!(end, IncidentEnd::Denied | IncidentEnd::Expired)
            && let Some(mapping) = &c.mapping_id
        {
            crate::store::pins::rest_oncall_key(
                &tx,
                mapping,
                Some(ns(c.alert.at)?),
                now.as_jiff(),
                &mut closed.pins,
            )?;
        }
        tx.commit()?;
        Ok(closed)
    }
}

pub(super) fn complete(
    tx: &rusqlite::Transaction,
    c: &IncidentClaim,
    started: bool,
    r: &SessionRecord,
    outcome: RunOutcome,
    digest: [u8; 32],
) -> Result<IncidentClosed, AgentsError> {
    let at = r.ended_at.ok_or_else(corrupt)?;
    let seq = known_session(tx, &c.session)?;
    let (saved, activity) = if started {
        let done = runs::end_in(tx, seq, outcome, at, Some(r))?;
        (
            Saved {
                brief: done.session.ok_or_else(corrupt)?,
                asks: done.asks,
                pins: done.pins,
            },
            done.activity,
        )
    } else {
        let mut saved = sessions::save_in(tx, r, at)?;
        if !saved.withdrawn.is_empty() {
            return Err(corrupt().into());
        }
        saved.brief.fit();
        (
            Saved {
                brief: saved.brief,
                asks: Default::default(),
                pins: saved.pins,
            },
            Vec::new(),
        )
    };
    let mut entries = Vec::new();
    if let Some(mut row) = ask(tx, c)? {
        if row.needs_you {
            return Err(corrupt().into());
        }
        // The saved permission is checked verbatim in agent_asks. The
        // transcript only needs the decision and the saved-search label.
        use armageddon_proto::local_api::agents::asks::{AskWhat, Call};
        if let AskWhat::Permission(p) = &mut row.what
            && let Call::Bridge { params, .. } = &mut p.call
        {
            *params = "{}".into();
        }
        let at = row.asked_at;
        let what = EntryWhat::Ask { ask: Box::new(row) };
        let n = entries::append_in(tx, seq, at, &what)?;
        let mut entry = Entry { n, at, what };
        entry.fit();
        entries.push(entry);
    }
    tx.execute(
        "UPDATE incident_sessions SET terminal=?2 WHERE session_id=?1",
        params![c.session.as_str(), digest],
    )?;
    Ok(IncidentClosed {
        saved: Some(saved),
        entries,
        activity,
        pins: Vec::new(),
    })
}

#[test]
fn incident_sessions_use_only_bounded_key_and_recovery_indexes() {
    let s = crate::store::tests::blank();
    for (sql, index) in [
        (PENDING, "incident_pending"),
        (ASK, "agent_asks"),
        (LIVE, "agent_runs"),
        (OWNER, "PRIMARY KEY"),
        (SETTLED, "agent_ledger"),
        (RESERVED, "incident_ledger"),
        (QUEUED, "incident_sessions"),
        (USED, "requests"),
    ] {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = stmt
            .query_map(
                rusqlite::params_from_iter(vec![0; stmt.parameter_count()]),
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains(index) && !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
}
