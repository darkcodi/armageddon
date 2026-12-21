//! One revision supplies both the governor's limits and the agents' models and budgets.

use std::time::Duration;

use armageddon_agents::AgentKind;
use armageddon_agents::Budget;
use armageddon_agents::categorizer::CollectorTiming;
use armageddon_agents::governor::{Governor, Limit, Limits, day::usd};
use armageddon_agents::host::KindSettings;
use armageddon_proto::local_api::agents::settings::{AgentSettings, TriageTiming};
use tokio::sync::watch;

pub(crate) fn collector_timing(t: &TriageTiming) -> CollectorTiming {
    CollectorTiming {
        debounce: Duration::from_secs(t.debounce_seconds),
        cooldown: Duration::from_secs(t.cooldown_seconds),
        fast_lane_cooldown: t.fast_lane_cooldown_seconds.map(Duration::from_secs),
    }
}

pub(crate) fn kind_settings(s: &AgentSettings, kind: AgentKind) -> KindSettings {
    match kind {
        AgentKind::Categorizer => KindSettings {
            model: s.categorizer.model.as_str().to_owned(),
            per_run_micros: None,
        },
        AgentKind::Lead => KindSettings {
            model: s.lead.default_model.as_str().to_owned(),
            per_run_micros: s.lead.per_run_micros,
        },
        AgentKind::Subagent => KindSettings {
            model: s.subagent.default_model.as_str().to_owned(),
            per_run_micros: s.subagent.per_run_micros,
        },
    }
}

/// Publish on the store thread, in revision order, before a newly admitted run reads its kind.
#[derive(Clone)]
pub(crate) struct Running {
    pub(super) governor: Governor,
    pub(super) settings: watch::Sender<AgentSettings>,
    pub(super) timing: watch::Sender<CollectorTiming>,
}

impl Running {
    pub(crate) fn new(governor: Governor, settings: AgentSettings) -> Self {
        let timing_val = collector_timing(&settings.categorizer.timing);
        let (settings_tx, _) = watch::channel(settings);
        let (timing, _) = watch::channel(timing_val);
        Self {
            governor,
            settings: settings_tx,
            timing,
        }
    }

    pub fn timing(&self) -> watch::Receiver<CollectorTiming> {
        self.timing.subscribe()
    }

    pub(crate) fn publish(&self, settings: &AgentSettings, limits: Limits) {
        let _ = self.settings.send_replace(settings.clone());
        self.governor.set_limits(limits);
        let next_timing = collector_timing(&settings.categorizer.timing);
        self.timing.send_if_modified(|current| {
            if *current == next_timing {
                false
            } else {
                *current = next_timing;
                true
            }
        });
    }
}

fn budget(micros: Option<u64>) -> Result<Option<Budget>, String> {
    micros
        .map(|n| Budget::usd(usd(n)).map_err(|e| e.to_string()))
        .transpose()
}

pub(crate) fn limits(s: &AgentSettings) -> Result<Limits, String> {
    budget(s.lead.per_run_micros)?;
    budget(s.subagent.per_run_micros)?;
    let limits = Limits::new(Limit {
        at_once: s.total.at_once,
        per_day: budget(s.total.per_day_micros)?,
    })
    .with(
        AgentKind::Categorizer,
        Limit {
            at_once: 1,
            per_day: None,
        },
    )
    .with(
        AgentKind::Lead,
        Limit {
            at_once: s.total.at_once,
            per_day: budget(s.lead.per_day_micros)?,
        },
    )
    .with(
        AgentKind::Subagent,
        Limit {
            at_once: s.subagent.at_once,
            per_day: budget(s.subagent.per_day_micros)?,
        },
    );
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
    async fn categorizer_timing_published_to_running_receiver() {
        let store = Store::open_in_memory().unwrap();
        let mut settings = store.agent_settings().unwrap();
        let initial_limits = limits(&settings).unwrap();
        let wall = Arc::new(ManualWall::new(jiff::Timestamp::now(), TimeZone::UTC));
        let governor = Governor::open(initial_limits, Arc::new(MemoryLedger::default()), wall)
            .await
            .unwrap();
        let running = Running::new(governor, settings.clone());

        let mut rx = running.timing();
        assert_eq!(
            *rx.borrow_and_update(),
            CollectorTiming {
                debounce: Duration::from_secs(settings.categorizer.timing.debounce_seconds),
                cooldown: Duration::from_secs(settings.categorizer.timing.cooldown_seconds),
                fast_lane_cooldown: settings
                    .categorizer
                    .timing
                    .fast_lane_cooldown_seconds
                    .map(Duration::from_secs),
            }
        );

        settings.total.at_once = 8;
        running.publish(&settings, limits(&settings).unwrap());
        assert!(!rx.has_changed().unwrap());

        settings.categorizer.timing = TriageTiming {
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

        settings.categorizer.timing.fast_lane_cooldown_seconds = None;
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
