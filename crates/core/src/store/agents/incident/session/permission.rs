//! Only the saved, one-shot search. Freeze the exact plan before showing
//! anything. A display string alone cannot identify a permission.
use super::*;
use crate::store::{IncidentSearch, NewAsk, time::from_ns};
use armageddon_proto::{
    RequestCall, ScanStatus, StandardRequestKind, Window, jcs,
    local_api::{
        agents::asks::{AskWhat, Call},
        ids::AskId,
    },
};
use sha2::{Digest, Sha256};

fn sampling(e: &IncidentEvidence) -> Option<Window> {
    let at = e.trigger.event.occurred_at;
    let mut start = None;
    let mut end = None;
    for span in &e.coverage.timeline {
        if span.status == ScanStatus::Failed || end.is_some_and(|t| t != span.from) {
            if end.is_some_and(|t| t > at) {
                break;
            }
            start = None;
            end = None;
        }
        if span.status != ScanStatus::Failed {
            start.get_or_insert(span.from);
            end = Some(span.to);
        }
    }
    let end = end?;
    const MINUTE: i128 = 60_000_000_000;
    let upper = end.as_jiff().as_nanosecond();
    let lower = start?.as_jiff().as_nanosecond().max(upper - 30 * MINUTE);
    let from = lower + (-lower).rem_euclid(MINUTE);
    if upper - from < MINUTE {
        return None;
    }
    Window::new(jiff::Timestamp::from_nanosecond(from).ok()?.into(), end)
        .ok()
        .filter(|w| w.contains(at))
}

fn params(c: &IncidentClaim, m: &IncidentSearch) -> serde_json::Value {
    serde_json::json!({"query":m.config.query,"scope":c.scope,"limit":50})
}

// The private incident-search-v1 tuple in the host. In particular bind
// the request id and deadline, the route and the exact source statement.
pub(super) fn search_key(
    c: &IncidentClaim,
    e: &IncidentEvidence,
    m: &IncidentSearch,
    p: &IncidentPlan,
) -> Result<Option<(String, Window)>, StoreError> {
    let Some(window) = sampling(e) else {
        return Ok(None);
    };
    let (key, _) = frozen(c, e, m, p, window)?;
    Ok(Some((key, window)))
}

pub(super) fn frozen(
    c: &IncidentClaim,
    e: &IncidentEvidence,
    m: &IncidentSearch,
    p: &IncidentPlan,
    window: Window,
) -> Result<(String, RequestCall), StoreError> {
    let call = RequestCall {
        request_id: p.request.clone(),
        kind: StandardRequestKind::Search.into(),
        params: params(c, m).as_object().ok_or_else(corrupt)?.clone(),
        deadline: p.deadline,
    };
    let route = m
        .config
        .channel
        .as_ref()
        .zip(m.channel_registration)
        .map(|(ch, registration)| (&ch.bridge, registration, &ch.account, &ch.scope, &ch.to));
    let ask = e.settings.investigator_ask.contains(&c.key.bridge);
    let a = &c.alert;
    let bytes = serde_json::to_vec(&(
        "incident-search-v1",
        &c.workstream,
        &c.session,
        &call,
        (c.settings_revision, &c.role, ask),
        (&c.key.bridge, c.registration, &c.scope, &c.key.subject),
        (
            m.revision,
            m.config.metric.as_str(),
            m.config.unit.as_str(),
            60,
            window,
            route,
        ),
        (
            &a.event,
            a.revision,
            a.revised_at,
            a.at,
            a.kind.as_str(),
            a.severity,
            &a.value,
            &a.threshold,
            &a.reported,
        ),
    ))
    .map_err(|_| corrupt())?;
    Ok((
        format!(
            "incident-{}",
            crate::token::base64url(&Sha256::digest(bytes))
        ),
        call,
    ))
}

pub(super) fn matches_prompt(
    c: &IncidentClaim,
    m: &IncidentSearch,
    what: &AskWhat,
    from: Timestamp,
    to: Timestamp,
) -> Result<bool, StoreError> {
    let AskWhat::Permission(p) = what else {
        return Ok(false);
    };
    let Call::Bridge {
        bridge,
        kind,
        params: line,
        why,
    } = &p.call
    else {
        return Ok(false);
    };
    let expected = jcs::to_string(&params(c, m)).map_err(|_| corrupt())?;

    let reason = format!(
        "Check {} for {} ({}), every 60 seconds from {} up to but excluding {}. Saved search revision {}.",
        c.key.subject,
        m.config.metric.as_str(),
        m.config.unit.as_str(),
        from,
        to,
        m.revision
    );
    Ok(!(p.always_allow.is_some()
        || p.display_name.is_some()
        || p.tool.is_cut()
        || p.tool.text != "mcp__armageddon__bridge_request"
        || bridge != &c.key.bridge
        || kind.standard() != Some(StandardRequestKind::Search)
        || line != &expected
        || why.is_cut()
        || why.text != reason))
}

const PERMISSION: &str =
    "SELECT i.binding,i.as_of,i.deadline,i.search_key,i.window_from,i.window_to
 FROM incident_sessions i JOIN agent_ledger l ON l.run_id=i.ledger
 WHERE i.session_id=?1 AND i.terminal IS NULL AND i.ask IS ?2 AND i.request IS NOT NULL
 AND l.charged_at IS NULL AND l.role='investigator' AND l.most=0";

pub(in crate::store::agents) fn check(
    conn: &Connection,
    r: &SessionRecord,
    now: Timestamp,
    new: Option<&NewAsk>,
    answer: Option<&AskId>,
) -> Result<(), AgentsError> {
    let reject = || conflict("invalid incident permission");
    let mut stmt = conn.prepare_cached(PERMISSION)?;
    let mut rows = stmt.query(params![r.id.as_str(), answer.map(AskId::as_str)])?;
    let row = rows.next()?.ok_or_else(reject)?;
    let c = decode(conn, &row.get::<_, String>(0)?)?;
    let at = from_ns(row.get(1)?);
    let deadline = from_ns(row.get(2)?);
    let saved = sessions::read(conn, &r.id)?.ok_or_else(reject)?.record;
    if !initial(r, &c)
        || now < at
        || r.running_since != saved.running_since
        || r.running_since.is_none()
        || !conn.prepare_cached(LIVE)?.exists([r.id.as_str()])?
    {
        return Err(reject());
    }
    if let Some(a) = new {
        let e = current(conn, &c, now)?.ok_or_else(reject)?;
        let m = e.mapping.as_ref().ok_or_else(reject)?;
        if !e.settings.investigator_ask.contains(&c.key.bridge)
            || now >= deadline
            || !matches!(saved.state, SessionState::Working { doing: None })
            || !matches!(&r.state,SessionState::NeedsYou{ask} if ask.id==a.id&&ask.what==a.what)
            || a.session != c.session
            || a.asked_at != at
            || a.by_rule
            || a.rule.is_some()
            || a.key != row.get::<_, String>(3)?
            || !matches_prompt(&c, m, &a.what, from_ns(row.get(4)?), from_ns(row.get(5)?))?
        {
            return Err(reject());
        }
    } else if !matches!(saved.state,SessionState::NeedsYou{ref ask} if Some(&ask.id)==answer)
        || !matches!(r.state, SessionState::Working { doing: None })
    {
        return Err(reject());
    }
    Ok(())
}

pub(in crate::store::agents) fn answerable(
    conn: &Connection,
    id: &SessionId,
    at: Timestamp,
    now: Timestamp,
) -> Result<(), AgentsError> {
    let (raw, deadline): (String, i64) = conn.query_row(
        "SELECT binding,deadline FROM incident_sessions WHERE session_id=?1",
        [id.as_str()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if at > now || now >= from_ns(deadline) {
        return Err(conflict("incident answer outside the search window"));
    }
    let claim = decode(conn, &raw)?;
    if current(conn, &claim, at)?.is_none() || (now != at && current(conn, &claim, now)?.is_none())
    {
        return Err(conflict("incident permission expired"));
    }
    Ok(())
}
