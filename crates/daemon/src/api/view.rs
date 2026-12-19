//! The local API's views of what the daemon keeps: a [`Bridge`] from the registry and Links, the
//! counts of [`Status`].

use armageddon_core::store::{EnvValue, Mode as StoredMode};
use armageddon_proto::BridgeId;
use armageddon_proto::local_api::bridges::{BridgeCoverage, Command, EnvVar};
use armageddon_proto::local_api::coverage::{ScopeHealth, ScopeSummary};
use armageddon_proto::local_api::status::{BridgeCounts, ScopeCounts};
use armageddon_proto::local_api::{Bridge, BridgeStatus, Mode};

use crate::registry::Registry;

/// The bridge as the app shows it, `coverage` given by the caller (the topics task keeps it);
/// `None` for a bridge the registry doesn't have.
pub fn bridge(registry: &Registry, id: &BridgeId, coverage: BridgeCoverage) -> Option<Bridge> {
    let registered = registry.get(id)?;
    let status = registry.status(id)?;
    let links = registry.links();
    let r = registered.registration;
    Some(Bridge {
        id: r.id,
        name: r.name,
        mode: mode(&r.mode),
        enabled: r.enabled,
        registered_at: r.created_at,
        status: status.status,
        hello: links.known(id).map(|k| k.facts.clone()),
        coverage,
        settings_revision: links.settings_revision(id),
        restart_required: status.restart_required,
        process_started_at: status.process_started_at.map(Into::into),
        last_seen_at: status.last_seen_at.map(Into::into),
    })
}

/// A registration's way to run, a secret variable's value left out.
pub fn mode(mode: &StoredMode) -> Mode {
    match mode {
        StoredMode::Url(base_url) => Mode::Url {
            base_url: base_url.clone(),
        },
        StoredMode::Builtin(builtin) => Mode::Builtin { builtin: *builtin },
        StoredMode::Command(spec) => Mode::Command(Command {
            program: spec.program.clone(),
            args: spec.args.clone(),
            env: spec
                .env
                .iter()
                .map(|v| match &v.value {
                    EnvValue::Plain(value) => EnvVar {
                        name: v.name.clone(),
                        value: Some(value.clone()),
                        secret: false,
                    },
                    EnvValue::Secret => EnvVar {
                        name: v.name.clone(),
                        value: None,
                        secret: true,
                    },
                })
                .collect(),
            cwd: spec.cwd.clone(),
        }),
    }
}

/// A bridge's scopes, counted by health; `behind_since` the earliest `complete_until` (or, with
/// none, declaration) among the stale and broken ones.
pub fn bridge_coverage<'a>(scopes: impl IntoIterator<Item = &'a ScopeSummary>) -> BridgeCoverage {
    let mut c = BridgeCoverage::default();
    for s in scopes {
        let behind = match s.health {
            ScopeHealth::Fresh => {
                c.fresh += 1;
                None
            }
            ScopeHealth::Stale { since } => {
                c.stale += 1;
                Some(s.complete_until.unwrap_or(since))
            }
            ScopeHealth::Broken => {
                c.broken += 1;
                s.complete_until
            }
            ScopeHealth::Archived => {
                c.archived += 1;
                None
            }
        };
        if let Some(behind) = behind {
            c.behind_since = Some(c.behind_since.map_or(behind, |b| b.min(behind)));
        }
    }
    c
}

pub fn bridge_counts<'a>(bridges: impl IntoIterator<Item = &'a Bridge>) -> BridgeCounts {
    let mut c = BridgeCounts::default();
    for b in bridges {
        c.total += 1;
        let n = match b.status {
            BridgeStatus::Starting { .. } => &mut c.starting,
            BridgeStatus::Ok { .. } => &mut c.ok,
            BridgeStatus::Degraded { .. } => &mut c.degraded,
            BridgeStatus::NeedsSettings { .. } => &mut c.needs_settings,
            BridgeStatus::Error { .. } => &mut c.error,
            BridgeStatus::Stopped { .. } => &mut c.stopped,
            BridgeStatus::Unreachable { .. } => &mut c.unreachable,
            BridgeStatus::Exited { .. } => &mut c.exited,
            BridgeStatus::Blocked { .. } => &mut c.blocked,
            BridgeStatus::Removing { .. } => &mut c.removing,
        };
        *n += 1;
    }
    c
}

pub fn scope_counts<'a>(scopes: impl IntoIterator<Item = &'a ScopeSummary>) -> ScopeCounts {
    let c = bridge_coverage(scopes);
    ScopeCounts {
        fresh: c.fresh,
        stale: c.stale,
        broken: c.broken,
        archived: c.archived,
    }
}
