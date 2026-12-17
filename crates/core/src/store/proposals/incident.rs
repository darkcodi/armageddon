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
    FieldValue, ScanStatus,
    local_api::{
        ProposalId,
        autonomy::Level,
        coverage::ScopeHealth,
        dev::{DevContext, DevPropose, Target},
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
    // Only Dispatch::settle renders these words. Check the closed, plain
    // display surface and cross-check its qualifications with the packet.
    let (Some(facts), Some(range), Some(risk)) = (&alert.note, &samples.note, &packet.risk) else {
        return false;
    };
    let text = d.payload.text.as_str();
    let unknown = "Current status is unknown.";
    let Some(qualifications) = risk.strip_prefix(unknown) else {
        return false;
    };
    let health = r.grant.evidence.coverage.health;
    let prefix = format!(
        "{} ({facts}). {unknown} Samples for {} measured ",
        packet.why_now, p.metric
    );
    // Compare the posted measurements to the endpoints, independently of
    // the chart. The renderer shortens UTC dates within a single day.
    let day = |t: armageddon_proto::Timestamp| t.as_jiff().as_second().div_euclid(86_400);
    let suffix = if day(p.window.from()) == day(r.grant.now) {
        qualifications.replace(
            &b.occurred_at.as_jiff().strftime("%Y-%m-%d ").to_string(),
            "",
        )
    } else {
        qualifications.to_owned()
    };
    let Some((left, right)) = text
        .strip_prefix(&prefix)
        .and_then(|body| body.strip_suffix(&suffix))
        .and_then(|body| body.strip_suffix('.'))
        .and_then(|body| body.split_once(" and "))
    else {
        return false;
    };
    let matches_number = |text: &str, n: &serde_json::Number| {
        let decimal = n.to_string();
        text == decimal.strip_suffix(".0").unwrap_or(&decimal)
    };
    let endpoint = |part: &str, s: &IncidentSample| {
        let unit = if p.unit == "ms" { " ms at " } else { "% at " };
        part.split_once(unit)
            .is_some_and(|(v, t)| matches_number(v, &s.point.value) && stamp(t))
    };
    let Some(numbers) = facts.strip_prefix("value ") else {
        return false;
    };
    let (value, threshold) = numbers
        .split_once(", threshold ")
        .map_or((numbers, None), |(v, t)| (v, Some(t)));
    packet
        .why_now
        .strip_prefix("Splunk reported an alert at ")
        .is_some_and(stamp)
        && matches_number(value, &b.value)
        && match (threshold, &b.threshold) {
            (None, None) => true,
            (Some(t), Some(n)) => matches_number(t, n),
            _ => false,
        }
        && range
            .strip_prefix(&format!("{} samples from ", p.samples.len()))
            .and_then(|s| s.split_once(" to "))
            .is_some_and(|(a, b)| stamp(a) && stamp(b))
        && text.len() <= 800
        && endpoint(left, first)
        && endpoint(right, last)
        && health != ScopeHealth::Broken
        && (!matches!(health, ScopeHealth::Stale { .. })
            || risk.contains("Scan coverage has been stale"))
        && (!p.at_limit || risk.contains("Other results may be missing."))
        && (!partial(r) || risk.contains("Partial scan coverage"))
        && [text, range].iter().all(|v| {
            v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" .,:%()-_".contains(&c))
        })
}

fn stamp(s: &str) -> bool {
    s.strip_suffix(" UTC").is_some_and(|t| {
        t.contains(':')
            && t.bytes()
                .all(|b| b.is_ascii_digit() || b"- :.".contains(&b))
    })
}

fn partial(r: &IncidentReceipt) -> bool {
    r.grant
        .evidence
        .coverage
        .timeline
        .iter()
        .any(|s| s.to > r.grant.window.from() && s.status == ScanStatus::Partial)
}

fn words(r: &IncidentReceipt, p: &IncidentReport) -> String {
    let mut s = format!(
        "Splunk reported an alert at {}. Current status is unknown. Observed {} samples for {} ({}).",
        r.grant.claim.alert.at,
        p.samples.len(),
        p.metric,
        p.unit
    );
    if let Some(IncidentSample { point, .. }) = p.samples.last() {
        s.push_str(&format!(
            " Latest sample was {} at {}.",
            point.value, point.at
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
    if !r.grant.evidence.coverage.gaps.is_empty()
        || r.grant
            .evidence
            .coverage
            .timeline
            .last()
            .is_none_or(|s| s.to < r.grant.now)
    {
        s.push_str(" Scan data has gaps.");
    }
    if matches!(
        r.grant.evidence.coverage.health,
        ScopeHealth::Stale { .. } | ScopeHealth::Broken
    ) {
        s.push_str(" Scan coverage is unreliable.");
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

pub(in crate::store) fn publish(
    tx: &Connection,
    r: &IncidentReceipt,
    p: IncidentPublication,
    check: &dyn PayloadCheck,
) -> Result<Option<Published>, AgentsError> {
    if !valid_report(r, &p.report) {
        return Ok(None);
    }
    let mut out = Published {
        words: words(r, &p.report),
        proposal: None,
        executed: Executed::default(),
    };
    let Some(d) = p.draft else {
        return Ok(Some(out));
    };
    if !valid_card(r, &p.report, &d) {
        return Ok(None);
    }
    let c = &r.grant.claim;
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
        == Level::Never
    {
        return Ok(Some(out));
    }
    let made = match make_in_scope(tx, &params, check, Some(&channel.scope)) {
        Ok(m) => m,
        Err(CallError::Refused(_)) => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    if made.target.as_deref() != Some(channel.to.as_str()) {
        return Ok(None);
    }
    let now = r.grant.now.as_jiff();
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
    tx.execute("INSERT INTO incident_posts(generation,proposal,bridge,scope,target) VALUES(?1,?2,?3,?4,?5)",
        rusqlite::params![i64::try_from(c.key.generation).map_err(|_|invalid())?,id.as_str(),channel.bridge.as_str(),channel.scope.as_str(),channel.to.as_str()])?;
    workstreams::touch(tx, &c.workstream, now)?;
    out.executed.touched(&c.workstream);
    go(tx, &id, &made, now, &mut out.executed).map_err(failed)?;
    out.proposal = Some(id);
    Ok(Some(out))
}
