//! One revision supplies both the governor's limits and the playbook's models.
use armageddon_agents::governor::{Governor, Limit, Limits, day::usd};
use armageddon_agents::host::agent_role;
use armageddon_agents::{Budget, Role};
use armageddon_proto::local_api::agents::settings::{AgentSettings, RoleSettings};
use tokio::sync::watch;

/// Publish on the store thread, in revision order, before a newly admitted
/// run can read its role. Running processes retain their original settings.
#[derive(Clone)]
pub(crate) struct Running {
    pub(super) governor: Governor,
    pub(super) roles: watch::Sender<Vec<RoleSettings>>,
}

impl Running {
    /// Return whether queued reviews need to recheck their saved settings.
    pub(crate) fn publish(&self, settings: &AgentSettings, limits: Limits) -> bool {
        let before = self.roles.send_replace(settings.roles.clone());
        self.governor.set_limits(limits);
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
