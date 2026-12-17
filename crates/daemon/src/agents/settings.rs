//! One revision supplies both the governor's limits and the playbook's models.
use armageddon_agents::governor::{Limit, Limits, day::usd};
use armageddon_agents::host::{DrafterConfig, agent_role};
use armageddon_agents::triage::TriageConfig;
use armageddon_agents::{Budget, Role};
use armageddon_proto::local_api::agents::settings::AgentSettings;
use std::path::PathBuf;

fn budget(micros: Option<u64>) -> Result<Option<Budget>, String> {
    micros
        .map(|n| Budget::usd(usd(n)).map_err(|e| e.to_string()))
        .transpose()
}

pub(super) fn load(
    s: &AgentSettings,
    cwd: PathBuf,
) -> Result<(Limits, TriageConfig, DrafterConfig), String> {
    let mut limits = Limits::new(Limit {
        at_once: s.total.at_once,
        per_day: budget(s.total.per_day_micros)?,
    });
    let mut triage = TriageConfig::new(cwd.clone());
    let mut drafter = DrafterConfig {
        cwd,
        model: None,
        budget_usd: None,
    };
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
        match role {
            Role::Triage => {
                triage.model = Some(r.model.as_str().to_owned());
                triage.budget = budget(r.per_run_micros)?;
            }
            Role::Drafter => {
                drafter.model = Some(r.model.as_str().to_owned());
                drafter.budget_usd = r.per_run_micros.map(usd);
            }
            _ => {}
        }
    }
    Ok((limits, triage, drafter))
}
