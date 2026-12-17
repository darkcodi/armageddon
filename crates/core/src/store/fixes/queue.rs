//! Only a newly committed reservation can authorize an object request.
//! Already submitted reads belong to the ordinary request sweeper.
use super::{Observations, intake, observe};
use crate::{
    move_on_fix::Fix,
    store::{
        NewRequest, Store, StoreError, now_ns, requests,
        time::{from_ns, to_ns},
    },
};
use armageddon_proto::{
    BridgeId, Ref, RequestId, RequestOutcome, Timestamp,
    local_api::proposals::ContextObject,
    requests::{ObjectResult, RequestStatus},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FixId(pub(in crate::store) i64);

#[derive(Debug, PartialEq, Eq)]
pub enum FixStep {
    Dispatch(NewRequest),
    Waiting {
        request: RequestId,
        deadline: Timestamp,
    },
    /// Resume on a capacity notification.
    Busy,
    Ready,
    Stale,
    Failed,
    Expired,
}

const PAGE: &str = "SELECT seq FROM fix_intake WHERE stage=?1 AND seq>?2 ORDER BY seq LIMIT ?3";
const CAPACITY: &str = "SELECT 1 FROM requests INDEXED BY review_capacity
    WHERE bridge_id=?1 AND state IN ('created','sent') LIMIT 1 OFFSET ?2";
const STATE: &str = "SELECT stage,change_id,ticket_id,waiting FROM fix_intake WHERE seq=?1";
const PENDING: &str = "SELECT state,deadline FROM requests
    WHERE request_id=?1 AND bridge_id=?2 AND kind='object' AND params=?3
    AND state IN ('created','sent') AND created_at<=?4 AND agent_session IS NULL";
// Capture a bounded receipt, not a partial object. The first settlement
// must be timely in the daemon's clock even when the bridge reports an
// earlier result. Later corrections cannot reopen a terminal intake row.
const READ: &str = "SELECT outcome,outcome_at FROM requests
    WHERE request_id=?1 AND bridge_id=?2 AND kind='object' AND params=?3
    AND state='completed' AND agent_session IS NULL AND error IS NULL
    AND result_valid=1 AND length(CAST(result AS BLOB))<=65536
    AND length(CAST(outcome AS BLOB))<=131072
    AND finished_at>=created_at AND finished_at<deadline AND finished_at<=?4
    AND outcome_at>=created_at AND outcome_at<deadline AND outcome_at<=?4";

fn corrupt() -> StoreError {
    StoreError::decode("linked fix", "invalid object reservation")
}

struct Candidate {
    stage: String,
    change: Option<String>,
    ticket: Option<String>,
    waiting: Option<String>,
}

fn load(conn: &Connection, id: FixId) -> Result<Option<Candidate>, StoreError> {
    Ok(conn
        .prepare_cached(STATE)?
        .query_row([id.0], |row| {
            Ok(Candidate {
                stage: row.get(0)?,
                change: row.get(1)?,
                ticket: row.get(2)?,
                waiting: row.get(3)?,
            })
        })
        .optional()?)
}

struct Target<'a> {
    bridge: &'a BridgeId,
    subject: &'a Ref,
}

impl Target<'_> {
    fn params(&self) -> Map<String, Value> {
        Map::from_iter([(
            "ref".to_owned(),
            Value::String(self.subject.as_str().to_owned()),
        )])
    }
    fn encoded(&self) -> Result<String, StoreError> {
        serde_json::to_string(&self.params()).map_err(|_| corrupt())
    }
    fn object(
        &self,
        conn: &Connection,
        key: &str,
        now: i64,
    ) -> Result<Option<ContextObject>, StoreError> {
        let Some((body, at)) = conn
            .prepare_cached(READ)?
            .query_row(
                params![key, self.bridge.as_str(), self.encoded()?, now],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let Ok(outcome) = serde_json::from_str::<RequestOutcome>(&body) else {
            return Ok(None);
        };
        let Some(Ok(object)) = outcome.result_as::<ObjectResult>() else {
            return Ok(None);
        };
        Ok((outcome.request_id.as_str() == key
            && to_ns(outcome.at) == Some(at)
            && outcome.status == RequestStatus::Completed
            && outcome.error.is_none()
            && &object.r#ref == self.subject)
            .then(|| ContextObject {
                bridge: self.bridge.clone(),
                fetched_at: outcome.at,
                object,
            }))
    }
}

// Derive the next step in one snapshot, even on a permit recheck.
// A non-existent or invalid first receipt can never select the Jira read.
enum Evidence<'a> {
    Read(Target<'a>),
    Complete(Box<crate::move_on_fix::Draft>),
    Failed,
    Stale,
}

impl Candidate {
    fn evidence<'a>(
        &self,
        conn: &Connection,
        obs: &'a Observations,
        now: i64,
    ) -> Result<Evidence<'a>, StoreError> {
        let Some(fix) = Fix::select(&obs.start, &obs.pipeline, &obs.gitlab) else {
            return Ok(Evidence::Stale);
        };
        let change = Target {
            bridge: &obs.link.gitlab,
            subject: &obs.link.change,
        };
        let ticket = Target {
            bridge: &obs.link.jira,
            subject: &obs.link.ticket,
        };
        let Some(first) = &self.change else {
            return Ok(
                if self.ticket.is_none() && self.waiting.is_none() && self.stage == "work" {
                    Evidence::Read(change)
                } else {
                    Evidence::Failed
                },
            );
        };
        if self.waiting.as_ref() == Some(first) && self.ticket.is_none() {
            return Ok(Evidence::Read(change));
        }
        let Some(mr) = change.object(conn, first, now)? else {
            return Ok(Evidence::Failed);
        };
        if !fix.current(&mr) {
            return Ok(Evidence::Stale);
        }
        let Some(second) = &self.ticket else {
            return Ok(if self.stage == "work" {
                Evidence::Read(ticket)
            } else {
                Evidence::Failed
            });
        };
        if self.waiting.as_ref() == Some(second) {
            return Ok(Evidence::Read(ticket));
        }
        let Some(issue) = ticket.object(conn, second, now)? else {
            return Ok(Evidence::Failed);
        };
        Ok(match fix.draft(&mr, &obs.jira, &issue, from_ns(now)) {
            Some(draft) => Evidence::Complete(Box::new(draft)),
            None => Evidence::Stale,
        })
    }
}

struct Step<'a> {
    conn: &'a Connection,
    id: FixId,
    now: i64,
}

impl Step<'_> {
    fn observations(&self) -> Result<Option<Observations>, StoreError> {
        let Some(obs) = observe(self.conn, self.id.0)? else {
            return Ok(None);
        };
        if obs.pipeline.received_at > from_ns(self.now)
            || obs.pipeline.event.occurred_at > from_ns(self.now)
            || !intake::bound(self.conn, self.id.0, &obs.link)?
        {
            return Ok(None);
        }
        Ok(Some(obs))
    }

    fn pending(&self, target: &Target<'_>, key: &str) -> Result<Option<(String, i64)>, StoreError> {
        Ok(self
            .conn
            .prepare_cached(PENDING)?
            .query_row(
                params![key, target.bridge.as_str(), target.encoded()?, self.now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    fn permits(&self, req: &RequestId) -> Result<bool, StoreError> {
        let Some(row) = load(self.conn, self.id)? else {
            return Ok(false);
        };
        if row.stage != "waiting" || row.waiting.as_deref() != Some(req.as_str()) {
            return Ok(false);
        }
        let Some(obs) = self.observations()? else {
            return Ok(false);
        };
        let Evidence::Read(target) = row.evidence(self.conn, &obs, self.now)? else {
            return Ok(false);
        };
        Ok(self
            .pending(&target, req.as_str())?
            .is_some_and(|(state, deadline)| state == "created" && deadline > self.now))
    }

    fn advance(&self, deadline: jiff::Timestamp, max_open: u32) -> Result<FixStep, StoreError> {
        let Some(row) = load(self.conn, self.id)? else {
            return Ok(FixStep::Stale);
        };
        match row.stage.as_str() {
            "failed" => return Ok(FixStep::Failed),
            "expired" => return Ok(FixStep::Expired),
            "work" | "waiting" | "ready" => {}
            _ => return Ok(FixStep::Stale),
        }
        let Some(obs) = self.observations()? else {
            return Ok(FixStep::Stale);
        };
        let target = match row.evidence(self.conn, &obs, self.now)? {
            Evidence::Read(target) => target,
            Evidence::Complete(_) => return Ok(FixStep::Ready),
            Evidence::Stale => return Ok(FixStep::Stale),
            Evidence::Failed => return Ok(FixStep::Failed),
        };
        if let Some(key) = row.waiting {
            let Some((_, at)) = self.pending(&target, &key)? else {
                return Ok(FixStep::Failed);
            };
            if at <= self.now {
                return Ok(FixStep::Expired);
            }
            return Ok(FixStep::Waiting {
                request: key.try_into().map_err(|_| corrupt())?,
                deadline: from_ns(at),
            });
        }
        if now_ns(deadline)? <= self.now {
            return Ok(FixStep::Expired);
        }
        if max_open == 0
            || self
                .conn
                .prepare_cached(CAPACITY)?
                .exists(params![target.bridge.as_str(), max_open - 1])?
        {
            return Ok(FixStep::Busy);
        }
        let now = from_ns(self.now).as_jiff();
        let request = NewRequest {
            id: crate::ids::request_id(now)?,
            bridge: target.bridge.clone(),
            kind: "object".try_into().map_err(|_| corrupt())?,
            params: target.params(),
            deadline: deadline.into(),
        };
        requests::insert(self.conn, &request, None, now)?;
        let update = if row.change.is_none() {
            "UPDATE fix_intake SET stage='waiting',waiting=?2,change_id=?2
             WHERE seq=?1 AND stage='work' AND change_id IS NULL"
        } else {
            "UPDATE fix_intake SET stage='waiting',waiting=?2,ticket_id=?2
             WHERE seq=?1 AND stage='work' AND ticket_id IS NULL"
        };
        if self
            .conn
            .execute(update, params![self.id.0, request.id.as_str()])?
            != 1
        {
            return Err(corrupt());
        }
        Ok(FixStep::Dispatch(request))
    }
}

impl Store {
    fn fix_page(
        &self,
        stage: &str,
        after: Option<FixId>,
        limit: u32,
    ) -> Result<Vec<FixId>, StoreError> {
        Ok(self
            .conn
            .prepare_cached(PAGE)?
            .query_map(
                params![stage, after.map_or(0, |key| key.0), limit.min(50)],
                |row| row.get(0).map(FixId),
            )?
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// Page past busy bridges. Waiters become work on the first successful
    /// settlement. Never dispatch an existing request during recovery.
    pub fn fix_work(&self, after: Option<FixId>, limit: u32) -> Result<Vec<FixId>, StoreError> {
        self.fix_page("work", after, limit)
    }

    /// The two original registrations for a ready row. The daemon checks both
    /// live declarations in the same writer job as publication.
    pub fn fix_bridges(&self, id: FixId) -> Result<Option<(BridgeId, BridgeId)>, StoreError> {
        let found = self
            .conn
            .prepare_cached("SELECT gitlab,jira FROM fix_intake WHERE seq=?1 AND stage='ready'")?
            .query_row([id.0], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        found
            .map(|(g, j)| {
                Ok((
                    g.try_into().map_err(|_| corrupt())?,
                    j.try_into().map_err(|_| corrupt())?,
                ))
            })
            .transpose()
    }

    /// Candidates for the proposal writer, which must recheck the evidence.
    pub fn ready_fixes(&self, after: Option<FixId>, limit: u32) -> Result<Vec<FixId>, StoreError> {
        self.fix_page("ready", after, limit)
    }

    /// Only for the original dispatcher after obtaining capacity.
    pub fn fix_request_current(
        &self,
        id: FixId,
        request: &RequestId,
        now: jiff::Timestamp,
    ) -> Result<bool, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let ok = Step {
            conn: &tx,
            id,
            now: now_ns(now)?,
        }
        .permits(request)?;
        tx.commit()?;
        Ok(ok)
    }

    /// Recheck the original pair and both prior receipts before taking
    /// a single step. A rollback releases no request to the caller.
    pub fn advance_fix(
        &mut self,
        id: FixId,
        now: jiff::Timestamp,
        deadline: jiff::Timestamp,
        max_open: u32,
    ) -> Result<FixStep, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Step {
            conn: &tx,
            id,
            now: now_ns(now)?,
        }
        .advance(deadline, max_open)?;
        let stage = match result {
            FixStep::Stale => Some("stale"),
            FixStep::Failed => Some("failed"),
            FixStep::Expired => Some("expired"),
            FixStep::Ready => Some("ready"),
            _ => None,
        };
        if let Some(stage) = stage {
            tx.execute(
                "UPDATE fix_intake SET stage=?2,waiting=NULL
                        WHERE seq=?1 AND stage IN ('work','waiting','ready') AND stage<>?2",
                params![id.0, stage],
            )?;
        }
        tx.commit()?;
        Ok(result)
    }
}

/// Reconstruct the packet inside the publication transaction. No evidence
/// supplied by the dispatcher, and no destination lookup by display name.
pub(in crate::store) fn ready(
    conn: &Connection,
    id: FixId,
    now: i64,
) -> Result<Option<(super::FixLink, crate::move_on_fix::Draft)>, StoreError> {
    let Some(row) = load(conn, id)?.filter(|r| r.stage == "ready") else {
        return Ok(None);
    };
    let Some(obs) = (Step { conn, id, now }).observations()? else {
        return Ok(None);
    };
    let Evidence::Complete(draft) = row.evidence(conn, &obs, now)? else {
        return Ok(None);
    };
    Ok(Some((obs.link, *draft)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acquisition_uses_bounded_index_ranges() {
        let s = Store::open_in_memory().unwrap();
        for query in [PAGE, CAPACITY, STATE, PENDING, READ] {
            let mut stmt = s
                .connection()
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap();
            let args = vec![0; stmt.parameter_count()];
            let plan = stmt
                .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert!(
                plan.iter()
                    .all(|s| s.contains("SEARCH") && !s.contains("TEMP B-TREE")),
                "{query}: {plan:?}"
            );
        }
    }
}
