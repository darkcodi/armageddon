use super::*;
use p::{ErrorCode as Code, batch::Rejection};
use std::collections::HashSet;
#[derive(serde::Serialize)]
pub(super) enum Push {
    Hello(Box<p::Hello>),
    Events(p::EventsPush),
    Scans(p::ScansPush),
    Outcomes(p::OutcomesPush),
    Status(p::StatusPush),
    Coverage,
    Health(Option<p::Health>),
    Settings(u64, Option<p::SettingsGet>),
    /// What came of new settings. If they weren't saved for sure, whether the bridge can still
    /// have others than those that it has said hello with.
    Configured(u64, Result<p::SettingsPutReply, bool>),
    ScanFailed,
    ReviewReply(p::RequestId, Result<Option<p::Outcome>, String>),
    /// What came of handing over the request for a window of the past.
    Imported(
        p::RequestId,
        Result<Option<Box<p::RequestOutcome>>, Box<p::ErrorDetail>>,
    ),
    Checked(Id),
    Reply(Id, Result<Option<p::Outcome>, String>),
    /// What a proposal cites has changed: the proposal, the event and what its bridge says.
    Cited(Id, Id, Box<p::ErrorDetail>),
    /// What became of a key. Its card can have been sent again since, with a new one.
    Found(Box<p::Outcome>),
}

pub(super) fn decode(path: &str, bytes: &[u8], port: u16) -> Result<Push, ApiError> {
    fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
        p::error::from_slice(bytes).map_err(|e| {
            if e.code == Code::TooLarge {
                ApiError(Code::TooLarge)
            } else {
                ApiError(Code::InvalidJson)
            }
        })
    }
    match path {
        "/v1/hello" => {
            let h: p::Hello = parse(bytes)?;
            if h.schema_bytes() > p::limits::MAX_HELLO_SCHEMA_BYTES
                || !h.check().is_empty()
                || h.settings_schema
                    .as_ref()
                    .is_some_and(|schema| !p::SettingsSchema::hidden_secrets(schema).is_empty())
                || url::Url::parse(h.base_url.as_str())
                    .ok()
                    .and_then(|u| u.port_or_known_default())
                    == Some(port)
            {
                return Err(ApiError(Code::InvalidHello));
            }
            let patterns = schema::Patterns::new();
            for (_, value) in h.schemas() {
                if patterns.stopped() {
                    return Err(ApiError(Code::InvalidHello));
                }
                schema::compile_with(value, &patterns).map_err(|_| ApiError(Code::InvalidHello))?;
            }
            Ok(Push::Hello(Box::new(h)))
        }
        "/v1/events" => parse(bytes).map(Push::Events),
        "/v1/scans" => parse(bytes).map(Push::Scans),
        "/v1/outcomes" => parse(bytes).map(Push::Outcomes),
        "/v1/status" => parse(bytes).map(Push::Status),
        _ => Err(ApiError(Code::NotFound)),
    }
}

fn status(state: p::BridgeState, message: Option<String>) -> String {
    if state == p::BridgeState::Ok {
        "Ready".into()
    } else {
        let title = match state {
            p::BridgeState::NeedsSettings => "Check settings",
            p::BridgeState::Degraded => "Limited service",
            _ => "Connection problem",
        };
        message
            .filter(|s| !s.is_empty())
            .map_or_else(|| title.to_owned(), |s| format!("{title} · {s}"))
    }
}

/// Adds what only the previous hello declared.
fn keep<T: Clone, const N: usize>(
    new: &mut p::Bounded<T, N>,
    old: &p::Bounded<T, N>,
    same: impl Fn(&T, &T) -> bool,
) {
    for item in old {
        if !new.iter().any(|n| same(n, item)) {
            let _ = new.try_push(item.clone());
        }
    }
}

fn hello(s: &mut State, id: Id, mut h: p::Hello) -> Result<Value, ApiError> {
    let c = s.connection(id).ok_or(ApiError(Code::Unauthorized))?;
    let w = c.wire.as_ref().ok_or(ApiError(Code::Unauthorized))?;
    if w.mode == BridgeMode::Url
        && p::LoopbackUrl::try_from(c.address.as_str())
            .map_err(|_| ApiError(Code::InvalidHello))?
            .endpoint("")
            != h.base_url.endpoint("")
    {
        return Err(ApiError(Code::InvalidHello));
    }
    let account = h
        .account
        .as_ref()
        .map(|a| a.id.to_string())
        .unwrap_or_default();
    if w.hello.as_ref().is_some_and(|old| old.system != h.system)
        || (!account.is_empty() && !c.account.is_empty() && account != c.account)
    {
        s.invalidate(id);
        if let Ok((c, mut w)) = connection(s, id) {
            w.online = false;
            c.wire = Some(w);
            c.status = OTHER_ACCOUNT.into();
            c.revision += 1;
            c.enabled = false;
        }
        return Err(ApiError(Code::InvalidHello));
    }
    let warnings: Vec<_> = h
        .event_kinds
        .iter()
        .filter(|k| k.standard().is_none())
        .map(|k| p::hello::Warning {
            code: p::hello::WarningCode::UnknownEventKind,
            message: format!("Unrecognized event kind {k} will be stored"),
        })
        .collect();
    let response = json!({"protocol":"1.0","daemon":{"version":env!("CARGO_PKG_VERSION")},"bridge_id":c.credential,"warnings":warnings});
    let (c, mut w) = connection(s, id).map_err(|_| ApiError(Code::Unauthorized))?;
    // A bridge that can't sign in can't name its places or everything it does. They aren't gone.
    let away = !matches!(h.state, p::BridgeState::Ok | p::BridgeState::Degraded)
        || account.is_empty() && !c.account.is_empty();
    let signed_in = !away && !account.is_empty();
    // It connects now, though it has named its places before without being able to read them.
    let late = signed_in && c.account.is_empty() && w.hello.is_some();
    let mut redeclared = HashSet::new();
    let mut changed = false;
    if let Some(old) = &w.hello {
        if away {
            keep(&mut h.action_kinds, &old.action_kinds, |a, b| {
                a.kind == b.kind
            });
            keep(&mut h.request_kinds, &old.request_kinds, |a, b| {
                a.kind == b.kind
            });
            keep(&mut h.preconditions, &old.preconditions, |a, b| {
                a.name == b.name
            });
        }
        if away || h.scopes.is_empty() && !w.edited {
            keep(&mut h.scopes, &old.scopes, |a, b| a.id == b.id);
        }
        let (before, after) = (&old.action_kinds, &h.action_kinds);
        redeclared = before
            .iter()
            .chain(after.iter())
            .filter(|d| !(before.contains(d) && after.contains(d)))
            .map(|d| d.kind.to_string())
            .collect();
        // Compared as it is kept, or the same hello again would drop the settings every time.
        changed = old.action_kinds != h.action_kinds
            || old.request_kinds != h.request_kinds
            || old.scopes != h.scopes
            || old.account != h.account
            || old.preconditions != h.preconditions
            || old.settings_schema != h.settings_schema;
    }
    w.edited &= away;
    // Leave to act holds for the action as it was declared then. Never holds for its name.
    let mut reset = false;
    c.policies.retain(|kind, level| {
        let holds = matches!(level, Policy::Never | Policy::Ask) || !redeclared.contains(kind);
        reset |= !holds;
        holds
    });
    let notice = format!("{} was updated. Some permissions are back to Ask.", c.name);
    if changed {
        w.settings = None;
    }
    if !account.is_empty() {
        c.account = account;
    }
    c.actions = h
        .action_kinds
        .iter()
        .map(|d| d.kind.to_string())
        .filter(|k| k != "test.echo")
        .collect();
    c.reads = h
        .request_kinds
        .iter()
        .map(|d| d.kind.to_string())
        .filter(|k| !matches!(k.as_str(), "test.ping" | "scan" | "history"))
        .collect();
    c.scopes = h.scopes.iter().map(|d| d.id.to_string()).collect();
    c.interval = h
        .scopes
        .iter()
        .filter_map(|d| d.interval_seconds)
        .min()
        .unwrap_or(300)
        .div_ceil(60)
        .max(1);
    c.status = status(h.state, h.message.clone());
    w.hello = Some(h);
    if !w.online {
        w.next.clear();
    }
    w.online = true;
    c.wire = Some(w);
    let at = now();
    c.prepare_scans(at, late);
    if signed_in {
        c.signed_in(at);
    }
    if let Some(w) = &mut c.wire {
        w.complete.retain(|scope, _| c.watches.contains_key(scope));
        w.reports.retain(|scope, _| c.watches.contains_key(scope));
    }
    let reads = c.reads.clone();
    if reset {
        s.notice = notice;
    }
    // Drafts written for what the bridge declared before can't be sent as they are.
    let outdated: HashSet<_> = s
        .proposals
        .iter()
        .filter(|p| {
            matches!(
                p.status,
                Status::Pending
                    | Status::Countdown(_)
                    | Status::Sending
                    | Status::Unknown
                    | Status::Failed
            ) && s.carrier(p) == Some(id)
                && match &p.change {
                    // Only the hash is about what the bridge checks. Linking an event changes
                    // the rest.
                    Change::Action(kind) => {
                        let hash = |p| s.bridge_binding(p).map(|b| b["hash"].clone());
                        redeclared.contains(kind)
                            || hash(p).as_ref() != Ok(&p.payload["binding"]["hash"])
                    }
                    Change::Read(kind) => !reads.contains(kind),
                    _ => false,
                }
        })
        .map(|p| p.id)
        .collect();
    for p in s.proposals.iter_mut().filter(|p| outdated.contains(&p.id)) {
        if matches!(p.status, Status::Pending | Status::Countdown(_)) {
            workspace::stale(p, "The bridge was updated");
        } else {
            // Approved, and maybe still being checked. Without this it can't go out anymore,
            // also not when it is tried again.
            p.payload["binding"] = Value::Null;
        }
    }
    Ok(response)
}

fn reject(index: usize, code: Code) -> Rejection {
    Rejection {
        index: index as u32,
        id: None,
        error: p::ErrorDetail::new(code, "Rejected bridge item"),
    }
}
fn delivery(mut e: p::Event, scan: Option<&p::RequestId>) -> Delivery {
    // Raw provider records never become instructions, model input or a URL.
    e.raw = None;
    let mut value = json!(e);
    let subject = e.subject.to_string();
    let body = if e.deleted {
        value["text"] = Value::Null;
        value["context"] = Value::Null;
        String::new()
    } else {
        value["text"].as_str().unwrap_or_default().into()
    };
    let title = if e.deleted {
        "Deleted event".into()
    } else {
        e.title
            .or(e.subject_title)
            .unwrap_or_else(|| e.kind.to_string())
    };
    let url = e
        .url
        .map(|u| u.to_string())
        .filter(|s| url::Url::parse(s).is_ok_and(|u| safe(&u)))
        .unwrap_or_default();
    Delivery {
        key: e.id.to_string(),
        scope: e.scope.map(|s| s.to_string()).unwrap_or_default(),
        at: e.occurred_at.as_jiff().as_second(),
        urgent: e.mentions_me,
        target: json!({
            "object": subject,
            "own": e.actor.is_some_and(|a| a.is_me),
            "deleted": e.deleted,
            // Scan now is normal intake. Only an agent's read is private to that request.
            "requested": e.request_id.as_ref().is_some_and(|r|Some(r)!=scan),
            "v1": value
        }),
        title,
        body,
        url,
    }
}
/// Whether the person can be shown a link from a provider.
pub(super) fn safe(url: &url::Url) -> bool {
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
}
// SPEC §10.2 defines the acknowledgement using only these fields. A
// metadata refresh can still invalidate a reviewed destination or MR head.
fn contents(d: &Delivery) -> [&Value; 4] {
    let v = &d.target["v1"];
    [&v["kind"], &v["text"], &v["title"], &v["deleted"]]
}

fn events(s: &mut State, id: Id, batch: p::EventsPush) -> Result<Value, ApiError> {
    let c = s.connection(id).ok_or(ApiError(Code::Unauthorized))?;
    let mut response = p::EventsResponse::default();
    let mut scan = Scan {
        account: c.account.clone(),
        ..Default::default()
    };
    let manual_scan = c.wire.as_ref().and_then(|w| w.scan.as_ref());
    let mut asked = vec![];
    // Which of them come from the past, for an import.
    let mut old = vec![];
    for (i, item) in batch.events.into_vec().into_iter().enumerate() {
        if let Some(r) = Rejection::of(i as u32, &item) {
            response.rejected.push(r);
            continue;
        }
        let p::PerItem::Valid(mut e) = item else {
            continue;
        };
        let request = e.request_id.clone().filter(|r| Some(r) != manual_scan);
        let import = request.as_ref().and_then(|r| c.history.request(r));
        if let Some(import) = import
            && e.scope.is_none()
        {
            e.scope = import.scope.parse().ok();
        }
        let elsewhere = |import: &crate::history::Asked| {
            e.scope.as_ref().map(p::ScopeId::as_str) != Some(import.scope.as_str())
        };
        if !e.check().is_empty()
            || import.is_some_and(elsewhere)
            || request.as_ref().is_some_and(|rid| {
                import.is_none()
                    && !s.proposals.iter().any(|p| {
                        p.payload["wire"]["bridge"] == id
                            && p.payload["wire"]["key"] == rid.as_str()
                    })
            })
            || e.scope
                .as_ref()
                .is_some_and(|scope| !c.watches.contains_key(scope.as_str()))
        {
            response.rejected.push(reject(i, Code::InvalidField));
            continue;
        }
        if let Some(rid) = request.filter(|_| import.is_none()) {
            asked.push((rid.to_string(), e.id.to_string()));
        }
        old.push(import.is_some());
        scan.deliveries.push(delivery(e, manual_scan));
    }
    let stored = bridges::again(&s.events, id, &scan.deliveries);
    let stored = stored.iter().map(|(key, &i)| (key.as_str(), i));
    let mut keys: HashMap<_, _> = stored
        .map(|(key, i)| (key, contents(&s.events[i].data)))
        .collect();
    for d in &scan.deliveries {
        let current = contents(d);
        match keys.insert(&d.key, current) {
            Some(old) if old == current => response.duplicates += 1,
            Some(_) => response.updated += 1,
            None => response.accepted += 1,
        }
    }
    let mut old = old.into_iter();
    let (past, live) = scan
        .deliveries
        .into_iter()
        .partition::<Vec<_>, _>(|_| old.next() == Some(true));
    let (rev, at) = (c.revision, now());
    scan.deliveries = live;
    if !scan.deliveries.is_empty() {
        s.scanned(id, rev, at, Ok(scan));
    }
    if !past.is_empty() {
        s.imported(id, at, past);
    }
    calls::remember(s, id, &asked);
    Ok(json!(response))
}

pub(super) fn apply(s: &mut State, id: Id, push: Push) -> Result<Value, ApiError> {
    let c = s
        .connection(id)
        .filter(|c| c.enabled)
        .ok_or(ApiError(Code::Unauthorized))?;
    let w = c.wire.as_ref().ok_or(ApiError(Code::Unauthorized))?;
    if let Push::Hello(h) = push {
        return hello(s, id, *h);
    }
    if !w.online {
        return Err(ApiError(Code::HelloRequired));
    }
    match push {
        Push::Events(batch) => return events(s, id, batch),
        Push::Coverage => {
            let scopes: Vec<_> = c
                .scopes
                .iter()
                .map(|scope| {
                    json!({
                        "scope": scope,
                        "complete_until": w.complete.get(scope),
                        "last_report": w.reports.get(scope)
                    })
                })
                .collect();
            return Ok(json!({"scopes":scopes}));
        }
        Push::Outcomes(batch) => {
            let mut response = p::PushResponse::default();
            for (i, item) in batch.outcomes.into_vec().into_iter().enumerate() {
                if let Some(r) = Rejection::of(i as u32, &item) {
                    response.rejected.push(r);
                    continue;
                }
                if let p::PerItem::Valid(outcome) = item {
                    match calls::outcome(s, id, outcome) {
                        Ok(()) => response.accepted += 1,
                        Err(code) => response.rejected.push(reject(i, code)),
                    }
                }
            }
            return Ok(json!(response));
        }
        Push::ReviewReply(request, result) => match result {
            Ok(None) => {} // The bridge will push the outcome.
            Ok(Some(p::Outcome::Request(r))) if r.request_id == request => {
                let _ = calls::outcome(s, id, p::Outcome::Request(r));
            }
            _ => review::failed(s, id, &request),
        },
        Push::Imported(request, result) => match result {
            Ok(None) => {} // The bridge will push the events, a report and the outcome.
            Ok(Some(r)) => {
                s.import_ended(id, &r);
            }
            Err(e) => {
                s.import_failed(id, &request, calls::trouble(Some(&e)));
            }
        },
        Push::Reply(pid, result) => match result {
            Ok(Some(outcome)) => {
                let key = match &outcome {
                    p::Outcome::Action(a) => a.idempotency_key.as_str(),
                    p::Outcome::Request(r) => r.request_id.as_str(),
                };
                let matches = if pid == 0 {
                    w.scan.as_ref().is_some_and(|r| r.as_str() == key)
                } else {
                    s.proposal(pid)
                        .is_some_and(|p| p.payload["wire"]["key"] == key)
                };
                if !matches || calls::outcome(s, id, outcome).is_err() {
                    s.dispatched(pid, Err("Unknown: invalid bridge outcome".into()));
                }
            }
            Ok(None) => {}
            Err(e) => s.dispatched(pid, Err(e)),
        },
        Push::Cited(pid, event, e) => calls::cited(s, pid, event, &e),
        Push::Found(outcome) => {
            let _ = calls::outcome(s, id, *outcome);
        }
        Push::Scans(batch) => {
            let mut response = p::PushResponse::default();
            let mut scans = vec![];
            for (i, item) in batch.scans.into_vec().into_iter().enumerate() {
                if let Some(r) = Rejection::of(i as u32, &item) {
                    response.rejected.push(r);
                    continue;
                }
                let p::PerItem::Valid(r) = item else { continue };
                let c = s.connection(id).ok_or(ApiError(Code::Unauthorized))?;
                let past = c.past_until(r.scope.as_str());
                let Some(past) = past.filter(|_| r.check().is_empty()) else {
                    response.rejected.push(reject(i, Code::InvalidField));
                    continue;
                };
                // A request that is long forgotten. Its window says nothing about the scans.
                let manual_scan = c.wire.as_ref().and_then(|w| w.scan.as_ref());
                let stray = r.request_id.is_some()
                    && r.request_id.as_ref() != manual_scan
                    && r.window.to().as_jiff().as_second() <= past;
                match s.import_reported(id, &r) {
                    Some(true) => response.accepted += 1,
                    Some(false) => response.rejected.push(reject(i, Code::InvalidField)),
                    None if stray => response.rejected.push(reject(i, Code::NotFound)),
                    None => scans.push(r),
                }
            }
            let (c, mut w) = connection(s, id).map_err(|_| ApiError(Code::Unauthorized))?;
            let at = now();
            let mut reports = vec![];
            let mut began = vec![];
            for r in scans {
                let scope = r.scope.to_string();
                response.accepted += 1;
                if w.reports
                    .get(&scope)
                    .is_some_and(|last| last.scan_id == r.scan_id)
                {
                    continue;
                }
                w.reports.insert(
                    scope.clone(),
                    p::scans::LastReport {
                        scan_id: r.scan_id,
                        status: r.status,
                        received_at: jiff::Timestamp::now().into(),
                    },
                );
                if r.status == p::ScanStatus::Complete {
                    let to = r.window.to();
                    w.complete
                        .entry(scope.clone())
                        .and_modify(|end| *end = (*end).max(to))
                        .or_insert(to);
                }
                // A scan that somebody asked for doesn't move the bridge's own schedule.
                if r.request_id.is_none() {
                    began.push((scope.clone(), r.started_at.as_jiff().as_second()));
                }
                reports.push(Coverage {
                    scope,
                    window: Some(crate::scans::Window {
                        from: r.window.from().as_jiff().as_second(),
                        to: r.window.to().as_jiff().as_second(),
                    }),
                    at,
                    count: r.events as usize,
                    partial: r.status == p::ScanStatus::Partial,
                    error: if r.status == p::ScanStatus::Complete {
                        None
                    } else {
                        Some(
                            r.error
                                .map(|e| e.message)
                                .unwrap_or_else(|| "Incomplete coverage".into()),
                        )
                    },
                });
            }
            c.wire = Some(w);
            if !reports.is_empty() {
                c.record_scans(reports, at);
            }
            for (scope, started) in began {
                c.scan_began(&scope, started, at);
            }
            return Ok(json!(response));
        }
        other => {
            let (c, mut w) = connection(s, id).map_err(|_| ApiError(Code::Unauthorized))?;
            match other {
                Push::Settings(rev, settings) if rev == c.revision => {
                    w.settings = settings;
                    if w.settings.is_none() {
                        c.status = "Could not read bridge settings".into();
                    }
                }
                Push::ScanFailed => c.status = SCAN_FAILED.into(),
                Push::Configured(rev, Err(edited)) => {
                    if rev == c.revision {
                        // There may be no hello after this.
                        w.edited = edited;
                    }
                    c.status = "Bridge refused the settings. Review the fields and retry.".into();
                }
                Push::Configured(rev, Ok(reply)) if rev == c.revision => {
                    c.status = if reply.restart_required {
                        "Restart required".into()
                    } else {
                        "Settings saved".into()
                    };
                }
                Push::Health(Some(p::Health { state, message, .. }))
                | Push::Status(p::StatusPush { state, message, .. }) => {
                    // Keep settings accessible during an outage, but block dispatch.
                    if let Some(hello) = &mut w.hello {
                        hello.state = state;
                        hello.message.clone_from(&message);
                    }
                    c.status = status(state, message);
                }
                _ => {}
            }
            c.wire = Some(w);
        }
    }
    Ok(Value::Null)
}
