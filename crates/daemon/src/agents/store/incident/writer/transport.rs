//! Reconstruct host authority only from the current V41 transaction.
//! A reservation is consumed once. Nothing here resumes a created request.
use super::super::snapshot;
use super::{Access, Guard, Writer, job, receipt, record, unavailable};
use crate::links::{Links, incident_search::Search};
use armageddon_agents::host::StoreError;
use armageddon_core::store::{IncidentConsent, IncidentGrant, IncidentResolution};
use armageddon_proto::{RequestCall, Timestamp, Window, local_api::ids::AskId};
use std::sync::Arc;

impl Access {
    pub(super) fn links(&self) -> Option<&Arc<Links>> {
        match self {
            Self::Live(registry) => Some(registry.links()),
            #[cfg(test)]
            Self::Scripted(links) => Some(links),
            #[cfg(test)]
            Self::Fixture(..) => None,
        }
    }
}

// Owned comparison fields for the store thread. Only the host retains
// the sealed dispatch that can send or settle this read.
pub(super) struct Binding {
    run: job::Run,
    ask: Option<AskId>,
    key: String,
    call: RequestCall,
    window: Window,
    started: Timestamp,
}

impl Binding {
    pub(super) fn of(d: &job::Dispatch) -> Self {
        Self {
            run: d.run().clone(),
            ask: d.ask().cloned(),
            key: d.key().into(),
            call: d.authorized().call().clone(),
            window: d.window(),
            started: d.authorized().started_at(),
        }
    }
    pub(super) fn matches(&self, g: &IncidentGrant) -> bool {
        let ask = match &g.consent {
            IncidentConsent::Preallowed => None,
            IncidentConsent::You(a) => Some(&a.id),
        };
        self.ask.as_ref() == ask
            && self.run.id.0 == g.run
            && self.key == g.key
            && self.call == g.call
            && self.window == g.window
            && self.started == g.started_at
            && record::expand(g.claim.clone()).as_ref().ok() == Some(&self.run.claim)
    }
}

fn view(guard: &Guard<'_>, c: &job::Claim, g: &IncidentGrant) -> Option<job::Snapshot> {
    if !guard.permits(&g.evidence) {
        return None;
    }
    snapshot(
        c,
        &g.evidence,
        g.now,
        g.claim.session.clone(),
        g.call.request_id.clone(),
        g.call.deadline,
    )
}

enum Progress {
    Waiting,
    Ready(Box<job::Snapshot>),
    Closed,
}

impl Writer {
    pub(super) fn reserve_search(
        &self,
        r: job::Reservation,
    ) -> job::Write<'_, Option<job::Dispatch>> {
        self.write(move |s, _, access, now| {
            let Some(links) = access.links() else {
                return Ok(None);
            };
            let run = r.run().clone();
            let c = receipt(s, &run.claim)?;
            if s.open_requests(&c.key.bridge)? >= links.incident_capacity() {
                return Ok(None);
            }
            let guard = access.guard(s)?;
            let key = r.key().to_owned();
            let ask = r.ask().cloned();
            let reserved = s.reserve_incident(&c, &run.id.0, ask.as_ref(), &key, now, |g| {
                let snapshot = view(&guard, &run.claim, g)?;
                let consent = match &g.consent {
                    IncidentConsent::Preallowed => job::Consent::Preallowed,
                    IncidentConsent::You(row) => job::Consent::You { key: &g.key, row },
                };
                let d = r.authorize(&snapshot, consent)?;
                (d.authorized().source() == &run.claim.source
                    && Binding::of(&d).matches(g)
                    && d.current(&snapshot))
                .then_some(d)
            })?;
            if reserved.is_some() {
                links.incident_reserved();
            }
            Ok(reserved)
        })
    }

    /// After a restart: the dispatch of the read reserved before it, rebuilt from its
    /// persisted grant at its original start and compared with that grant whole.
    pub(super) fn redeliver_search(
        &self,
        r: job::Reservation,
    ) -> job::Write<'_, Option<job::Dispatch>> {
        #[cfg(test)]
        let tamper = self.tamper;
        self.write(move |s, _, access, now| {
            let run = r.run().clone();
            let c = receipt(s, &run.claim)?;
            let guard = access.guard(s)?;
            let key = r.key().to_owned();
            let ask = r.ask().cloned();
            s.incident_reserved(&c, &run.id.0, ask.as_ref(), &key, now, |g| {
                #[cfg(test)]
                let mut g = g;
                #[cfg(test)]
                if let Some(f) = tamper {
                    f(&mut g);
                }
                let g = &g;
                let snapshot = view(&guard, &run.claim, g)?;
                let consent = match &g.consent {
                    IncidentConsent::Preallowed => job::Consent::Preallowed,
                    IncidentConsent::You(row) => job::Consent::You { key: &g.key, row },
                };
                let d = r.recover(&snapshot, consent, g.started_at)?;
                (d.authorized().source() == &run.claim.source
                    && Binding::of(&d).matches(g)
                    && d.current(&snapshot))
                .then_some(d)
            })
        })
    }

    async fn attempt(&self, d: &job::Dispatch, b: Arc<Binding>, ordinal: u32) -> bool {
        let result = self
            .write(move |s, _, access, now| {
                let guard = access.guard(s)?;
                let mut checked = None;
                let allowed = s.attempt_incident_request(
                    &b.run.claim.candidate.session,
                    &b.call.request_id,
                    ordinal,
                    now,
                    |g| {
                        if !b.matches(g) {
                            return false;
                        }
                        checked = view(&guard, &b.run.claim, g);
                        checked.is_some()
                    },
                )?;
                Ok(if allowed { checked } else { None })
            })
            .await;
        // No acknowledgment, no POST and no advancing to another ordinal.
        matches!(result, Ok(Some(snapshot)) if d.current(&snapshot))
    }

    async fn resolve(&self, d: &job::Dispatch, search: &Search<'_>) -> Result<bool, StoreError> {
        let links = self.access.links().ok_or_else(unavailable)?;
        let mut guards = self.changes.read_guards();
        let mut publication = links.review_publication();
        let binding = Arc::new(Binding::of(d));
        // A read reserved before a restart carries on after the attempts it made. One the
        // bridge took, or with none left, is never posted again: only its push can settle it.
        let b = binding.clone();
        let made = self
            .write(move |s, _, _, _| {
                Ok(s.incident_delivery(&b.run.claim.candidate.session, &b.call.request_id)?)
            })
            .await?;
        let (first, mut sent) = match made {
            Some((n, false)) if n < 4 => (n + 1, None),
            _ => (5, Some(true)),
        };
        let delivery = search.deliver(first, |n| self.attempt(d, binding.clone(), n));
        tokio::pin!(delivery);
        loop {
            let b = binding.clone();
            let state = self
                .write(move |s, _, access, now| {
                    let guard = access.guard(s)?;
                    let c = &b.run.claim;
                    let state =
                        s.incident_resolution(&c.candidate.session, &b.call.request_id, now)?;
                    Ok(match state {
                        IncidentResolution::Ready(r) if b.matches(&r.grant) => {
                            view(&guard, c, &r.grant)
                                .map_or(Progress::Closed, |v| Progress::Ready(Box::new(v)))
                        }
                        IncidentResolution::Pending
                            if guard.current(s, &receipt(s, c)?, now)? =>
                        {
                            Progress::Waiting
                        }
                        _ => Progress::Closed,
                    })
                })
                .await?;
            if !search.current() {
                return Ok(false);
            }
            match state {
                Progress::Ready(v) => return Ok(d.current(&v)),
                Progress::Waiting if sent != Some(false) => {}
                _ => return Ok(false),
            }
            // Keep capacity, the HTTP future and backoff intact across
            // unrelated wakes. A push can win during any of these waits.
            tokio::select! {
                biased;
                _ = guards.changed() => {},
                _ = publication.changed() => {},
                accepted = &mut delivery, if sent.is_none() => sent = Some(accepted),
            }
        }
    }

    pub(super) async fn resolve_search(&self, d: &job::Dispatch) -> Result<bool, StoreError> {
        let links = self.access.links().ok_or_else(unavailable)?;
        let Some(search) = Search::new(links, d) else {
            return Ok(false);
        };
        tokio::select! {
            biased;
            _ = self.timer.sleep_until(d.authorized().call().deadline.as_jiff()) => Ok(false),
            _ = search.retired() => Ok(false),
            result = self.resolve(d, &search) => result,
        }
    }
}
