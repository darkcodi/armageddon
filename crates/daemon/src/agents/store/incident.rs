//! Pure conversion of one current, confirmed V39 evidence row. Core owns
//! the registration, mapping id and generation checks inside the writer.
//! No lookup, clock sampling, request allocation or permission decision here.

use armageddon_agents::{
    host::{HostSessionId, incident as job},
    playbook::incident::{Change, Channel, Incident, SavedSearch, State, Trigger, Unit, observe},
};
use armageddon_core::{store::IncidentEvidence, token::mask_all};
use armageddon_proto::{
    RequestId, ScanStatus, Timestamp, Window,
    local_api::{
        AgentRole,
        agents::{
            incident::{IncidentUnit, MAX_WINDOW_SECONDS},
            settings::PutAgentSettings,
        },
    },
    text::is_escaped,
};

mod record;
mod writer;
pub(super) use writer::{Permission, Writer, permission, session};
#[cfg(test)]
mod transport_tests;
#[cfg(test)]
mod writer_tests;

#[cfg(test)]
mod tests;

// Never treat an incomplete or mismatched mapping as permission to fall
// back to an observation. The typed config already bounds query and metric.
fn mapping_matches(e: &IncidentEvidence) -> bool {
    let Some(m) = &e.mapping else { return true };
    // A Ref alone does not enforce the saved-search app/name grammar.
    if m.config.subject != e.key.subject
        || m.config.scope != e.scope
        || !m
            .config
            .subject
            .key()
            .split_once('/')
            .is_some_and(|(app, name)| !app.is_empty() && !name.is_empty() && !name.contains('/'))
    {
        return false;
    }
    match (&m.config.channel, m.channel_registration) {
        (None, None) => true,
        (Some(c), Some(_)) => {
            let account = c.account.as_str();
            let id = c.to.key();
            c.bridge != e.key.bridge
                && !account.trim().is_empty()
                && !account.chars().any(is_escaped)
                && !account.contains("armb_[redacted]")
                && mask_all(account) == account
                && c.to.system() == "slack"
                && c.to.ref_type() == "channel"
                && c.scope.as_str().strip_prefix("channel:") == Some(id)
                && id.starts_with(['C', 'G'])
                && id.len() >= 2
                && id
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        }
        _ => false,
    }
}

fn current(key: &job::IncidentKey, e: &IncidentEvidence, at: Timestamp) -> Option<Incident> {
    let start = at.as_jiff().as_nanosecond() - i128::from(MAX_WINDOW_SECONDS) * 1_000_000_000;
    let alert = &e.trigger.event;
    if key.generation == 0
        || key.generation != e.key.generation
        || key.bridge != e.key.bridge
        || key.subject != e.key.subject
        || e.trigger.revision != 1
        || alert.edited_at.is_some()
        || alert.occurred_at.as_jiff().as_nanosecond() <= start
        || e.coverage_from.as_jiff().as_nanosecond()
            != start.max(e.watched_since.as_jiff().as_nanosecond())
        || e.coverage
            .last_report
            .as_ref()
            .is_none_or(|r| r.received_at > at)
        || e.coverage.events == 0
        || e.coverage.late > e.coverage.events
        || !mapping_matches(e)
    {
        return None;
    }
    PutAgentSettings {
        settings: e.settings.clone(),
    }
    .check()
    .ok()?;
    let change = |row| Change {
        registration: &e.registration,
        row,
    };
    let trigger = Trigger {
        bridge: &key.bridge,
        registration: &e.registration,
        scope: &e.scope,
        subject: &key.subject,
        watched_since: e.watched_since,
        coverage_from: e.coverage_from,
        // V39 selects only unanswered incoming alerts at cursor commit.
        answered: false,
        change: change(&e.trigger),
    };
    let changes: Vec<_> = e.changes.iter().map(change).collect();
    let incident = observe(trigger, &changes, &e.coverage, at, mask_all).ok()?;
    // V39 includes even the uncovered tail, so the evidence must end at the
    // caller's time: an older page cannot pass. The tail is shown as unscanned
    // only once the next scan is due; every other gap always is.
    let scans = incident.scans();
    let scanned_until = scans
        .iter()
        .rev()
        .find(|s| s.status.is_some())
        .map_or(e.coverage_from, |s| s.window.to());
    let tail = (scanned_until < at)
        .then(|| Window::new(scanned_until, at).ok())
        .flatten();
    let shown = e
        .coverage
        .gaps
        .iter()
        .copied()
        .filter(|g| Some(*g) != tail || e.coverage.unscanned_tail(scanned_until, at));
    (incident.state() == &State::Observed
        && tail.is_none_or(|t| e.coverage.gaps.last() == Some(&t))
        && scans
            .iter()
            .filter(|s| s.status.is_none())
            .map(|s| s.window)
            .eq(shown)
        && scans.iter().any(|s| {
            matches!(s.status, Some(ScanStatus::Complete | ScanStatus::Partial))
                && s.window.contains(alert.occurred_at)
        }))
    .then_some(incident)
}

fn source(i: &Incident) -> SavedSearch {
    SavedSearch {
        bridge: i.bridge().clone(),
        registration: *i.registration(),
        subject: i.subject().clone(),
        scope: i.scope().clone(),
    }
}

/// Build the host's identity only. The writer is responsible for recording it.
pub(super) fn claim(
    key: job::IncidentKey,
    candidate: job::Candidate,
    evidence: &IncidentEvidence,
    at: Timestamp,
) -> Option<job::Claim> {
    let current = current(&key, evidence, at)?;
    let settings = &evidence.settings;
    if candidate.at > at
        || candidate.at < current.alert().at
        || candidate.at < current.alert().revised_at
        || candidate.role.at_once == 0
        || !settings
            .roles
            .iter()
            .filter(|r| r.role == AgentRole::Investigator)
            .eq([&candidate.role])
    {
        return None;
    }
    Some(job::Claim {
        key,
        candidate,
        workstream: evidence.workstream.clone(),
        source: source(&current),
        alert: current.alert().clone(),
        settings_revision: settings.revision,
        mapping_revision: evidence.mapping.as_ref().map(|m| m.revision),
    })
}

/// Rebuild from fresh evidence. Claim::matches checks the stored owner,
/// observation, settings and source but has no generation field in Snapshot.
pub(super) fn snapshot(
    claim: &job::Claim,
    evidence: &IncidentEvidence,
    at: Timestamp,
    session: HostSessionId,
    request: RequestId,
    deadline: Timestamp,
) -> Option<job::Snapshot> {
    if deadline <= at {
        return None;
    }
    rebuild(claim, evidence, at, session, request, deadline)
}

/// Only a frozen first receipt can outlive its delivery deadline. Keep the
/// original request and deadline in the plan, but observe coverage and
/// the watched source at completion time, never at the old receipt time.
fn settlement_snapshot(
    claim: &job::Claim,
    read: &armageddon_core::store::IncidentReceipt,
    now: Timestamp,
) -> Option<job::Snapshot> {
    let g = &read.grant;
    if g.now != now
        || g.started_at > read.received_at
        || read.received_at > now
        || read.received_at >= g.call.deadline
    {
        return None;
    }
    rebuild(
        claim,
        &g.evidence,
        now,
        g.claim.session.clone(),
        g.call.request_id.clone(),
        g.call.deadline,
    )
}

fn rebuild(
    claim: &job::Claim,
    evidence: &IncidentEvidence,
    at: Timestamp,
    session: HostSessionId,
    request: RequestId,
    deadline: Timestamp,
) -> Option<job::Snapshot> {
    let current = current(&claim.key, evidence, at)?;
    let search =
        evidence.mapping.as_ref().map(|m| job::Search {
            revision: m.revision,
            source: source(&current),
            query: m.config.query.as_str().to_owned(),
            metric: m.config.metric.as_str().to_owned(),
            unit: match m.config.unit {
                IncidentUnit::Milliseconds => Unit::Milliseconds,
                IncidentUnit::Percent => Unit::Percent,
            },
            channel: m.config.channel.clone().zip(m.channel_registration).map(
                |(c, registration)| Channel {
                    bridge: c.bridge,
                    registration,
                    account: c.account,
                    scope: c.scope,
                    to: c.to,
                },
            ),
            request,
            deadline,
        });
    let view = job::Snapshot {
        session,
        workstream: evidence.workstream.clone(),
        current,
        settings: evidence.settings.clone(),
        search,
    };
    claim.matches(&view).then_some(view)
}
