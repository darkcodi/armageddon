//! Private configuration only. No host, bridge calls, or topic publication.
//! A lost answer is reconciled by reading the new revision, never by retrying.

use std::collections::BTreeSet;

use armageddon_core::store::{CallError, Mode, Store};
use armageddon_core::token::mask_all;
use armageddon_proto::local_api::agents::incident::{
    ApplyIncidentSettings, GetIncidentSettings, IncidentChange, IncidentChannel, IncidentConfig,
    IncidentSettings, IncidentSourceState,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode as Code, Params, Request};
use serde::Deserialize;
use serde_json::Value;

use super::Ctx;
use crate::changes::Changes;
use crate::executor::{Executor, facts_match};
use crate::registry::Registry;
use crate::supervisor::Supervisor;

/// Value keeps the last duplicate. Read the original bytes as the typed
/// request too. Round-tripping catches silently ignored fields, including
/// a config beside Remove or an id beside Set. Other methods keep extensions.
pub(in crate::api) fn unambiguous(line: &[u8], request: &Request, params: &Params) -> bool {
    #[derive(Deserialize)]
    struct Envelope<T> {
        params: T,
    }
    let exact = match params {
        Params::AgentsIncidentSettings(p) => {
            serde_json::from_slice::<Envelope<GetIncidentSettings>>(line)
                .is_ok_and(|raw| raw.params == *p)
        }
        Params::AgentsApplyIncidentSettings(p) => {
            serde_json::from_slice::<Envelope<ApplyIncidentSettings>>(line)
                .is_ok_and(|raw| raw.params == *p)
        }
        _ => return true,
    };
    exact && params.to_value().is_ok_and(|v| v == request.params)
}

fn internal() -> ApiError {
    ApiError::new(Code::Internal, "Could not access investigation settings.")
}

fn unavailable() -> CallError {
    CallError::Refused(ApiError::new(
        Code::Unavailable,
        "Investigation settings unavailable.",
    ))
}

fn conflict() -> CallError {
    CallError::Refused(ApiError::new(
        Code::Conflict,
        "Read the investigation settings again.",
    ))
}

pub(super) async fn get(ctx: &Ctx, p: GetIncidentSettings) -> Result<Value, ApiError> {
    settings(ctx, p, None).await
}

pub(super) async fn apply(ctx: &Ctx, p: ApplyIncidentSettings) -> Result<Value, ApiError> {
    p.check().map_err(super::invalid)?;
    let get = GetIncidentSettings {
        bridge: p.bridge.clone(),
    };
    settings(ctx, get, Some(p)).await
}

async fn settings(
    ctx: &Ctx,
    get: GetIncidentSettings,
    edit: Option<ApplyIncidentSettings>,
) -> Result<Value, ApiError> {
    let registry = ctx.registry.clone();
    let supervisor = ctx.supervisor.clone();
    let timer = ctx.timer.clone();
    let executor = ctx.executor.clone();
    // Serialize Set with registration edits in stable order. Retain the
    // guards through the writer even if the connection disappears.
    let mut guards = Vec::new();
    if let Some(ApplyIncidentSettings {
        change: IncidentChange::Set { config, .. },
        ..
    }) = &edit
    {
        let mut ids = BTreeSet::from([&get.bridge]);
        if let Some(c) = &config.channel {
            ids.insert(&c.bridge);
        }
        for id in ids {
            guards.push(registry.review_guard(id).await);
        }
    }
    let view = ctx
        .store
        .call(move |s| {
            let _guards = guards;
            Ok(checked(
                s,
                &registry,
                &supervisor,
                &executor,
                &get,
                edit.as_ref(),
                || timer.now(),
            ))
        })
        .await
        .map_err(|_| internal())?
        .map_err(|e| match e {
            CallError::Refused(e) => e,
            CallError::Random(_) | CallError::Store(_) => internal(),
        })?;
    serde_json::to_value(view).map_err(|_| internal())
}

/// In the writer job, after every other check. Removing or replacing a
/// search retires the posts drafted from it, yet core returns no effects
/// for that. Wake the executor to drain them now, not at its next timer.
pub(crate) fn commit(
    s: &mut Store,
    p: &ApplyIncidentSettings,
    now: jiff::Timestamp,
    changes: &Changes,
    executor: &Executor,
) -> Result<IncidentSettings, CallError> {
    let (after, pins) = s.apply_incident_settings_with_changes(p, now)?;
    if !pins.is_empty() {
        changes.pins(pins);
    }
    changes.recheck_reads();
    executor.rearm();
    Ok(after)
}

fn checked(
    s: &mut Store,
    registry: &Registry,
    supervisor: &Supervisor,
    executor: &Executor,
    get: &GetIncidentSettings,
    edit: Option<&ApplyIncidentSettings>,
    now: impl FnOnce() -> jiff::Timestamp,
) -> Result<IncidentSettings, CallError> {
    let clean = fields(supervisor);
    if !clean(get.bridge.as_str())
        || edit.is_some_and(|p| {
            !clean(p.revision.as_str())
                || match &p.change {
                    IncidentChange::Set { config, replace } => {
                        !safe_config(config, &clean)
                            || replace.as_ref().is_some_and(|id| !clean(id.as_str()))
                    }
                    IncidentChange::Remove { id } => !clean(id.as_str()),
                }
        })
    {
        return Err(CallError::Refused(ApiError::invalid_params(
            None,
            "Check the investigation settings.",
        )));
    }
    let view = if let Some(p) = edit {
        if let IncidentChange::Set { config, replace } = &p.change {
            let v = s.incident_settings(get)?;
            if v.revision != p.revision || v.saved.as_ref().map(|m| &m.id) != replace.as_ref() {
                return Err(conflict());
            }
            // The existing picker and the incoming config will both be in
            // the answer. Reject an unsafe choice set before committing.
            if v.source != IncidentSourceState::Ready || !safe_choices(&v, &clean) {
                return Err(unavailable());
            }
            published(s, registry, &v, Some(config))?;
        }
        // Removal depends only on V38's revision and exact mapping id. The
        // old config may have become private or its registrations retired.
        let after = commit(s, p, now(), registry.links().changes(), executor)?;
        p.check_result(&after)
            .map_err(|_| CallError::Refused(internal()))?;
        after
    } else {
        let v = s.incident_settings(get)?;
        get.check_result(&v)
            .map_err(|_| CallError::Refused(internal()))?;
        if v.source == IncidentSourceState::Ready {
            published(s, registry, &v, None)?;
        }
        v
    };
    // Re-sample live credentials after the store call. Generated fields and
    // choices must also be safe to return. Never substitute a masked value.
    let clean = fields(supervisor);
    if !clean(view.bridge.as_str())
        || !clean(view.revision.as_str())
        || !safe_choices(&view, &clean)
        || view
            .saved
            .as_ref()
            .is_some_and(|m| !clean(m.id.as_str()) || !safe_config(&m.config, &clean))
    {
        // An edit reaching this point has committed. The app must reload
        // to reconcile the result, even when we cannot disclose it.
        return Err(if edit.is_some() {
            CallError::Refused(internal())
        } else {
            unavailable()
        });
    }
    Ok(view)
}

fn fields(supervisor: &Supervisor) -> impl Fn(&str) -> bool + use<> {
    let secret = supervisor.live_secret_check();
    move |s| !secret(s) && !s.contains("armb_[redacted]") && mask_all(s) == s
}

fn safe_choices(v: &IncidentSettings, clean: &impl Fn(&str) -> bool) -> bool {
    v.scopes.iter().all(|s| clean(s.as_str())) && v.channels.iter().all(|c| safe_channel(c, clean))
}

fn safe_channel(c: &IncidentChannel, clean: &impl Fn(&str) -> bool) -> bool {
    [
        c.bridge.as_str(),
        c.scope.as_str(),
        c.account.as_str(),
        c.to.as_str(),
    ]
    .into_iter()
    .all(clean)
}

fn safe_config(c: &IncidentConfig, clean: &impl Fn(&str) -> bool) -> bool {
    [
        c.scope.as_str(),
        c.subject.as_str(),
        c.query.as_str(),
        c.metric.as_str(),
        c.unit.as_str(),
    ]
    .into_iter()
    .all(clean)
        && c.channel.as_ref().is_none_or(|ch| safe_channel(ch, clean))
}

// A read may describe the saved choices after restart. A Set needs a fresh
// hello for its source and selected destination. Even an unselected sender
// must not be advertised beside an older published identity.
fn published(
    s: &Store,
    registry: &Registry,
    v: &IncidentSettings,
    set: Option<&IncidentConfig>,
) -> Result<(), CallError> {
    let mut ids = BTreeSet::from([&v.bridge]);
    ids.extend(v.channels.iter().map(|c| &c.bridge));
    // The store returns both lists in bridge id order. Walk each just once
    // even when the picker includes hundreds of distinct registrations.
    let mut registrations = s.bridges()?.into_iter();
    let mut hellos = s.hellos()?.into_iter();
    for id in ids {
        let reg = registrations
            .find(|r| &r.id == id)
            .ok_or_else(unavailable)?;
        let bridge = registry.get(id).ok_or_else(unavailable)?;
        if bridge.registration != reg || reg.removing {
            return Err(unavailable());
        }
        let fresh = set.is_some_and(|config| {
            id == &v.bridge || config.channel.as_ref().is_some_and(|c| &c.bridge == id)
        });
        let known = if fresh {
            if bridge.error.is_some() {
                return Err(unavailable());
            }
            registry.links().review_hello(&reg)
        } else {
            registry.links().known(id)
        }
        .ok_or_else(unavailable)?;
        let row = hellos.find(|r| &r.bridge == id).ok_or_else(unavailable)?;
        if !facts_match(&known, &row)
            || known.state != row.hello.state
            || known.base_url != row.hello.base_url
            || matches!(&reg.mode, Mode::Url(url) if url.endpoint("") != known.base_url.endpoint(""))
        {
            return Err(unavailable());
        }
    }
    Ok(())
}
