//! Offline Splunk evidence. An alert is an observation at a time. Its
//! narrative, scan coverage and separately searched samples stay distinct.
//! A local draft requires a configured route. Nothing authorizes a read or send.

mod draft;
mod pin;
pub mod search;
pub use draft::{
    Channel, ConfiguredRoute, Destination, DraftBasis, DraftError, IncidentDraft, SavedSearch,
    SavedSeries, Unit, draft,
};
pub use pin::{oncall_key, oncall_pin};

use std::{borrow::Cow, collections::HashSet};

use armageddon_proto::{
    BridgeId, EventId, FieldValue, Ref, RequestCall, RequestId, RequestOutcome, ScanStatus,
    ScopeId, StandardEventKind as Kind, StandardRequestKind, Timestamp, Window,
    events::Severity,
    local_api::{
        bounds::{MAX_LABEL_CHARS, MAX_UNIT_CHARS},
        coverage::{ScopeCoverage, ScopeHealth},
        events::FoundEvent,
        ids::SessionId,
        proposals::{Chart, Point},
    },
    requests::RequestStatus,
};
use serde_json::Number;

use crate::{
    prompt::is_escaped,
    triage::{Playbook, Ruled, TriageEvent, rule},
};

pub type Mask = fn(&str) -> Cow<'_, str>;
const MAX_CHANGES: usize = 100;
const MAX_SEGMENTS: usize = 512;
const MAX_HITS: usize = 100;
const MAX_QUERY_BYTES: usize = 4096;
const SECOND_NS: i128 = 1_000_000_000;
const MAX_WINDOW_NS: i128 = 86_400 * SECOND_NS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The alert does not match a current investigation.")]
    Trigger,
    #[error("The incident history is inconsistent.")]
    History,
    #[error("The scan coverage does not match the investigation.")]
    Coverage,
    #[error("The checked search does not match this investigation.")]
    Search,
    #[error("The sample evidence is inconsistent.")]
    Sample,
    #[error("The incident evidence exceeds its limit.")]
    Limit,
}

/// A current row with the registration that supplied it. Event ids alone
/// do not identify evidence across bridges or replacements.
#[derive(Clone, Copy)]
pub struct Change<'a> {
    pub registration: &'a [u8],
    pub row: &'a FoundEvent,
}

/// The trusted active, watched source, plus the current alert being checked.
/// Request a coverage timeline starting at coverage_from and ending at now.
pub struct Trigger<'a> {
    pub bridge: &'a BridgeId,
    pub registration: &'a [u8; 16],
    pub scope: &'a ScopeId,
    pub subject: &'a Ref,
    pub watched_since: Timestamp,
    pub coverage_from: Timestamp,
    pub answered: bool,
    pub change: Change<'a>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Observation {
    pub event: EventId,
    pub revision: u32,
    pub revised_at: Timestamp,
    pub kind: Kind,
    pub at: Timestamp,
    pub severity: Option<Severity>,
    /// The alert has no typed unit. Its text is a separate source statement.
    pub value: Option<Number>,
    pub threshold: Option<Number>,
    /// The source's words only. Never parse numbers, commands or causes from them.
    pub reported: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum State {
    /// No later transition supplied. Does not assert the alert is still firing.
    Observed,
    Resolved(Observation),
    Superseded(Observation),
}

/// A half-open interval. None means no scan evidence for this interval.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub window: Window,
    pub status: Option<ScanStatus>,
}

pub struct Incident {
    bridge: BridgeId,
    registration: [u8; 16],
    scope: ScopeId,
    subject: Ref,
    alert: Observation,
    state: State,
    now: Timestamp,
    from: Timestamp,
    health: ScopeHealth,
    complete_until: Option<Timestamp>,
    scans: Vec<Span>,
    mask: Mask,
}

fn clean(text: &str, mask: Mask) -> bool {
    !text.trim().is_empty() && !text.chars().any(is_escaped) && mask(text) == text
}

impl Change<'_> {
    fn matches(
        &self,
        bridge: &BridgeId,
        registration: &[u8; 16],
        scope: &ScopeId,
        subject: &Ref,
        now: Timestamp,
        mask: Mask,
    ) -> bool {
        let row = self.row;
        let e = &row.event;
        self.registration == registration
            && &row.bridge == bridge
            && row.revision > 0
            && row.observed_at <= now
            && row.received_at <= row.revised_at
            && row.revised_at <= now
            && e.occurred_at <= now
            && e.edited_at
                .is_none_or(|at| at >= e.occurred_at && at <= now)
            && !e.deleted
            && !e.truncated
            && e.id.system() == "splunk"
            && clean(e.id.as_str(), mask)
            && &e.subject == subject
            && e.scope.as_ref() == Some(scope)
    }

    fn observation(
        &self,
        trigger: &Trigger<'_>,
        now: Timestamp,
        mask: Mask,
    ) -> Option<Observation> {
        let e = &self.row.event;
        if !self.matches(
            trigger.bridge,
            trigger.registration,
            trigger.scope,
            trigger.subject,
            now,
            mask,
        ) || e.occurred_at < trigger.watched_since
            || e.request_id.is_some()
            || e.actor.as_ref().is_some_and(|a| a.is_me)
        {
            return None;
        }
        let kind = e.kind.standard()?;
        if !matches!(
            kind,
            Kind::AlertFired | Kind::AlertResolved | Kind::QueryThresholdBreached
        ) {
            return None;
        }
        let fields = e.fields.operations().ok()?;
        // Omit rather than truncate a source statement or expose raw fields.
        let reported = e
            .text
            .as_ref()
            .map(|t| t.as_str())
            .filter(|s| s.len() <= 4096 && clean(s, mask))
            .map(str::to_owned);
        Some(Observation {
            event: e.id.clone(),
            revision: self.row.revision,
            revised_at: self.row.revised_at,
            kind,
            at: e.occurred_at,
            severity: fields.severity,
            value: fields.value,
            threshold: fields.threshold,
            reported,
        })
    }
}

/// Supply the bounded set of current alert transitions for the same saved
/// search, excluding the trigger. The caller must supply coverage from that
/// same registration. Never truncate history to infer the state of an episode.
pub fn observe(
    trigger: Trigger<'_>,
    changes: &[Change<'_>],
    coverage: &ScopeCoverage,
    now: Timestamp,
    mask: Mask,
) -> Result<Incident, Error> {
    if changes.len() > MAX_CHANGES {
        return Err(Error::Limit);
    }
    let alert = trigger
        .change
        .observation(&trigger, now, mask)
        .ok_or(Error::Trigger)?;
    let decision = rule(&TriageEvent {
        answered: trigger.answered,
        ..TriageEvent::new(trigger.change.row.event.clone())
    });
    if trigger.subject.system() != "splunk"
        || trigger.subject.ref_type() != "search"
        || ![
            trigger.bridge.as_str(),
            trigger.scope.as_str(),
            trigger.subject.as_str(),
        ]
        .iter()
        .all(|s| clean(s, mask))
        || !matches!(decision, Ruled::Decided(v) if v.playbook == Some(Playbook::Investigate))
    {
        return Err(Error::Trigger);
    }
    let mut seen = HashSet::from([&trigger.change.row.event.id]);
    let mut times = HashSet::from([alert.at]);
    let mut next: Option<Observation> = None;
    for change in changes {
        let other = change
            .observation(&trigger, now, mask)
            .ok_or(Error::History)?;
        if !seen.insert(&change.row.event.id) || !times.insert(other.at) {
            return Err(Error::History);
        }
        if other.at > alert.at && next.as_ref().is_none_or(|n| other.at < n.at) {
            next = Some(other);
        }
    }
    // A later firing starts a new episode. Its eventual resolution cannot
    // retrospectively resolve this one.
    let state = match next {
        None => State::Observed,
        Some(o) if o.kind == Kind::AlertResolved => State::Resolved(o),
        Some(o) => State::Superseded(o),
    };
    if &coverage.bridge != trigger.bridge
        || &coverage.scope != trigger.scope
        || coverage.health == ScopeHealth::Archived
        || matches!(coverage.health, ScopeHealth::Stale { since } if since > now)
        || trigger.coverage_from >= now
        || trigger.coverage_from > alert.at
        || coverage.complete_until.is_some_and(|t| t > now)
    {
        return Err(Error::Coverage);
    }
    Ok(Incident {
        bridge: trigger.bridge.clone(),
        registration: *trigger.registration,
        scope: trigger.scope.clone(),
        subject: trigger.subject.clone(),
        alert,
        state,
        now,
        from: trigger.coverage_from,
        health: coverage.health,
        complete_until: coverage.complete_until,
        scans: timeline(coverage, trigger.coverage_from, now)?,
        mask,
    })
}

/// The scope summary's gap list may omit the tail of a fresh scope.
/// Derive every uncovered interval from the actual scan segments.
fn timeline(coverage: &ScopeCoverage, from: Timestamp, now: Timestamp) -> Result<Vec<Span>, Error> {
    if coverage.timeline.len() > MAX_SEGMENTS || coverage.gaps.len() > MAX_SEGMENTS + 1 {
        return Err(Error::Limit);
    }
    let mut out = Vec::new();
    let mut cursor = from;
    let mut push = |a, b, status| -> Result<(), Error> {
        out.push(Span {
            window: Window::new(a, b).map_err(|_| Error::Coverage)?,
            status,
        });
        Ok(())
    };
    for s in &coverage.timeline {
        if s.from < cursor || s.from >= s.to || s.to > now {
            return Err(Error::Coverage);
        }
        if s.from > cursor {
            push(cursor, s.from, None)?;
        }
        push(s.from, s.to, Some(s.status))?;
        cursor = s.to;
    }
    let scanned_until = cursor;
    if coverage.unscanned_tail(scanned_until, now) {
        push(cursor, now, None)?;
    }
    // A reported gap must never be displayed as scanned. The tail under its interval is
    // not reported: the next scan simply isn't due.
    let mut spans = out.iter().filter(|s| s.status.is_none()).peekable();
    let mut previous = from;
    for gap in coverage.reported_gaps(scanned_until, now) {
        while spans.peek().is_some_and(|s| s.window.to() <= gap.from()) {
            spans.next();
        }
        if gap.from() < previous
            || gap.from() >= gap.to()
            || spans
                .peek()
                .is_none_or(|s| s.window.from() > gap.from() || s.window.to() < gap.to())
        {
            return Err(Error::Coverage);
        }
        previous = gap.to();
    }
    Ok(out)
}

impl Incident {
    pub fn bridge(&self) -> &BridgeId {
        &self.bridge
    }
    pub fn registration(&self) -> &[u8; 16] {
        &self.registration
    }
    pub fn scope(&self) -> &ScopeId {
        &self.scope
    }
    pub fn subject(&self) -> &Ref {
        &self.subject
    }
    pub fn alert(&self) -> &Observation {
        &self.alert
    }
    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn as_of(&self) -> Timestamp {
        self.now
    }
    pub fn scans(&self) -> &[Span] {
        &self.scans
    }
    pub fn health(&self) -> ScopeHealth {
        self.health
    }
    pub fn complete_until(&self) -> Option<Timestamp> {
        self.complete_until
    }
}

/// Trusted, incident-specific search plan from the daemon. Never take the
/// query, metric, unit or interval from alert prose or a model response.
#[derive(Clone, Copy)]
pub struct SeriesSpec<'a> {
    /// Snapshot used to authorize the search. Duplicate deliveries may change numeric fields
    /// without changing the stored revision.
    pub trigger: &'a Incident,
    pub session: &'a SessionId,
    pub request: &'a RequestId,
    pub query: &'a str,
    pub limit: u32,
    /// Half-open, up to 24 hours, including the alert and ending by dispatch.
    pub window: Window,
    pub metric: &'a str,
    pub unit: &'a str,
    pub span_seconds: u32,
}

/// Caller supplies only the Investigator's authorized call (by current
/// rule or explicit permission) and first resolution, never a late outcome
/// after expiry. Hits are the exact request membership captured by the
/// writer at resolution, including any non-sample alert matches.
#[derive(Clone, Copy)]
pub struct CheckedSearch<'a> {
    pub bridge: &'a BridgeId,
    pub registration: &'a [u8],
    pub session: &'a SessionId,
    pub call: &'a RequestCall,
    pub outcome: &'a RequestOutcome,
    pub started_at: Timestamp,
    pub received_at: Timestamp,
    pub hits: &'a [Change<'a>],
}

pub struct Sample {
    pub event: EventId,
    pub revision: u32,
    pub point: Point,
}

pub struct Report<'a> {
    pub incident: &'a Incident,
    pub session: SessionId,
    pub request: RequestId,
    pub window: Window,
    pub searched_at: Timestamp,
    pub outcome_at: Timestamp,
    pub received_at: Timestamp,
    pub metric: String,
    pub unit: String,
    pub span_seconds: u32,
    pub samples: Vec<Sample>,
    /// True when the bridge returned as many hits as requested. Even a
    /// smaller reply establishes only the samples actually observed.
    pub at_limit: bool,
    /// No line across missing intervals. No threshold or deployment mark
    /// from a different source, and no interpolation of the alert itself.
    pub chart: Option<Chart>,
}

impl Incident {
    fn check_search(&self, read: CheckedSearch<'_>, spec: SeriesSpec<'_>) -> Result<(), Error> {
        let call = read.call;
        let outcome = read.outcome;
        let params = &call.params;
        if read.hits.len() > MAX_HITS || spec.query.len() > MAX_QUERY_BYTES {
            return Err(Error::Limit);
        }
        if self.alert != spec.trigger.alert
            || self.bridge != spec.trigger.bridge
            || self.registration != spec.trigger.registration
            || self.subject != spec.trigger.subject
            || self.scope != spec.trigger.scope
            || read.bridge != &self.bridge
            || read.registration != self.registration
            || read.session != spec.session
            || &call.request_id != spec.request
            || call.kind.standard() != Some(StandardRequestKind::Search)
            || params.len() != 3
            || !clean(spec.query, self.mask)
            || params.get("query").and_then(|v| v.as_str()) != Some(spec.query)
            || params.get("scope").and_then(|v| v.as_str()) != Some(self.scope.as_str())
            || !(1..=MAX_HITS as u32).contains(&spec.limit)
            || params.get("limit").and_then(|v| v.as_u64()) != Some(u64::from(spec.limit))
            || outcome.request_id != call.request_id
            || outcome.status != RequestStatus::Completed
            || outcome.error.is_some()
            || outcome.result.is_some()
            || outcome.events as usize != read.hits.len()
            || outcome.events > spec.limit
            || read.started_at < self.alert.revised_at
            || read.started_at < self.alert.at
            || read.received_at > self.now
            || read.started_at > outcome.at
            || outcome.at > read.received_at
            || read.received_at >= call.deadline
            || spec.window.from() < self.from
            || spec.window.to() > read.started_at
            || !spec.window.contains(self.alert.at)
            || spec.window.to().as_jiff().as_nanosecond()
                - spec.window.from().as_jiff().as_nanosecond()
                > MAX_WINDOW_NS
            || spec.span_seconds == 0
            || spec.metric.chars().count() > MAX_LABEL_CHARS
            || spec.unit.chars().count() > MAX_UNIT_CHARS
            || !clean(spec.metric, self.mask)
            || !clean(spec.unit, self.mask)
        {
            return Err(Error::Search);
        }
        Ok(())
    }

    /// Each sample uses a private v1 convention with a query.result event for this saved search,
    /// occurred_at on the sampling grid starting at window.from(), string
    /// fields metric and unit, integer span_seconds and numeric value.
    pub fn with_search(
        &self,
        read: CheckedSearch<'_>,
        spec: SeriesSpec<'_>,
    ) -> Result<Report<'_>, Error> {
        self.check_search(read, spec)?;
        let mut ids = HashSet::new();
        let mut samples = Vec::new();
        let interval = i128::from(spec.span_seconds) * SECOND_NS;
        let start = spec.window.from().as_jiff().as_nanosecond();
        for hit in read.hits {
            let e = &hit.row.event;
            if !hit.matches(
                &self.bridge,
                &self.registration,
                &self.scope,
                &self.subject,
                read.received_at,
                self.mask,
            ) || e.request_id.as_ref() != Some(spec.request)
                || !ids.insert(&e.id)
            {
                return Err(Error::Sample);
            }
            match e.kind.standard() {
                Some(Kind::AlertFired | Kind::AlertResolved | Kind::QueryThresholdBreached) => {
                    continue;
                }
                Some(Kind::QueryResult) => {}
                _ => return Err(Error::Sample),
            }
            let at = e.occurred_at;
            if e.id == self.alert.event
                || !spec.window.contains(at)
                || (at.as_jiff().as_nanosecond() - start) % interval != 0
                || !matches!(e.fields.get("metric"), Some(FieldValue::String(s)) if s.as_str() == spec.metric)
                || !matches!(e.fields.get("unit"), Some(FieldValue::String(s)) if s.as_str() == spec.unit)
                || !matches!(e.fields.get("span_seconds"), Some(FieldValue::Number(n))
                    if n.as_u64() == Some(u64::from(spec.span_seconds)))
            {
                return Err(Error::Sample);
            }
            let Some(FieldValue::Number(value)) = e.fields.get("value") else {
                return Err(Error::Sample);
            };
            samples.push(Sample {
                event: e.id.clone(),
                revision: hit.row.revision,
                point: Point {
                    at,
                    value: value.clone(),
                },
            });
        }
        samples.sort_by_key(|s| s.point.at);
        let mut contiguous = samples.len() >= 2;
        for (a, b) in samples.iter().zip(samples.iter().skip(1)) {
            let step = b.point.at.as_jiff().as_nanosecond() - a.point.at.as_jiff().as_nanosecond();
            if step == 0 {
                return Err(Error::Sample);
            }
            contiguous &= step == interval;
        }
        let chart = contiguous.then(|| Chart {
            bridge: self.bridge.clone(),
            title: spec.metric.to_owned(),
            unit: Some(spec.unit.to_owned()),
            from: spec.window.from(),
            to: spec.window.to(),
            points: samples.iter().map(|s| s.point.clone()).collect(),
            threshold: None,
            marks: Vec::new(),
        });
        Ok(Report {
            incident: self,
            session: read.session.clone(),
            request: spec.request.clone(),
            window: spec.window,
            searched_at: read.started_at,
            outcome_at: read.outcome.at,
            received_at: read.received_at,
            metric: spec.metric.to_owned(),
            unit: spec.unit.to_owned(),
            span_seconds: spec.span_seconds,
            samples,
            at_limit: read.outcome.events == spec.limit,
            chart,
        })
    }
}
