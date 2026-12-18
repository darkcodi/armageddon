//! Deterministic On-call pin built from a checked Splunk report (M9-pins-oncall).
//!
//! Only the checked series, the triggering alert's time/verified threshold, and the scope's
//! scan coverage enter the pin. Never copies alert prose (`reported`), query syntax, or
//! destinations, never invents deployment marks or root-cause lines, and emits zero pressable
//! blocks.

use armageddon_proto::{
    ScanStatus, Timestamp,
    local_api::{
        IncidentMappingId, WorkstreamId,
        coverage::ScopeHealth,
        pins::{
            Block, BlockId, Chart, ChartStyle, Glyph, List, ListItem, Marker, Point, SetPin, Stat,
        },
    },
};
use serde_json::Number;

use super::{Mask, Report, clean};

/// Key of the On-call pin for one saved search: `oncall.<mapping_id>`, unique per search and
/// always a valid [`BlockId`] (37 ASCII chars).
pub fn oncall_key(mapping: &IncidentMappingId) -> Option<BlockId> {
    BlockId::try_from(format!("oncall.{}", mapping.as_str())).ok()
}

/// Safe decimal formatting matching `draft::decimal` and `incident_post::decimal`: refuses
/// exponent notation, signs, and values too large or precise for the chart's f64 axis.
fn decimal(value: &Number, mask: Mask) -> Option<String> {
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
        return None;
    }
    Some(text.strip_suffix(".0").unwrap_or(&text).to_owned())
}

fn short_time(at: Timestamp, same_day: bool) -> String {
    let full = at.utc_minute();
    if same_day {
        full.split_once(' ')
            .map_or(full.clone(), |(_, t)| t.to_owned())
    } else {
        full
    }
}

fn caveat(report: &Report<'_>) -> Option<&'static str> {
    let i = report.incident;
    match i.health() {
        ScopeHealth::Stale { .. } => return Some("Scan coverage is stale"),
        ScopeHealth::Broken => return Some("Scan coverage is unreliable"),
        ScopeHealth::Fresh | ScopeHealth::Archived => {}
    }
    if i.scans()
        .iter()
        .any(|s| s.window.to() > report.window.from() && s.status == Some(ScanStatus::Failed))
    {
        return Some("Scans failed");
    }
    if i.scans()
        .iter()
        .any(|s| s.window.to() > report.window.from() && s.status == Some(ScanStatus::Partial))
    {
        return Some("Partial scan coverage");
    }
    if i.scans().iter().any(|s| s.status.is_none()) {
        return Some("Scan data has gaps");
    }
    if report.at_limit {
        return Some("Search limit reached");
    }
    None
}

/// Builds the On-call [`SetPin`] for a verified Splunk search report, or `None` when the
/// search did not establish a contiguous chartable series (`report.chart.is_none()`) or any
/// sample/metric fails its display bounds.
pub fn oncall_pin(
    report: &Report<'_>,
    mapping: &IncidentMappingId,
    workstream: &WorkstreamId,
) -> Option<SetPin> {
    // Require the exact contiguous chartable series that the report draws.
    report.chart.as_ref()?;
    let i = report.incident;
    let mask = i.mask;
    let suffix = match report.unit.as_str() {
        "ms" => " ms",
        "%" => "%",
        _ => return None,
    };
    if report.metric.len() > 48
        || !report.metric.starts_with(|c: char| c.is_ascii_alphabetic())
        || report.metric.trim() != report.metric
        || !report
            .metric
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
        || !clean(&report.metric, mask)
    {
        return None;
    }
    let first = report.samples.first()?;
    let last = report.samples.last()?;
    for s in &report.samples {
        decimal(&s.point.value, mask)?;
        if report.unit == "%" && s.point.value.as_f64().is_none_or(|v| v > 100.0) {
            return None;
        }
    }
    let first_val = decimal(&first.point.value, mask)?;
    let last_val = decimal(&last.point.value, mask)?;
    let alert = i.alert();
    let day = |at: Timestamp| at.as_jiff().as_second().div_euclid(86_400);
    let same_day = day(report.window.from()) == day(i.as_of());

    // Only draw the alert's threshold when it is display-safe, in range for %, and consistent
    // with any checked sample that lands on the alert's own timestamp.
    let alert_consistent = report
        .samples
        .iter()
        .find(|s| s.point.at == alert.at)
        .is_none_or(|s| alert.value.as_ref().and_then(Number::as_f64) == s.point.value.as_f64());
    let threshold = alert.threshold.as_ref().filter(|t| {
        alert_consistent
            && decimal(t, mask).is_some()
            && (report.unit != "%" || t.as_f64().is_some_and(|v| v <= 100.0))
    });

    let stat_note = (first_val != last_val).then(|| {
        format!(
            "from {first_val}{suffix} at {}",
            short_time(first.point.at, same_day)
        )
    });
    let stat = Block::Stat {
        stats: vec![Stat {
            label: None,
            value: last_val,
            unit: Some(report.unit.clone()),
            note: stat_note,
        }],
    };
    let chart = Block::Chart(Chart {
        style: ChartStyle::Line,
        unit: Some(report.unit.clone()),
        points: report
            .samples
            .iter()
            .map(|s| Point {
                at: s.point.at,
                value: s.point.value.clone(),
            })
            .collect(),
        guide: Vec::new(),
        threshold: threshold.cloned(),
        marks: Vec::new(),
        accent: None,
        caption: None,
    });
    let alert_line = Block::List(List {
        marker: Marker::Glyph,
        items: vec![ListItem {
            glyph: Some(Glyph::Alert),
            text: format!("Alert observed at {}", short_time(alert.at, same_day)),
            note: caveat(report).map(str::to_owned),
        }],
    });
    let set = SetPin {
        key: oncall_key(mapping)?,
        title: format!("On-call: {}", report.metric),
        workstream: Some(workstream.clone()),
        wide: true,
        until: None,
        blocks: vec![stat, chart, alert_line],
    };
    set.check().ok()?;
    Some(set)
}

#[cfg(test)]
mod tests;
