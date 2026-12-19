//! One revision supplies both the governor's limits and the playbook's models.
use std::time::Duration;

use armageddon_agents::governor::{Governor, Limit, Limits, day::usd};
use armageddon_agents::host::agent_role;
use armageddon_agents::triage::CollectorTiming;
use armageddon_agents::{Budget, Role};
use armageddon_proto::local_api::agents::settings::{AgentSettings, RoleSettings, TriageTiming};
use tokio::sync::watch;

pub(crate) fn collector_timing(t: &TriageTiming) -> CollectorTiming {
    CollectorTiming {
        debounce: Duration::from_secs(t.debounce_seconds),
        cooldown: Duration::from_secs(t.cooldown_seconds),
        fast_lane_cooldown: t.fast_lane_cooldown_seconds.map(Duration::from_secs),
    }
}

/// Publish on the store thread, in revision order, before a newly admitted
/// run can read its role. Running processes retain their original settings.
#[derive(Clone)]
pub(crate) struct Running {
    pub(super) governor: Governor,
    pub(super) roles: watch::Sender<Vec<RoleSettings>>,
    pub(super) timing: watch::Sender<CollectorTiming>,
}

impl Running {
    pub(crate) fn new(
        governor: Governor,
        roles: watch::Sender<Vec<RoleSettings>>,
        triage_timing: &TriageTiming,
    ) -> Self {
        let (timing, _) = watch::channel(collector_timing(triage_timing));
        Self {
            governor,
            roles,
            timing,
        }
    }

    pub fn timing(&self) -> watch::Receiver<CollectorTiming> {
        self.timing.subscribe()
    }

    /// Return whether queued reviews need to recheck their saved settings.
    pub(crate) fn publish(&self, settings: &AgentSettings, limits: Limits) -> bool {
        let before = self.roles.send_replace(settings.roles.clone());
        self.governor.set_limits(limits);
        let next_timing = collector_timing(&settings.triage_timing);
        self.timing.send_if_modified(|current| {
            if *current == next_timing {
                false
            } else {
                *current = next_timing;
                true
            }
        });
        let reviewer = |s: &&RoleSettings| s.role == agent_role(Role::Reviewer);
        before.iter().find(reviewer) != settings.roles.iter().find(reviewer)
    }
}

fn budget(micros: Option<u64>) -> Result<Option<Budget>, String> {
    micros
        .map(|n| Budget::usd(usd(n)).map_err(|e| e.to_string()))
        .transpose()
}

pub(crate) fn limits(s: &AgentSettings) -> Result<Limits, String> {
    let mut limits = Limits::new(Limit {
        at_once: s.total.at_once,
        per_day: budget(s.total.per_day_micros)?,
    });
    for role in Role::ALL {
        let r = s
            .roles
            .iter()
            .find(|r| r.role == agent_role(role))
            .ok_or("no settings for role")?;
        limits = limits.with(
            role,
            Limit {
                at_once: r.at_once,
                per_day: budget(r.per_day_micros)?,
            },
        );
        budget(r.per_run_micros)?;
    }
    Ok(limits)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;

    use armageddon_agents::fake::ManualWall;
    use armageddon_agents::governor::MemoryLedger;
    use armageddon_core::store::Store;
    use jiff::tz::TimeZone;

    use super::*;

    #[tokio::test]
    async fn triage_timing_published_to_running_receiver() {
        let store = Store::open_in_memory().unwrap();
        let mut settings = store.agent_settings().unwrap();
        let initial_limits = limits(&settings).unwrap();
        let wall = Arc::new(ManualWall::new(jiff::Timestamp::now(), TimeZone::UTC));
        let governor = Governor::open(initial_limits, Arc::new(MemoryLedger::default()), wall)
            .await
            .unwrap();
        let (roles, _) = watch::channel(settings.roles.clone());
        let running = Running::new(governor, roles, &settings.triage_timing);

        let mut rx = running.timing();
        assert_eq!(
            *rx.borrow_and_update(),
            CollectorTiming {
                debounce: Duration::from_secs(settings.triage_timing.debounce_seconds),
                cooldown: Duration::from_secs(settings.triage_timing.cooldown_seconds),
                fast_lane_cooldown: settings
                    .triage_timing
                    .fast_lane_cooldown_seconds
                    .map(Duration::from_secs),
            }
        );

        // Changing non-timing fields does not spuriously mark timing changed.
        settings.total.at_once = 8;
        running.publish(&settings, limits(&settings).unwrap());
        assert!(!rx.has_changed().unwrap());

        // Updating triage_timing broadcasts the new CollectorTiming.
        settings.triage_timing = TriageTiming {
            debounce_seconds: 7,
            cooldown_seconds: 90,
            fast_lane_cooldown_seconds: Some(15),
        };
        running.publish(&settings, limits(&settings).unwrap());
        assert!(rx.has_changed().unwrap());
        assert_eq!(
            *rx.borrow_and_update(),
            CollectorTiming {
                debounce: Duration::from_secs(7),
                cooldown: Duration::from_secs(90),
                fast_lane_cooldown: Some(Duration::from_secs(15)),
            }
        );

        // Disabling the fast lane publishes `None`.
        settings.triage_timing.fast_lane_cooldown_seconds = None;
        running.publish(&settings, limits(&settings).unwrap());
        assert!(rx.has_changed().unwrap());
        assert_eq!(
            *rx.borrow_and_update(),
            CollectorTiming {
                debounce: Duration::from_secs(7),
                cooldown: Duration::from_secs(90),
                fast_lane_cooldown: None,
            }
        );
    }
}
