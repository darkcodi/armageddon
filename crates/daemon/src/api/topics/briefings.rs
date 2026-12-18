//! The topics task alone publishes due sheets. Content is built by briefings.get.
//! Neither a clock wake nor a subscription produces a notification or marks a sheet seen.

use std::sync::Arc;

use armageddon_core::store::{Store, StoreError};
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::{ApiError, BriefingsDue, PushData, Snapshot};
use jiff::tz::TimeZone;

use super::{Hub, Subscription, internal, today};
use crate::changes::Changes;
use crate::store::StoreHandle;
use crate::timer::Timer;

struct Observation {
    due: BriefingsDue,
    at: jiff::Timestamp,
    zone: TimeZone,
    next: Option<Timestamp>,
}

impl Observation {
    fn read(store: &mut Store, at: jiff::Timestamp, zone: TimeZone) -> Result<Self, StoreError> {
        Ok(Self {
            due: store.briefings_due(at, &zone)?,
            next: store.next_attention_wake(at, &zone)?,
            at,
            zone,
        })
    }

    fn elapsed(&self, now: jiff::Timestamp, zone: &TimeZone) -> bool {
        now < self.at || self.next.is_some_and(|next| now >= next.as_jiff()) || self.zone != *zone
    }
}

pub(super) struct Briefings {
    hub: Arc<Hub>,
    last: Option<Observation>,
    today: today::State,
}

impl Briefings {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            hub: Arc::new(Hub::new(capacity)),
            last: None,
            today: today::State::default(),
        }
    }

    pub(super) fn next(&self) -> Option<Timestamp> {
        self.last.as_ref()?.next
    }

    pub(super) fn missing(&self) -> bool {
        self.last.is_none()
    }

    pub(super) fn subscribe(&self) -> Result<Subscription, ApiError> {
        let last = self
            .last
            .as_ref()
            .ok_or_else(|| internal("briefings couldn't be read"))?;
        self.hub
            .subscribe(Snapshot::Briefings(last.due.clone()), None)
    }

    pub(super) async fn refresh(
        &mut self,
        store: &StoreHandle,
        timer: &Arc<dyn Timer>,
        changes: &Arc<Changes>,
        marked: bool,
    ) -> bool {
        if !marked
            && !self
                .last
                .as_ref()
                .is_some_and(|prev| prev.elapsed(timer.now(), &TimeZone::system()))
        {
            return false;
        }
        let timer = timer.clone();
        let changes = changes.clone();
        let state = self.today;
        match store
            .call(move |s| {
                let at = timer.now();
                let zone = TimeZone::system();
                let current = Observation::read(s, at, zone)?;
                let today = today::refresh(s, &changes, at, &current.zone, state);
                Ok((current, today))
            })
            .await
        {
            Ok((current, today)) => {
                if self
                    .last
                    .as_ref()
                    .is_some_and(|prev| prev.due != current.due)
                {
                    self.hub.publish(PushData::Briefings(current.due.clone()));
                }
                self.last = Some(current);
                self.today = today.state;
                today.changed
            }
            Err(e) => {
                tracing::error!(error=%e, "couldn't refresh briefings");
                if self.last.take().is_some() {
                    self.hub.reset();
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use jiff::tz::offset;

    #[test]
    fn crossing_a_zone_boundary_rechecks_before_the_old_deadline() {
        let mut store = Store::open_in_memory().unwrap();
        let at = "2026-12-15T08:30:00Z".parse().unwrap();
        store.finish_first_run(at).unwrap();
        let first = Observation::read(&mut store, at, TimeZone::UTC).unwrap();
        assert!(first.due.due.is_none());
        let now = "2026-12-15T08:31:00Z".parse().unwrap();
        let west = TimeZone::fixed(offset(-1));
        assert!(!first.elapsed(now, &TimeZone::UTC));
        assert!(first.elapsed(now, &west));
        let later = Observation::read(&mut store, now, west).unwrap();
        let now = "2026-12-15T08:50:00Z".parse().unwrap();
        assert!(!later.elapsed(now, &later.zone));
        assert!(later.elapsed(now, &TimeZone::UTC));
        let back = Observation::read(&mut store, now, TimeZone::UTC).unwrap();
        assert_eq!(
            back.due.due.unwrap().at.as_jiff(),
            "2026-12-15T08:45:00Z".parse::<jiff::Timestamp>().unwrap()
        );
    }
}
