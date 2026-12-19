//! The single-writer boundary for automatic investigations. V40 owns a
//! session, a zero-cost run and at most one permission. V41 binds the search transport.
//! V42 settles a frozen receipt and closes the run in one transaction.
mod completion;
mod transport;
use super::super::{CoreStore, new_ask, saved};
use super::{job, record};
use crate::{
    agents::record::to_core, changes::Changes, executor::facts_match, registry::Registry,
    store::StoreHandle, timer::Timer,
};
use armageddon_agents::host::{AskSaved, HostSessionId, NewAsk, SessionRecord, StoreError};
use armageddon_agents::mcp::RunRef;
use armageddon_core::{
    store::{self, AgentsError, IncidentClaim, IncidentEnd, IncidentEvidence, Store},
    token::mask_all,
};
use armageddon_proto::{
    BridgeId, Timestamp,
    local_api::{
        agents::{
            Failure, SessionState,
            asks::{Answer, AskBrief, AskState, PermissionChoice},
        },
        ids::AskId,
    },
};
use std::sync::Arc;

fn invalid() -> AgentsError {
    AgentsError::Conflict("Inconsistent investigation.".into())
}
fn unavailable() -> StoreError {
    StoreError::Failed("Investigation unavailable.".into())
}

pub(in crate::agents::store) struct Writer {
    pub(super) store: StoreHandle,
    pub(super) changes: Arc<Changes>,
    pub(super) timer: Arc<dyn Timer>,
    pub(super) access: Access,
    pub(super) carry: Option<Arc<dyn crate::executor::Carry>>,
    /// Alters the persisted grant a restart rebuilds a dispatch from.
    #[cfg(test)]
    pub(super) tamper: Option<Tamper>,
}

#[cfg(test)]
pub(super) type Tamper = fn(&mut armageddon_core::store::IncidentGrant);
#[derive(Clone)]
pub(super) enum Access {
    Live(Arc<Registry>),
    #[cfg(test)]
    Scripted(Arc<crate::links::Links>),
    #[cfg(test)]
    Fixture(
        Arc<dyn Fn(&BridgeId) -> bool + Send + Sync>,
        fn(&str) -> bool,
    ),
}

// Take the durable declarations in this writer job. The claim factory can
// then check the exact live source and optional route without reentering SQL.
struct Guard<'a> {
    published: Box<dyn Fn(&BridgeId) -> bool + 'a>,
    secret: Box<dyn Fn(&str) -> bool + 'a>,
}

impl Access {
    fn guard(&self, s: &Store) -> Result<Guard<'_>, AgentsError> {
        match self {
            Self::Live(registry) => {
                let regs = s.bridges()?;
                let hellos = s.hellos()?;
                Ok(Guard {
                    secret: Box::new(registry.live_secret_check()),
                    published: Box::new(move |id| {
                        let Some(bridge) = registry.get(id) else {
                            return false;
                        };
                        let reg = &bridge.registration;
                        if !reg.enabled
                            || reg.removing
                            || bridge.error.is_some()
                            || !regs.contains(reg)
                        {
                            return false;
                        }
                        let Some(known) = registry.links().review_hello(reg) else {
                            return false;
                        };
                        let Some(row) = hellos.iter().find(|h| &h.bridge == id) else {
                            return false;
                        };
                        facts_match(&known, row)
                            && known.state == row.hello.state
                            && known.base_url == row.hello.base_url
                            && !matches!(&reg.mode, store::Mode::Url(url)
                                if url.endpoint("") != known.base_url.endpoint(""))
                    }),
                })
            }
            #[cfg(test)]
            Self::Scripted(links) => Ok(Guard {
                published: Box::new(|id| links.sender_published(id)),
                secret: Box::new(|_| false),
            }),
            #[cfg(test)]
            Self::Fixture(check, secret) => Ok(Guard {
                published: Box::new(|id| check(id)),
                secret: Box::new(*secret),
            }),
        }
    }
}

impl Guard<'_> {
    fn clean(&self, text: &str) -> bool {
        !(self.secret)(text) && mask_all(text) == text && !text.contains("armb_[redacted]")
    }

    fn permits(&self, e: &IncidentEvidence) -> bool {
        let clean = |text: &str| self.clean(text);
        let id = &e.key.bridge;
        (self.published)(id)
            && [
                id.as_str(),
                e.key.subject.as_str(),
                e.scope.as_str(),
                e.trigger.event.id.as_str(),
            ]
            .into_iter()
            .all(clean)
            && e.mapping.as_ref().is_none_or(|m| {
                let c = &m.config;
                clean(c.query.as_str())
                    && clean(c.metric.as_str())
                    && clean(c.unit.as_str())
                    && c.channel.as_ref().is_none_or(|ch| {
                        (self.published)(&ch.bridge)
                            && [
                                ch.bridge.as_str(),
                                ch.scope.as_str(),
                                ch.to.as_str(),
                                ch.account.as_str(),
                            ]
                            .into_iter()
                            .all(clean)
                    })
            })
    }
    fn current(&self, s: &Store, c: &IncidentClaim, now: Timestamp) -> Result<bool, AgentsError> {
        let Some(e) = s.incident_evidence(&c.key, now.as_jiff())? else {
            return Ok(false);
        };
        if !self.permits(&e) {
            return Ok(false);
        }
        let claim = record::expand(c.clone())?;
        Ok(record::queued(&claim, &claim.record(), &e, now, &self.secret).is_ok())
    }
}

impl Writer {
    pub(in crate::agents::store) fn new(
        api: &CoreStore,
        registry: Arc<Registry>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        Self {
            store: api.store.clone(),
            changes: api.changes.clone(),
            timer,
            access: Access::Live(registry),
            carry: api.incident_carry.clone(),
            #[cfg(test)]
            tamper: None,
        }
    }
    fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store, &Changes, &Access, Timestamp) -> Result<T, AgentsError>
        + Send
        + 'static,
    ) -> job::Write<'_, T> {
        let changes = self.changes.clone();
        let timer = self.timer.clone();
        let access = self.access.clone();
        Box::pin(async move {
            self.store
                .call(move |s| Ok(f(s, &changes, &access, timer.now().into())))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(unavailable)
        })
    }
}

fn receipt(s: &Store, c: &job::Claim) -> Result<IncidentClaim, AgentsError> {
    let owner = s
        .incident_claim(&c.candidate.session)?
        .ok_or_else(invalid)?;
    if &record::expand(owner.clone())? != c {
        return Err(invalid());
    }
    Ok(owner)
}

// Session reads verify the full private JSON before any ordinary reconciliation.
// Only the independent waiting row can restore the fitted permission brief.
pub(in crate::agents::store) fn session(
    s: &Store,
    stored: store::StoredSession,
    c: IncidentClaim,
) -> Result<SessionRecord, AgentsError> {
    let claim = record::expand(c)?;
    let mut r = stored.record;
    if let SessionState::NeedsYou { ask } = &mut r.state {
        let row = s.ask_row(&ask.id)?.ok_or_else(invalid)?;
        if !row.needs_you || row.session != r.id || **ask != AskBrief::of(&row) {
            return Err(invalid());
        }
        ask.what = row.what;
    }
    let mut expected = claim.record();
    if !matches!(r.state, SessionState::Queued { .. }) {
        expected.state = r.state.clone();
        expected.running_since = r.running_since;
        expected.ran_ms = r.ran_ms;
        expected.cost_micros = r.cost_micros;
        expected.ended_at = r.ended_at;
    }
    if stored.live_pid.is_some()
        || expected.check_incident_marker(true).is_err()
        || to_core(&expected).map_err(|_| invalid())? != r
    {
        return Err(invalid());
    }
    Ok(expected)
}

fn previous(s: &Store, c: &IncidentClaim) -> Result<SessionRecord, AgentsError> {
    session(
        s,
        s.agent_session_record(&c.session)?.ok_or_else(invalid)?,
        c.clone(),
    )
}

fn deadline(at: Timestamp, alert: Timestamp) -> Result<Timestamp, AgentsError> {
    let add = |t: Timestamp, seconds| {
        t.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(seconds))
            .map_err(|_| invalid())
    };
    Ok(add(at, 300)?.min(add(alert, 1800)?).into())
}

impl job::IncidentStore for Writer {
    fn claim(
        &self,
        key: job::IncidentKey,
        candidate: job::Candidate,
    ) -> job::Write<'_, job::Claimed> {
        self.write(move |s, changes, access, now| {
            let guard = access.guard(s)?;
            let k = store::IncidentKey {
                bridge: key.bridge.clone(),
                subject: key.subject.clone(),
                generation: key.generation,
            };
            let mut expected = None;
            let result = s.claim_incident(&k, &candidate.role, now, |e| {
                if !guard.permits(e) {
                    return Err(invalid());
                }
                let c = super::claim(key, candidate.clone(), e, now).ok_or_else(invalid)?;
                let r = record::queued(&c, &c.record(), e, now, &guard.secret)?;
                expected = Some(c);
                Ok(r)
            })?;
            match result {
                store::IncidentClaimed::Existing(id) => {
                    let c = s.incident_claim(&id)?.ok_or_else(invalid)?;
                    if c.key != k || c.session != id {
                        return Err(invalid());
                    }
                    previous(s, &c)?;
                    Ok(job::Claimed::Existing(id))
                }
                store::IncidentClaimed::New(c, saved) => {
                    changes.session(&saved.asks);
                    changes.pins(saved.pins);
                    let actual = record::expand(*c)?;
                    if Some(&actual) != expected.as_ref() {
                        return Err(invalid());
                    }
                    match s.link_triage_run(
                        &actual.key.bridge,
                        &actual.alert.event,
                        &actual.candidate.session,
                    ) {
                        Ok(true) => changes.proposals(),
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "could not link incident session to triage"
                            );
                        }
                    }
                    Ok(job::Claimed::New(Box::new(actual)))
                }
            }
        })
    }

    fn begin(&self, b: job::Begin) -> job::Write<'_, Option<job::Snapshot>> {
        self.write(move |s, changes, access, now| {
            let c = &b.run.claim;
            let owner = receipt(s, c)?;
            let mut expected = c.record();
            if previous(s, &owner)? != expected {
                return Err(invalid());
            }
            expected.state = SessionState::Working { doing: None };
            expected.running_since = b.record.running_since;
            if expected != b.record || expected.check_incident_marker(true).is_err() {
                return Err(invalid());
            }
            let guard = access.guard(s)?;
            let deadline = deadline(now, c.alert.at)?;
            if deadline <= now || !guard.current(s, &owner, now)? {
                return Ok(None);
            }
            let request = armageddon_core::ids::request_id(now.as_jiff()).map_err(|_| invalid())?;
            let plan = owner.mapping_id.as_ref().map(|_| store::IncidentPlan {
                request: request.clone(),
                deadline,
            });
            let r = to_core(&expected).map_err(|_| invalid())?;
            let Some(started) = s.begin_incident(&owner, &b.run.id.0, &r, now, plan.as_ref())?
            else {
                return Ok(None);
            };
            changes.session(&started.saved.asks);
            changes.pins(started.saved.pins);
            // A lost or inconsistent reply after commit must be recovered as
            // an open run, never reported to the host as an unstarted claim.
            let view = super::snapshot(c, &started.evidence, now, r.id, request, deadline)
                .ok_or_else(invalid)?;
            Ok(Some(view))
        })
    }

    fn reserve(&self, reservation: job::Reservation) -> job::Write<'_, Option<job::Dispatch>> {
        self.reserve_search(reservation)
    }
    fn recover(&self, claim: job::Claim, run: RunRef) -> job::Write<'_, job::Recovery> {
        self.write(move |s, _, _, now| {
            let c = receipt(s, &claim)?;
            if !s.adopt_incident_writer()? {
                return Ok(job::Recovery::Interrupted);
            }
            let Some(r) = s.incident_resume(&c.session, now)? else {
                return Ok(job::Recovery::Interrupted);
            };
            if r.claim != c || r.run != run.0 {
                return Err(invalid());
            }
            let ask = r.plan.as_ref().and_then(|p| p.ask.as_ref());
            // The person's answer stands, whatever else changed.
            match ask.map(|a| &a.state) {
                Some(AskState::Answered {
                    answer:
                        Answer::Permission(
                            PermissionChoice::Deny | PermissionChoice::DenyAndExplain { .. },
                        ),
                    ..
                }) => return Ok(job::Recovery::Denied),
                Some(AskState::Expired { .. }) => {
                    return Ok(job::Recovery::Expired(Box::new(
                        ask.cloned().ok_or_else(invalid)?,
                    )));
                }
                _ => {}
            }
            if r.plan.as_ref().is_some_and(|p| now >= p.deadline) {
                return Ok(match ask {
                    Some(a) if a.needs_you => job::Recovery::Expired(Box::new(a.clone())),
                    _ => job::Recovery::Failed,
                });
            }
            // The source is published again only by its next hello, which the run waits
            // for; the settings and route are checked again as it carries on and before
            // any POST.
            let Some(e) = r.evidence else {
                return Ok(job::Recovery::Failed);
            };
            let (request, until) = match &r.plan {
                Some(p) => (p.request.clone(), p.deadline),
                // No search was planned: the snapshot carries none.
                None => (
                    armageddon_core::ids::request_id(now.as_jiff()).map_err(|_| invalid())?,
                    deadline(now, claim.alert.at)?,
                ),
            };
            let Some(snapshot) =
                super::snapshot(&claim, &e, now, c.session.clone(), request, until)
            else {
                return Ok(job::Recovery::Failed);
            };
            let plan = r.plan;
            Ok(job::Recovery::Resume(Box::new(job::Resumed {
                snapshot,
                at: r.as_of,
                reserved: plan.as_ref().is_some_and(|p| p.reserved),
                ask: plan.as_ref().and_then(|p| p.ask.clone()).map(Box::new),
                plan: plan.map(|p| (p.window, p.key)),
            })))
        })
    }
    fn redeliver(&self, reservation: job::Reservation) -> job::Write<'_, Option<job::Dispatch>> {
        self.redeliver_search(reservation)
    }
    fn published(&self, claim: job::Claim, until: Timestamp) -> job::Write<'_, bool> {
        Box::pin(async move {
            let mut publication = self.access.links().map(|l| l.review_publication());
            loop {
                if let Some(p) = publication.as_mut() {
                    p.borrow_and_update();
                }
                let bridge = claim.key.bridge.clone();
                let live = self
                    .write(move |s, _, access, _| Ok((access.guard(s)?.published)(&bridge)))
                    .await?;
                if live {
                    return Ok(true);
                }
                let Some(p) = publication.as_mut() else {
                    return Ok(false);
                };
                if Timestamp::from(self.timer.now()) >= until {
                    return Ok(false);
                }
                tokio::select! {
                    changed = p.changed() => if changed.is_err() {
                        return Ok(false);
                    },
                    () = self.timer.sleep_until(until.as_jiff()) => return Ok(false),
                }
            }
        })
    }
    fn resolve<'a>(&'a self, dispatch: &'a job::Dispatch) -> job::Write<'a, bool> {
        Box::pin(self.resolve_search(dispatch))
    }
    fn pending(
        &self,
        after: Option<HostSessionId>,
        limit: usize,
    ) -> job::Write<'_, Vec<job::Pending>> {
        self.write(move |s, _, _, _| {
            s.pending_incidents(after.as_ref(), limit)?
                .into_iter()
                .map(record::pending)
                .collect()
        })
    }

    fn finish(&self, f: job::Finish) -> job::Write<'_, ()> {
        let carry = self.carry.clone();
        self.write(move |s, changes, access, now| {
            let c = receipt(s, &f.claim)?;
            let old = previous(s, &c)?;
            let mut expected = f.claim.record();
            expected.ended_at = f.record.ended_at;
            expected.ran_ms = f.record.ran_ms;
            expected.cost_micros = Some(0);
            expected.state = f.record.state.clone();
            if expected != f.record || expected.check_incident_marker(true).is_err() {
                return Err(invalid());
            }
            let mut r = to_core(&expected).map_err(|_| invalid())?;
            let failed = || {
                let mut failed = expected.clone();
                failed.state = SessionState::Failed {
                    why: Failure::Error {
                        text: "Could not complete this investigation.".into(),
                    },
                    retry: false,
                };
                to_core(&failed).map_err(|_| invalid())
            };
            let mut end = match f.outcome {
                job::Outcome::Observed => IncidentEnd::Observed,
                job::Outcome::Denied => IncidentEnd::Denied,
                job::Outcome::Expired => IncidentEnd::Expired,
                job::Outcome::Stopped => IncidentEnd::Stopped,
                job::Outcome::Interrupted => IncidentEnd::Interrupted,
                job::Outcome::Failed => IncidentEnd::Failed,
                job::Outcome::Searched(dispatch) => {
                    let run = dispatch.run();
                    if run.claim != f.claim
                        || f.run.as_ref() != Some(&run.id)
                        || !matches!(&expected.state,
                            SessionState::Done { summary: Some(s) } if s == "Search completed.")
                    {
                        return Err(invalid());
                    }
                    let finish = store::IncidentFinish {
                        claim: c,
                        run: run.id.0.clone(),
                        request: dispatch.authorized().call().request_id.clone(),
                        key: dispatch.key().to_owned(),
                        started_at: dispatch.authorized().started_at(),
                        record: r,
                        failed: failed()?,
                    };
                    let carry = carry.as_deref().ok_or_else(invalid)?;
                    return completion::finish(s, changes, access, carry, now, finish, *dispatch);
                }
            };
            let mut fallback = None;
            if matches!(
                end,
                IncidentEnd::Observed | IncidentEnd::Denied | IncidentEnd::Expired
            ) {
                let failed = failed()?;
                if old.ended_at.is_none() && !access.guard(s)?.current(s, &c, now)? {
                    end = IncidentEnd::Failed;
                    r = failed;
                } else {
                    fallback = Some(failed);
                }
            }
            let closed = s.close_incident(
                &c,
                f.run.as_ref().map(|r| r.0.as_str()),
                end,
                &r,
                fallback.as_ref(),
                now,
            )?;
            if let Some(saved) = closed.saved {
                changes.session(&saved.asks);
                changes.pins(saved.pins);
                for entry in closed.entries {
                    changes.entry(&c.session, entry)
                }
                if !closed.pins.is_empty() {
                    changes.pins(closed.pins);
                }
            }
            Ok(())
        })
    }
}

pub(in crate::agents::store) enum Permission {
    Ask(Box<NewAsk>),
    Answer(AskId, Answer, Timestamp),
    Expire(AskId, Timestamp),
}

pub(in crate::agents::store) fn permission(
    writer: Option<&Writer>,
    op: Permission,
    next: SessionRecord,
) -> job::Write<'_, AskSaved> {
    let Some(writer) = writer else {
        return Box::pin(async { Err(unavailable()) });
    };
    writer.write(move |s, changes, access, now| {
        let c = s.incident_claim(&next.id)?.ok_or_else(invalid)?;
        let mut expected = previous(s, &c)?;
        if expected.running_since.is_none() || next.check_incident_marker(true).is_err() {
            return Err(invalid());
        }
        expected.state = next.state.clone();
        if expected != next {
            return Err(invalid());
        }
        let r = to_core(&next).map_err(|_| invalid())?;
        if !matches!(op, Permission::Expire(..)) {
            let guard = access.guard(s)?;
            if !guard.current(s, &c, now)? {
                return Err(invalid());
            }
            if let Permission::Answer(
                _,
                Answer::Permission(PermissionChoice::DenyAndExplain { words }),
                _,
            ) = &op
                && !guard.clean(words)
            {
                return Err(invalid());
            }
        }
        let result = match op {
            Permission::Ask(a) => s.ask_incident(&new_ask(*a), &r, now)?,
            Permission::Answer(id, answer, at) if at <= now => {
                // Preserve command time, recheck the frozen deadline at writer time.
                s.answer_incident_at(&id, &answer, at, &r, now)?
            }
            Permission::Expire(id, at) if at <= now => s.expire_incident(&id, at, &r)?,
            _ => return Err(invalid()),
        };
        changes.session(&result.changes);
        changes.pins(result.pins.iter().cloned());
        Ok(saved(result))
    })
}
