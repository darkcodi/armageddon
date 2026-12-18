//! The host's consumed search grant is the only source of a report or
//! proposed post. The writer supplies the current observed incident, core
//! supplies the first settled membership and the checked channel.
use super::super::settlement_snapshot;
use super::{Guard, job, transport::Binding};
use armageddon_agents::playbook::incident::{
    Change, CheckedSearch, Destination, DraftError, IncidentDraft, Report, Sample, oncall_pin,
};
use armageddon_core::store::{
    IncidentBasis, IncidentCard, IncidentDestination, IncidentPublication, IncidentReceipt,
    IncidentReport, IncidentSample,
};
use armageddon_proto::{Timestamp, local_api::agents::incident::IncidentChannel};

fn samples(rows: Vec<Sample>) -> Vec<IncidentSample> {
    rows.into_iter()
        .map(|s| IncidentSample {
            event: s.event,
            revision: s.revision,
            point: s.point,
        })
        .collect()
}

fn report(r: Report<'_>) -> IncidentReport {
    IncidentReport {
        session: r.session,
        request: r.request,
        window: r.window,
        searched_at: r.searched_at,
        outcome_at: r.outcome_at,
        received_at: r.received_at,
        metric: r.metric,
        unit: r.unit,
        span_seconds: r.span_seconds,
        samples: samples(r.samples),
        at_limit: r.at_limit,
        chart: r.chart,
    }
}

fn card(d: IncidentDraft) -> IncidentCard {
    let b = d.basis;
    IncidentCard {
        payload: d.payload,
        packet: d.packet,
        context: d.context,
        basis: IncidentBasis {
            bridge: b.source.bridge,
            registration: b.source.registration,
            subject: b.source.subject,
            scope: b.source.scope,
            trigger: b.trigger,
            revision: b.revision,
            kind: b.kind,
            severity: b.severity,
            occurred_at: b.occurred_at,
            revised_at: b.revised_at,
            value: b.value,
            threshold: b.threshold,
            mapping_revision: b.mapping_revision,
            channel: IncidentChannel {
                bridge: b.channel.bridge,
                account: b.channel.account,
                scope: b.channel.scope,
                to: b.channel.to,
            },
            channel_registration: b.channel.registration,
            session: b.session,
            request: b.request,
            searched_at: b.searched_at,
            outcome_at: b.outcome_at,
            received_at: b.received_at,
            span_seconds: b.span_seconds,
            window: b.window,
            samples: samples(b.samples),
            at_limit: b.at_limit,
        },
    }
}

fn publication(
    d: job::Dispatch,
    guard: &Guard<'_>,
    r: &IncidentReceipt,
    to: Option<&IncidentDestination>,
    now: Timestamp,
) -> Option<IncidentPublication> {
    let g = &r.grant;
    if !Binding::of(&d).matches(g) || !guard.permits(&g.evidence) {
        return None;
    }
    let view = settlement_snapshot(&d.run().claim, r, now)?;
    let hits: Vec<_> = r
        .hits
        .iter()
        .map(|row| Change {
            registration: &g.claim.registration,
            row,
        })
        .collect();
    let checked = CheckedSearch {
        bridge: &g.claim.key.bridge,
        registration: &g.claim.registration,
        session: &g.claim.session,
        call: &g.call,
        outcome: &r.outcome,
        started_at: g.started_at,
        received_at: r.received_at,
        hits: &hits,
    };
    let dest = to.map(|target| Destination {
        bridge: &target.bridge,
        registration: &target.registration,
        enabled: target.enabled,
        hello: &target.hello,
    });
    let result = d.settle(&view, checked, dest)?;
    // Only a lost binding invalidates completion. A missing destination
    // (the channel unavailable on the same route, which core settles
    // without one), a lack of chartable samples or an unsafe draft must
    // not erase a verified observation: the report stays with no card.
    let draft = match result.draft {
        Some(Ok(d)) if guard.clean(d.payload.text.as_str()) => Some(card(d)),
        Some(Err(DraftError::Changed)) => return None,
        _ => None,
    };
    let pin = g
        .evidence
        .mapping
        .as_ref()
        .and_then(|m| oncall_pin(&result.report, &m.id, &g.claim.workstream));
    Some(IncidentPublication {
        report: report(result.report),
        draft,
        pin,
    })
}

pub(super) fn finish(
    s: &mut super::Store,
    changes: &super::Changes,
    access: &super::Access,
    carry: &dyn crate::executor::Carry,
    now: Timestamp,
    f: armageddon_core::store::IncidentFinish,
    d: job::Dispatch,
) -> Result<(), super::AgentsError> {
    use crate::{changes::Queued, payload::Payloads};
    use armageddon_proto::local_api::{NoticeKind, StateName, proposals::GetProposal};
    let guard = access.guard(s)?;
    let check = Payloads::new(access.links().ok_or_else(super::invalid)?.clone());
    let done = s.finish_incident(&f, check.as_ref(), now, |r, to| {
        publication(d, &guard, r, to, now)
    })?;
    // All changes were committed together. No host acknowledgement or
    // second store job stands between this commit and its notifications.
    if let Some(saved) = done.saved {
        changes.session(&saved.asks);
        for e in done.entries {
            changes.entry(&f.claim.session, e);
        }
        if let Some(id) = done.proposal {
            changes.proposals();
            if s.proposal(&GetProposal { id: id.clone() })
                .is_ok_and(|p| p.brief.state.name() == StateName::CountingDown)
            {
                changes.notice(Queued {
                    at: now,
                    what: NoticeKind::CountdownStarted,
                    proposal: id,
                });
            }
        }
        if done.executed != Default::default() {
            carry.carry(done.executed);
        }
        changes.pins(saved.pins);
    }
    Ok(())
}
