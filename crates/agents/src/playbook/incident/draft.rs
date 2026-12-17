//! Prepare a local post from a checked search. Neither the alert nor its
//! results can supply a route, instruction, free-form post or chart label.

use std::num::NonZeroU64;

use armageddon_proto::{
    BridgeId, BridgeState, EventId, Hello, OpaqueId, Ref, RequestId, ScanStatus, ScopeId,
    StandardActionKind, StandardEventKind, Timestamp, Window,
    events::Severity,
    local_api::{
        coverage::ScopeHealth,
        ids::SessionId,
        proposals::{AgentRole, Context, Packet, Provenance, Source},
    },
    payloads::MessageSend,
};
use serde_json::Number;

use super::{CheckedSearch, Incident, Mask, Report, Sample, SeriesSpec, State, clean};

/// Project settings bind one saved search to one explicitly chosen channel.
/// The revision changes on *any* change to the series or destination.
#[derive(Clone, PartialEq, Eq)]
pub struct SavedSearch {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub subject: Ref,
    pub scope: ScopeId,
}

#[derive(Clone, Copy)]
pub enum Unit {
    Milliseconds,
    Percent,
}

impl Unit {
    fn label(self) -> &'static str {
        match self {
            Self::Milliseconds => "ms",
            Self::Percent => "%",
        }
    }
}

/// The caller supplies the exact authorized plan, including a trusted
/// display name for the metric. The unit applies only to query samples.
#[derive(Clone, Copy)]
pub struct SavedSeries<'a> {
    pub source: &'a SavedSearch,
    pub revision: NonZeroU64,
    pub unit: Unit,
    pub spec: SeriesSpec<'a>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Channel {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub account: OpaqueId,
    pub scope: ScopeId,
    pub to: Ref,
}

#[derive(Clone, Copy)]
pub struct ConfiguredRoute<'a> {
    pub source: &'a SavedSearch,
    pub revision: NonZeroU64,
    pub channel: &'a Channel,
}

/// Current, non-removing bridge and its accepted hello from the writer.
#[derive(Clone, Copy)]
pub struct Destination<'a> {
    pub bridge: &'a BridgeId,
    pub registration: &'a [u8; 16],
    pub enabled: bool,
    pub hello: &'a Hello,
}

/// Private inputs to a later writer recheck. Keep these out of the payload
/// and re-read the exact request membership, trigger and current coverage.
pub struct DraftBasis {
    pub source: SavedSearch,
    pub trigger: EventId,
    pub revision: u32,
    pub kind: StandardEventKind,
    pub severity: Option<Severity>,
    pub occurred_at: Timestamp,
    pub revised_at: Timestamp,
    pub value: Number,
    pub threshold: Option<Number>,
    pub mapping_revision: NonZeroU64,
    pub channel: Channel,
    pub session: SessionId,
    pub request: RequestId,
    pub searched_at: Timestamp,
    pub outcome_at: Timestamp,
    pub received_at: Timestamp,
    pub span_seconds: u32,
    pub window: Window,
    pub samples: Vec<Sample>,
    pub at_limit: bool,
}

pub struct IncidentDraft {
    pub basis: DraftBasis,
    pub payload: MessageSend,
    pub packet: Packet,
    pub context: Context,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DraftError {
    #[error("The original alert or saved search is no longer current.")]
    Changed,
    #[error("The configured channel could not be verified.")]
    Destination,
    #[error("There is insufficient scan evidence for this alert.")]
    Coverage,
    #[error("The search did not establish a usable series for this alert.")]
    Series,
    #[error("The post cannot be shown safely in full.")]
    Text,
}

fn check_channel(
    channel: &Channel,
    current: Destination<'_>,
    mask: Mask,
) -> Result<(), DraftError> {
    let hello = current.hello;
    let id = channel.to.key();
    if !current.enabled
        || current.bridge != &channel.bridge
        || current.registration != &channel.registration
        || hello.system.as_str() != "slack"
        || hello.state != BridgeState::Ok
        || !hello.check().is_empty()
        || hello.account.as_ref().map(|a| &a.id) != Some(&channel.account)
        || !hello
            .action_kinds
            .iter()
            .any(|a| a.kind == StandardActionKind::MessageSend)
        || channel.to.system() != "slack"
        || channel.to.ref_type() != "channel"
        || !clean(channel.to.as_str(), mask)
        || !clean(channel.bridge.as_str(), mask)
        || !clean(channel.account.as_str(), mask)
        || !id.starts_with(['C', 'G'])
        || id.len() < 2
        || !id
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        || channel.scope.as_str().strip_prefix("channel:") != Some(id)
        || !hello
            .scopes
            .iter()
            .any(|s| s.id == channel.scope && s.kind == "channel")
    {
        return Err(DraftError::Destination);
    }
    Ok(())
}

fn when(at: Timestamp) -> String {
    let utc = at.to_string().replace('T', " ");
    let utc = utc.trim_end_matches('Z');
    format!("{} UTC", utc.strip_suffix(":00").unwrap_or(utc))
}

// Keep exactly the number supplied. Refuse exponent notation, signs, and
// values too large or precise to show reliably on the preview's f64 axis.
fn decimal(value: &Number, mask: Mask) -> Result<String, DraftError> {
    let text = value.to_string();
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if whole.len() > 9
        || fraction.len() > 6
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        || !clean(&text, mask)
    {
        return Err(DraftError::Series);
    }
    Ok(text.strip_suffix(".0").unwrap_or(&text).to_owned())
}

fn qualifications(report: &Report<'_>, limit: u32) -> Result<String, DraftError> {
    let i = report.incident;
    let mut words = Vec::new();
    let mut observed = false;
    for scan in i.scans() {
        let from = scan.window.from().max(report.window.from());
        let to = scan.window.to();
        if to <= from {
            continue;
        }
        if scan.window.contains(i.alert().at) {
            observed = matches!(
                scan.status,
                Some(ScanStatus::Complete | ScanStatus::Partial)
            );
        }
        let status = match scan.status {
            Some(ScanStatus::Complete) => continue,
            Some(ScanStatus::Partial) => "Partial scan coverage",
            Some(ScanStatus::Failed) => "Scans failed",
            None => "No scan data",
        };
        if words.len() >= 3 {
            return Err(DraftError::Coverage);
        }
        words.push(format!("{status} from {} to {}.", when(from), when(to)));
    }
    if !observed || i.health() == ScopeHealth::Broken {
        return Err(DraftError::Coverage);
    }
    if let ScopeHealth::Stale { since } = i.health() {
        words.push(format!(
            "Scan coverage has been stale since {}.",
            when(since)
        ));
    }
    if report.at_limit {
        words.push(format!(
            "The search reached its limit of {limit} results. Other results may be missing."
        ));
    }
    Ok(words.join(" "))
}

/// Purely local. The caller checks current settings, Investigator authority
/// and first resolution before supplying these snapshots. Never accept an
/// externally assembled Report or use the destination from an event.
pub fn draft(
    current: &Incident,
    search: CheckedSearch<'_>,
    series: SavedSeries<'_>,
    route: ConfiguredRoute<'_>,
    destination: Destination<'_>,
) -> Result<IncidentDraft, DraftError> {
    let source = series.source;
    let spec = series.spec;
    let mask = current.mask;
    if !matches!(current.state(), State::Observed)
        || !matches!(spec.trigger.state(), State::Observed)
        || &source.bridge != current.bridge()
        || &source.registration != current.registration()
        || &source.subject != current.subject()
        || &source.scope != current.scope()
        || route.source != source
        || route.revision != series.revision
        || route.channel.bridge == source.bridge
    {
        return Err(DraftError::Changed);
    }
    check_channel(route.channel, destination, mask)?;
    if spec.unit != series.unit.label()
        || spec.metric.len() > 48
        || !spec.metric.starts_with(|c: char| c.is_ascii_alphabetic())
        || spec.metric.trim() != spec.metric
        || !spec
            .metric
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
    {
        return Err(DraftError::Series);
    }
    let report = current
        .with_search(search, spec)
        .map_err(|_| DraftError::Series)?;
    let alert = current.alert();
    let value = alert.value.as_ref().ok_or(DraftError::Series)?;
    let mut facts = format!("value {}", decimal(value, mask)?);
    if let Some(threshold) = &alert.threshold {
        facts.push_str(&format!(", threshold {}", decimal(threshold, mask)?));
    }
    let first = report.samples.first().ok_or(DraftError::Series)?;
    let last = report.samples.last().ok_or(DraftError::Series)?;
    if first.point.at > alert.at || last.point.at < alert.at {
        return Err(DraftError::Series);
    }
    for p in report.samples.iter().map(|s| &s.point) {
        decimal(&p.value, mask)?;
        if (matches!(series.unit, Unit::Percent) && p.value.as_f64().is_none_or(|v| v > 100.))
            || (p.at == alert.at && p.value.as_f64() != value.as_f64())
        {
            return Err(DraftError::Series);
        }
    }
    let coverage = qualifications(&report, spec.limit)?;
    let unknown = "Current status is unknown.";
    let risk = format!("{unknown} {coverage}").trim_end().to_owned();
    let chart = report.chart.ok_or(DraftError::Series)?;
    let why_now = format!("Splunk reported an alert at {}", when(alert.at));
    let suffix = match series.unit {
        Unit::Milliseconds => " ms",
        Unit::Percent => "%",
    };
    let measurements = format!(
        "measured {}{suffix} at {} and {}{suffix} at {}.",
        decimal(&first.point.value, mask)?,
        when(first.point.at),
        decimal(&last.point.value, mask)?,
        when(last.point.at)
    );
    // The first sentence supplies the UTC date. Keep dates on every
    // timestamp across midnight and in the stand-alone packet notes.
    let mut details = format!("{measurements} {coverage}");
    let day = |at: Timestamp| at.as_jiff().as_second().div_euclid(86_400);
    if day(report.window.from()) == day(current.as_of()) {
        let date = alert.at.as_jiff().strftime("%Y-%m-%d ").to_string();
        details = details.replace(&date, "");
    }
    let text = format!(
        "{why_now} ({facts}). {unknown} Samples for {} {}",
        report.metric,
        details.trim_end()
    );
    let range = format!(
        "{} samples from {} to {}",
        report.samples.len(),
        when(first.point.at),
        when(last.point.at)
    );
    if text.len() > 800
        || ![
            &text,
            &why_now,
            &facts,
            &measurements,
            &range,
            &risk,
            &details,
        ]
        .iter()
        .all(|s| clean(s, mask))
    {
        return Err(DraftError::Text);
    }
    let payload = MessageSend {
        to: route.channel.to.clone(),
        text: text.try_into().map_err(|_| DraftError::Text)?,
        text_format: None,
    };
    let cite = |label: String, note: String, at| Source {
        bridge: Some(source.bridge.clone()),
        r#ref: Some(source.subject.clone()),
        label,
        note: Some(note),
        at: Some(at),
        url: None,
    };
    let packet = Packet {
        why_now,
        summary: None,
        sources: vec![
            cite("Splunk alert".into(), facts, alert.at),
            cite(report.metric, range, report.outcome_at),
        ],
        checked: Vec::new(),
        risk: Some(risk),
        alternatives: Vec::new(),
        provenance: Provenance::Agent {
            role: AgentRole::Investigator,
            session: report.session.clone(),
        },
        prepared_at: current.as_of(),
        finding: None,
    };
    let context = Context {
        charts: vec![chart],
        ..Context::default()
    };
    packet.check().map_err(|_| DraftError::Text)?;
    context.check().map_err(|_| DraftError::Series)?;
    Ok(IncidentDraft {
        basis: DraftBasis {
            source: source.clone(),
            trigger: alert.event.clone(),
            revision: alert.revision,
            kind: alert.kind,
            severity: alert.severity,
            occurred_at: alert.at,
            revised_at: alert.revised_at,
            value: value.clone(),
            threshold: alert.threshold.clone(),
            mapping_revision: series.revision,
            channel: route.channel.clone(),
            session: report.session,
            request: report.request,
            searched_at: report.searched_at,
            outcome_at: report.outcome_at,
            received_at: report.received_at,
            span_seconds: report.span_seconds,
            window: report.window,
            samples: report.samples,
            at_limit: report.at_limit,
        },
        payload,
        packet,
        context,
    })
}
