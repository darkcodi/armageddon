//! Check the deterministic adapter's projection against the writer snapshot.
//! Only the chart and two typed citations belong in proposal context.
pub(super) mod guard;
use super::{
    CallError, PayloadCheck,
    agent::insert_card,
    propose::{go, make_in_scope},
    workstreams,
};
use crate::{
    effects::Executed,
    store::{
        AgentsError, IncidentCard, IncidentPublication, IncidentReceipt, IncidentReport,
        IncidentSample, StoreError, agents::known_session,
    },
};
use armageddon_proto::{
    FieldValue, ScanStatus, Timestamp,
    local_api::{
        ProposalId,
        autonomy::Level,
        coverage::{ScopeCoverage, ScopeHealth},
        dev::{DevContext, DevPropose, Target},
        pins::{
            Block, Chart as PinChart, ChartStyle, Glyph, List, ListItem, Marker, Point as PinPoint,
            SetPin, Stat,
        },
        proposals::{AgentRole, Author, Context, Provenance},
    },
};
use rusqlite::Connection;

pub(in crate::store) struct Published {
    pub words: String,
    pub proposal: Option<ProposalId>,
    pub executed: Executed,
}

fn valid_report(r: &IncidentReceipt, p: &IncidentReport) -> bool {
    let g = &r.grant;
    let Some(m) = &g.evidence.mapping else {
        return false;
    };
    if p.session != g.claim.session
        || p.request != g.call.request_id
        || p.window != g.window
        || p.searched_at != g.started_at
        || p.outcome_at != r.outcome.at
        || p.received_at != r.received_at
        || p.metric != m.config.metric.as_str()
        || p.unit != m.config.unit.as_str()
        || p.span_seconds != 60
        || p.at_limit != (r.outcome.events == 50)
        || p.samples.len() > 50
    {
        return false;
    }
    let mut rows = r
        .hits
        .iter()
        .filter(|e| e.event.kind.as_str() == "query.result")
        .collect::<Vec<_>>();
    rows.sort_by_key(|e| e.event.occurred_at);
    if rows.len()!=p.samples.len() || rows.iter().zip(&p.samples).any(|(h,s)| {
        h.event.id!=s.event || h.revision!=s.revision || h.event.occurred_at!=s.point.at ||
        !matches!(h.event.fields.get("value"), Some(FieldValue::Number(n)) if n==&s.point.value)
    }) {return false;}
    let line = p.samples.len() >= 2
        && p.samples.windows(2).all(|w| {
            w[1].point.at.as_jiff().as_nanosecond() - w[0].point.at.as_jiff().as_nanosecond()
                == 60_000_000_000
        });
    match &p.chart {
        None => !line,
        Some(c) => {
            line && c.bridge == g.claim.key.bridge
                && c.from == g.window.from()
                && c.to == g.window.to()
                && c.title == p.metric
                && c.unit.as_deref() == Some(p.unit.as_str())
                && c.threshold.is_none()
                && c.marks.is_empty()
                && c.points.iter().eq(p.samples.iter().map(|s| &s.point))
        }
    }
}

fn basis(r: &IncidentReceipt, p: &IncidentReport, d: &IncidentCard) -> bool {
    let g = &r.grant;
    let c = &g.claim;
    let a = &c.alert;
    let b = &d.basis;
    let Some(m) = &g.evidence.mapping else {
        return false;
    };
    b.bridge == c.key.bridge
        && b.registration == c.registration
        && b.subject == c.key.subject
        && b.scope == c.scope
        && b.trigger == a.event
        && b.revision == a.revision
        && Some(b.kind) == a.kind.standard()
        && b.severity == a.severity
        && b.occurred_at == a.at
        && b.revised_at == a.revised_at
        && Some(&b.value) == a.value.as_ref()
        && b.threshold == a.threshold
        && b.mapping_revision == m.revision
        && Some(&b.channel) == m.config.channel.as_ref()
        && Some(b.channel_registration) == m.channel_registration
        && b.session == p.session
        && b.request == p.request
        && b.searched_at == p.searched_at
        && b.outcome_at == p.outcome_at
        && b.received_at == p.received_at
        && b.span_seconds == p.span_seconds
        && b.window == p.window
        && b.samples == p.samples
        && b.at_limit == p.at_limit
}

fn safe_number(n: &serde_json::Number) -> bool {
    let repr = n.to_string();
    let (whole, frac) = repr.split_once('.').unwrap_or((&repr, ""));
    whole.len() <= 9
        && frac.len() <= 6
        && whole
            .bytes()
            .chain(frac.bytes())
            .all(|ch| ch.is_ascii_digit())
}

fn valid_card(r: &IncidentReceipt, p: &IncidentReport, d: &IncidentCard) -> bool {
    let (Some(chart), Some(first), Some(last)) = (&p.chart, p.samples.first(), p.samples.last())
    else {
        return false;
    };
    let b = &d.basis;
    let packet = &d.packet;
    let [alert, samples] = packet.sources.as_slice() else {
        return false;
    };
    if !basis(r, p, d)
        || first.point.at > b.occurred_at
        || last.point.at < b.occurred_at
        || !safe_number(&b.value)
        || b.threshold.as_ref().is_some_and(|v| !safe_number(v))
        || p.samples.iter().any(|s| {
            !safe_number(&s.point.value)
                || (p.unit == "%" && s.point.value.as_f64().is_none_or(|v| v > 100.0))
                || (s.point.at == b.occurred_at && s.point.value.as_f64() != b.value.as_f64())
        })
        || d.payload.to != b.channel.to
        || d.payload.text_format.is_some()
        || packet.check().is_err()
        || d.context.check().is_err()
        || d.context
            != (Context {
                charts: vec![chart.clone()],
                ..Context::default()
            })
        || packet.prepared_at != r.grant.now
        || packet.summary.is_some()
        || !packet.checked.is_empty()
        || !packet.alternatives.is_empty()
        || !matches!(&packet.provenance,Provenance::Agent{role:AgentRole::Investigator,session} if session==&p.session)
        || alert.label != "Splunk alert"
        || alert.at != Some(b.occurred_at)
        || samples.label != p.metric
        || samples.at != Some(p.outcome_at)
        || packet.sources.iter().any(|s| {
            s.bridge.as_ref() != Some(&b.bridge)
                || s.r#ref.as_ref() != Some(&b.subject)
                || s.url.is_some()
        })
    {
        return false;
    }
    // Never use another adapter field as the reference for displayed
    // facts. Rebuild every word from the verified chart and live timeline.
    let coverage = &r.grant.evidence.coverage;
    let observation = armageddon_proto::incident_post::Observation {
        at: b.occurred_at,
        value: &b.value,
        threshold: b.threshold.as_ref(),
        chart,
        health: coverage.health,
        interval_seconds: coverage.interval_seconds,
        as_of: r.grant.now,
        reached: p.at_limit.then_some(50),
    };
    let Some(words) = observation.render(coverage.timeline.iter().copied()) else {
        return false;
    };
    packet.why_now == words.why_now
        && alert.note.as_ref() == Some(&words.facts)
        && samples.note.as_ref() == Some(&words.range)
        && packet.risk.as_ref() == Some(&words.risk)
        && d.payload.text.as_str() == words.text
}

fn partial(r: &IncidentReceipt) -> bool {
    r.grant
        .evidence
        .coverage
        .timeline
        .iter()
        .any(|s| s.to > r.grant.window.from() && s.status == ScanStatus::Partial)
}

/// A reported gap, or no scan since the last one ended although the next was due.
fn scan_gaps(coverage: &ScopeCoverage, from: Timestamp, now: Timestamp) -> bool {
    let scanned_until = coverage.timeline.last().map_or(from, |s| s.to);
    coverage.missing(scanned_until, now)
}

fn words(r: &IncidentReceipt, p: &IncidentReport, unavailable: bool) -> String {
    let mut s = format!(
        "Splunk reported an alert at {}. Current status is unknown. Observed {} samples for {} ({}).",
        r.grant.claim.alert.at.utc_minute(),
        p.samples.len(),
        p.metric,
        p.unit
    );
    if let Some(IncidentSample { point, .. }) = p.samples.last() {
        s.push_str(&format!(
            " Latest sample was {} at {}.",
            point.value,
            point.at.utc_minute()
        ));
    }
    if p.chart.is_none() {
        s.push_str(" Insufficient contiguous samples for a chart.");
    }
    if p.at_limit {
        s.push_str(" Search limit reached. Other results may be missing.");
    }
    if partial(r) {
        s.push_str(" Partial scan coverage.");
    }
    let evidence = &r.grant.evidence;
    if scan_gaps(&evidence.coverage, evidence.coverage_from, r.grant.now) {
        s.push_str(" Scan data has gaps.");
    }
    if matches!(
        r.grant.evidence.coverage.health,
        ScopeHealth::Stale { .. } | ScopeHealth::Broken
    ) {
        s.push_str(" Scan coverage is unreliable.");
    }
    if unavailable {
        s.push_str(" The on-call channel was unavailable.");
    }
    s
}

fn failed(e: CallError) -> AgentsError {
    match e {
        CallError::Store(e) => e.into(),
        CallError::Random(e) => StoreError::Random(e).into(),
        CallError::Refused(_) => AgentsError::Conflict("incident publication refused".into()),
    }
}

/// Independently rebuilds the On-call pin from the frozen receipt and verified report,
/// matching `agents::playbook::incident::oncall_pin` so core rejects any guessed or tampered
/// pin projection.
pub(crate) fn expected_pin(r: &IncidentReceipt, p: &IncidentReport) -> Option<SetPin> {
    p.chart.as_ref()?;
    let g = &r.grant;
    let m = g.evidence.mapping.as_ref()?;
    let suffix = match p.unit.as_str() {
        "ms" => " ms",
        "%" => "%",
        _ => return None,
    };
    if p.metric.len() > 48
        || !p.metric.starts_with(|c: char| c.is_ascii_alphabetic())
        || p.metric.trim() != p.metric
        || !p
            .metric
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
    {
        return None;
    }
    let first = p.samples.first()?;
    let last = p.samples.last()?;
    for s in &p.samples {
        if !safe_number(&s.point.value)
            || (p.unit == "%" && s.point.value.as_f64().is_none_or(|v| v > 100.0))
        {
            return None;
        }
    }
    let fmt_dec = |n: &serde_json::Number| {
        let s = n.to_string();
        s.strip_suffix(".0").unwrap_or(&s).to_owned()
    };
    let first_val = fmt_dec(&first.point.value);
    let last_val = fmt_dec(&last.point.value);
    let alert = &g.claim.alert;
    let day = |at: Timestamp| at.as_jiff().as_second().div_euclid(86_400);
    let same_day = day(p.window.from()) == day(g.now);
    let short_time = |at: Timestamp| {
        let full = at.utc_minute();
        if same_day {
            full.split_once(' ')
                .map_or(full.clone(), |(_, t)| t.to_owned())
        } else {
            full
        }
    };
    let alert_consistent = p
        .samples
        .iter()
        .find(|s| s.point.at == alert.at)
        .is_none_or(|s| {
            alert.value.as_ref().and_then(serde_json::Number::as_f64) == s.point.value.as_f64()
        });
    let threshold = alert.threshold.as_ref().filter(|t| {
        alert_consistent
            && safe_number(t)
            && (p.unit != "%" || t.as_f64().is_some_and(|v| v <= 100.0))
    });
    let coverage = &g.evidence.coverage;
    let from = g.evidence.coverage_from;
    let scanned_until = coverage.timeline.last().map_or(from, |s| s.to);
    let has_gaps = coverage.timeline.first().is_some_and(|s| s.from > from)
        || coverage.timeline.windows(2).any(|w| w[1].from > w[0].to)
        || coverage.unscanned_tail(scanned_until, g.now);
    let failed = coverage
        .timeline
        .iter()
        .any(|s| s.to > p.window.from() && s.status == ScanStatus::Failed);
    let note = match coverage.health {
        ScopeHealth::Stale { .. } => Some("Scan coverage is stale"),
        ScopeHealth::Broken => Some("Scan coverage is unreliable"),
        ScopeHealth::Fresh | ScopeHealth::Archived => {
            if failed {
                Some("Scans failed")
            } else if partial(r) {
                Some("Partial scan coverage")
            } else if has_gaps {
                Some("Scan data has gaps")
            } else if p.at_limit {
                Some("Search limit reached")
            } else {
                None
            }
        }
    };
    let stat_note = (first_val != last_val)
        .then(|| format!("from {first_val}{suffix} at {}", short_time(first.point.at)));
    let set = SetPin {
        key: crate::store::pins::oncall_key(&m.id).ok()?,
        title: format!("On-call: {}", p.metric),
        workstream: Some(g.claim.workstream.clone()),
        wide: true,
        until: None,
        blocks: vec![
            Block::Stat {
                stats: vec![Stat {
                    label: None,
                    value: last_val,
                    unit: Some(p.unit.clone()),
                    note: stat_note,
                }],
            },
            Block::Chart(PinChart {
                style: ChartStyle::Line,
                unit: Some(p.unit.clone()),
                points: p
                    .samples
                    .iter()
                    .map(|s| PinPoint {
                        at: s.point.at,
                        value: s.point.value.clone(),
                    })
                    .collect(),
                guide: Vec::new(),
                threshold: threshold.cloned(),
                marks: Vec::new(),
                accent: None,
                caption: None,
            }),
            Block::List(List {
                marker: Marker::Glyph,
                items: vec![ListItem {
                    glyph: Some(Glyph::Alert),
                    text: format!("Alert observed at {}", short_time(alert.at)),
                    note: note.map(str::to_owned),
                }],
            }),
        ],
    };
    set.check().ok()?;
    Some(set)
}

pub(in crate::store) fn publish(
    tx: &Connection,
    r: &IncidentReceipt,
    p: IncidentPublication,
    unavailable: bool,
    check: &dyn PayloadCheck,
) -> Result<Option<Published>, AgentsError> {
    // A post for an unavailable route is an inconsistent projection.
    if !valid_report(r, &p.report)
        || (unavailable && p.draft.is_some())
        || p.pin != expected_pin(r, &p.report)
    {
        return Ok(None);
    }
    let mut out = Published {
        words: words(r, &p.report, unavailable),
        proposal: None,
        executed: Executed::default(),
    };
    let c = &r.grant.claim;
    let now = r.grant.now.as_jiff();
    if let Some(d) = p.draft {
        if !valid_card(r, &p.report, &d) {
            return Ok(None);
        }
        let channel = &d.basis.channel;
        let invalid = || StoreError::decode("incident", "invalid post");
        let params = DevPropose {
            key: format!("incident-{}", c.key.generation)
                .try_into()
                .map_err(|_| invalid())?,
            bridge: channel.bridge.clone(),
            kind: "message.send".try_into().map_err(|_| invalid())?,
            workstream: Target::None,
            packet: Box::new(d.packet),
            payload: serde_json::to_value(d.payload).map_err(|_| invalid())?,
            context: DevContext {
                charts: d.context.charts,
                ..Default::default()
            },
            cause: None,
        };
        if params.check().is_err() {
            return Ok(None);
        }
        if super::autonomy::scoped_level(
            tx,
            &params.bridge,
            &params.kind,
            &params.payload,
            Some(&channel.scope),
        )?
        .level
            != Level::Never
        {
            let made = match make_in_scope(tx, &params, check, Some(&channel.scope)) {
                Ok(m) => m,
                Err(CallError::Refused(_)) => return Ok(None),
                Err(e) => return Err(failed(e)),
            };
            if made.target.as_deref() != Some(channel.to.as_str()) {
                return Ok(None);
            }
            let seq = known_session(tx, &c.session)?;
            let id = insert_card(
                tx,
                Some(seq),
                Some(&c.workstream),
                &params,
                &params.packet,
                &made,
                &Author::Agent {
                    role: AgentRole::Investigator,
                },
                None,
                now,
            )
            .map_err(failed)?;
            tx.execute(
                "INSERT INTO incident_posts(generation,proposal,bridge,scope,target) VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![
                    i64::try_from(c.key.generation).map_err(|_| invalid())?,
                    id.as_str(),
                    channel.bridge.as_str(),
                    channel.scope.as_str(),
                    channel.to.as_str()
                ],
            )?;
            workstreams::touch(tx, &c.workstream, now)?;
            out.executed.touched(&c.workstream);
            go(tx, &id, &made, now, &mut out.executed).map_err(failed)?;
            out.proposal = Some(id);
        }
    }
    if let Some(pin) = &p.pin {
        crate::store::pins::set_oncall_in(tx, &c.session, pin, now, &mut out.executed)?;
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage(interval: Option<u32>, until: &str, gaps: serde_json::Value) -> ScopeCoverage {
        serde_json::from_value(serde_json::json!({
            "bridge": "splunk", "scope": "saved:checkout-p95", "interval_seconds": interval,
            "health": {"state": "fresh"}, "complete_until": until,
            "timeline": [{"from": "2026-12-15T11:00:00Z", "to": until, "status": "complete"}],
            "gaps": gaps, "events": 1, "late": 0, "failed_scans": 0
        }))
        .unwrap()
    }

    fn t(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    #[test]
    fn a_tail_shorter_than_the_scan_interval_is_no_gap() {
        let from = t("2026-12-15T11:00:00Z");
        let now = t("2026-12-15T11:31:00.430118129Z");
        let no_gaps = serde_json::json!([]);
        for (interval, until, gap) in [
            // The next scan isn't due: 30 s of a 60 s interval.
            (Some(60), "2026-12-15T11:30:30.430118129Z", false),
            // Due: 61 s, 60 s exactly, or no known interval.
            (Some(60), "2026-12-15T11:29:59.430118129Z", true),
            (Some(60), "2026-12-15T11:30:00.430118129Z", true),
            (None, "2026-12-15T11:30:30.430118129Z", true),
            // Scanned up to now.
            (None, "2026-12-15T11:31:00.430118129Z", false),
        ] {
            let c = coverage(interval, until, no_gaps.clone());
            assert_eq!(scan_gaps(&c, from, now), gap, "{interval:?} {until}");
        }
        // A reported gap is always one.
        let c = coverage(
            Some(60),
            "2026-12-15T11:30:30Z",
            serde_json::json!([{"from": "2026-12-15T11:30:30Z", "to": "2026-12-15T11:31:00Z"}]),
        );
        assert!(scan_gaps(&c, from, now));
    }
}
