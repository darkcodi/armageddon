//! Translate an approved, event-bound desktop proposal to the v1 envelope.
//! Persist the exact envelope before the first POST. Recovery only queries
//! an existing key, never replays an interrupted write.
use super::*;
use crate::event;
use armageddon_agents::prompt::mask_tokens;
use armageddon_bridge::client::{
    CallError, PreparedAction, PreparedRequest, RequestDelivery, TokioPacer,
};
use p::{ErrorCode as Code, Outcome};

fn key(prefix: &str) -> String {
    format!("{prefix}_{:.26}", uuid::Uuid::new_v4().simple().to_string())
}
fn deadline() -> Result<p::Timestamp, String> {
    jiff::Timestamp::from_second(now() + 120)
        .map(Into::into)
        .map_err(|_| "Invalid clock".into())
}
fn request(kind: &str, params: Value) -> Result<p::RequestCall, String> {
    let call: p::RequestCall = serde_json::from_value(
        json!({"request_id":key("req"),"deadline":deadline()?,"kind":kind,"params":params}),
    )
    .map_err(|_| "Invalid request")?;
    if let Some(Err(e)) = call.standard_params() {
        return Err(format!("Invalid request parameters. {}", wrong(&e)));
    }
    Ok(call)
}
fn wrong(e: &p::error::ItemError) -> String {
    let what = p::text::cleaned(&e.message, 200);
    e.field
        .as_ref()
        .map_or(what.clone(), |at| format!("{at}: {what}"))
}
const LOOKUP_FAILED: &str = "Bridge request failed";
const REASON: usize = 500;

// What a bridge says about a failure, for the card and the agent. It is somebody else's text: it
// stays short, and can't pass for one of the prefixes that decide what becomes of the card.
fn reason(e: Option<&p::ErrorDetail>, otherwise: &str) -> String {
    let lines = e.into_iter().flat_map(|e| {
        let problems = e.problems.iter().map(|p| &p.message);
        std::iter::once(&e.message).chain(problems)
    });
    let said: Vec<_> = lines
        .map(|line| p::text::cleaned(&mask_tokens(line), REASON))
        .filter(|line| !line.is_empty())
        .take(4)
        .collect();
    let said = said.join(" · ");
    if said.is_empty() {
        otherwise.into()
    } else if said.starts_with("Unknown:") || said.starts_with(providers::OUTDATED) {
        p::text::cleaned(&format!("The bridge says: {said}"), REASON)
    } else {
        p::text::cleaned(&said, REASON)
    }
}
// Only a condition that no longer holds makes the draft outdated.
fn refusal(e: Option<&p::ErrorDetail>) -> String {
    match e.filter(|e| e.code == Code::PreconditionFailed) {
        Some(e) => providers::outdated(&changed(e, false)),
        None => reason(e, "Bridge failed or refused this action"),
    }
}
// What is no longer as it was when the draft was made: its target, or something it cites.
fn changed(e: &p::ErrorDetail, cited: bool) -> String {
    let found = e.found.as_deref().map(mask_tokens);
    let words = match (condition(e), found, cited) {
        ("gitlab.head_sha", Some(_), false) => "The merge request has new commits.",
        ("gitlab.head_sha", Some(_), true) => "A merge request it cites has new commits.",
        ("jira.ticket_status" | "sentry.ticket_status", Some(status), _) => {
            let what = if cited {
                "A ticket it cites"
            } else {
                "The status"
            };
            return format!("{what} is now {status}.");
        }
        ("slack.not_replied_since", Some(_), false) => "You already replied in this thread.",
        (name, _, false) if name.ends_with(".exists") => "It no longer exists.",
        (name, _, true) if name.ends_with(".exists") => "Something it cites no longer exists.",
        (_, _, false) => return reason(Some(e), "It has changed since this draft."),
        (_, _, true) => return unverified(Some(e)),
    };
    words.into()
}
fn unverified(e: Option<&p::ErrorDetail>) -> String {
    let said = reason(e, "");
    let gap = if said.is_empty() { "" } else { " · " };
    format!("Supporting evidence could not be verified{gap}{said}")
}
fn condition(e: &p::ErrorDetail) -> &str {
    let field = e.field.as_deref().unwrap_or_default();
    field.strip_prefix("preconditions.").unwrap_or_default()
}
fn detail(e: &CallError) -> Option<&p::ErrorDetail> {
    match e {
        CallError::Status { error, .. } | CallError::Unauthorized(error) => error.as_deref(),
        _ => None,
    }
}
// With these answers nothing was done (SPEC §9.4, §17.2), so they are an outcome as well.
fn rejected(key: &p::IdempotencyKey, e: &CallError) -> Option<Outcome> {
    let refused = match e {
        CallError::Unauthorized(_) => true,
        CallError::Status { status, .. } => {
            matches!(status, 400..=499) && !matches!(status, 408 | 429)
        }
        _ => false,
    };
    if !refused {
        return None;
    }
    let none = || {
        let today = "Bridge rejected the action or its preconditions";
        p::ErrorDetail::new(Code::InvalidPayload, today)
    };
    Some(Outcome::Action(p::ActionOutcome {
        idempotency_key: key.clone(),
        status: p::ActionStatus::Rejected,
        at: jiff::Timestamp::now().into(),
        receipt: None,
        error: Some(detail(e).cloned().unwrap_or_else(none)),
    }))
}
async fn read(client: Arc<BridgeClient>, req: PreparedRequest) -> Result<Option<Outcome>, String> {
    match client
        .send_request(&req, Duration::from_secs(120), &TokioPacer::start())
        .await
        .delivery
    {
        RequestDelivery::Accepted => Ok(None),
        RequestDelivery::Final(outcome) => Ok(Some(Outcome::Request(*outcome))),
        RequestDelivery::Refused(e) | RequestDelivery::Failed(e) => {
            Err(reason(detail(&e), LOOKUP_FAILED))
        }
    }
}
fn validate(schema: Option<&Value>, data: &Value) -> Result<(), String> {
    if let Some(schema) = schema {
        let compiled = schema::compile(schema).map_err(|_| "Invalid bridge schema")?;
        if let Some(what) = schema::first_problem(&compiled, data) {
            return Err(format!("This isn't what the bridge takes. {what}"));
        }
    }
    Ok(())
}
/// A comment in the bridge's own form, which can name a line of the diff.
pub(super) fn form(body: &str) -> Result<serde_json::Map<String, Value>, String> {
    serde_json::from_str(body)
        .map_err(|_| r#"A comment that starts with { has to be JSON, such as {"text":"…"}."#.into())
}
fn parameters(row: &Proposal, kind: &str, event: &Value) -> Result<Value, String> {
    let (subject, body) = (&event["subject"], row.body.as_str());
    Ok(match kind {
        "thread" | "object" | "change.diff" => json!({"ref":subject}),
        "search" => json!({"query":body}),
        "message.reply" => json!({"in":subject,"text":body}),
        "message.send" => json!({"to":event["location"]["ref"],"text":body}),
        "message.react" => json!({"on":event["id"],"emoji":body}),
        "ticket.comment" => json!({"ticket":subject,"text":body}),
        "ticket.transition" => json!({"ticket":subject,"to_status":body}),
        "ticket.assign" => json!({"ticket":subject,"assignee":body}),
        "change.comment" if row.reply.is_none() && body.starts_with('{') => {
            let mut obj = form(body)?;
            obj.insert("change".into(), subject.clone());
            Value::Object(obj)
        }
        "change.comment" => match &row.reply {
            Some(to) => json!({"change":subject,"text":body,"in_reply_to":to.id}),
            None => json!({"change":subject,"text":body}),
        },
        "change.approve" if matches!(body, "approve" | "") => json!({"change":subject}),
        "change.approve" => return Err("Use approve as the entire draft".into()),
        _ => serde_json::from_str(body)
            .map_err(|_| "Enter the declared JSON object for this operation")?,
    })
}
fn conditions(
    h: &p::Hello,
    e: &Value,
    kind: Option<&str>,
    quiet_thread: bool,
) -> Result<p::Preconditions, String> {
    let mut checks = json!({});
    let subject = &e["subject"];
    let fields = &e["fields"];
    for d in h.preconditions.iter() {
        let k = d.name.as_str();
        let wanted = match kind {
            Some("message.reply") if k == "slack.thread_quiet_since" && quiet_thread => true,
            Some(action) => d.for_actions.iter().any(|n| n.as_str() == action),
            // A message says the same after others have replied to it.
            None => !matches!(k, "slack.thread_quiet_since" | "slack.not_replied_since"),
        };
        if !wanted {
            continue;
        }
        let val = match k {
            "gitlab.exists" => json!({"change":subject,"exists":true}),
            "gitlab.head_sha" if fields["head_sha"].is_string() => {
                json!({"change":subject,"sha":fields["head_sha"]})
            }
            "jira.exists" | "sentry.exists" => json!({"ticket":subject,"exists":true}),
            "jira.ticket_status" | "sentry.ticket_status" if fields["status"].is_string() => {
                json!({"ticket":subject,"status":fields["status"]})
            }
            "slack.exists" => json!({"target":e["id"],"exists":true}),
            "slack.thread_quiet_since" | "slack.not_replied_since" => {
                json!({"thread":subject,"since":e["occurred_at"]})
            }
            "splunk.exists" => json!({"ref":subject,"exists":true}),
            _ if d.default => return Err(format!("Cannot establish required precondition {k}")),
            _ => continue,
        };
        checks[k] = val;
    }
    if kind == Some("change.approve")
        && h.system.as_str() == "gitlab"
        && checks["gitlab.head_sha"].is_null()
    {
        return Err("No verified merge request head".into());
    }
    serde_json::from_value(checks).map_err(|_| "Invalid bridge preconditions".into())
}
fn live(c: &Connection) -> Result<&p::Hello, String> {
    let h = c
        .wire
        .as_ref()
        .filter(|w| w.online && c.enabled)
        .and_then(|w| w.hello.as_ref())
        .ok_or("Bridge is offline")?;
    if !matches!(h.state, p::BridgeState::Ok | p::BridgeState::Degraded)
        || !h
            .account
            .as_ref()
            .is_some_and(|a| a.id.as_str() == c.account)
    {
        return Err("Check the connected account before sending".into());
    }
    Ok(h)
}
/// Whether agents can use this bridge now.
pub(in crate::backend) fn ready(c: &Connection) -> bool {
    c.enabled && !c.account.is_empty() && (c.wire.is_none() || live(c).is_ok())
}
// An event as the draft was written for it. Later reads refresh its commit and status.
pub(super) fn known(row: &Proposal, e: &Event) -> Value {
    let mut data = e.data.target["v1"].clone();
    let basis = &row.payload["binding"]["basis"][e.id.to_string()];
    for (field, value) in basis.as_object().into_iter().flatten() {
        data["fields"][field] = value.clone();
    }
    data
}
// Bind the reviewed payload to the actual destination, sender and evidence.
// A refresh can keep an event ID while changing its channel or MR head.
impl State {
    /// A bridge that this draft needs and that can't do its part right now, and what to check.
    /// Its carrier sends the draft, and the bridges of the cited events confirm the evidence.
    pub(in crate::backend) fn away(&self, row: &Proposal) -> Option<(&Connection, String)> {
        let own = row.target_event();
        let cited = row.events.iter().filter(|id| Some(**id) != own);
        let cited = cited.filter_map(|id| {
            let e = self.event(*id)?;
            // `packet` has nothing to ask about the others.
            target::aimed(None, &known(row, e)).ok()?;
            Some((e.connection, true))
        });
        let carrier = self.carrier(row).map(|id| (id, false));
        carrier.into_iter().chain(cited).find_map(|(id, cited)| {
            let c = self.connection(id)?;
            let mut why = c.wire.as_ref().and_then(|_| live(c).err())?;
            if cited {
                why = format!(
                    "Check the {} bridge before sending. This draft cites one of its items.",
                    c.name
                );
            }
            Some((c, why))
        })
    }
    pub(in crate::backend) fn bridge_binding(&self, row: &Proposal) -> Result<Value, String> {
        let kind = match &row.change {
            Change::Read(k) | Change::Action(k) => k,
            _ => return Ok(Value::Null),
        };
        let id = self.carrier(row).ok_or("Missing bridge target")?;
        let c = self.connection(id).ok_or("Missing connection")?;
        let Some(w) = &c.wire else {
            return Ok(Value::Null);
        };
        // A draft can also be written while the bridge is away, but only for a known account.
        let h = w
            .hello
            .as_ref()
            .filter(|_| !c.account.is_empty())
            .ok_or("Check the connected account before sending")?;
        let data = self.destination(row)?;
        let payload = parameters(row, kind, &data)?;
        let preconditions = if matches!(row.change, Change::Action(_)) {
            let quiet_thread = &row.payload["binding"]["basis"]["quiet_thread"];
            conditions(h, &data, Some(kind), quiet_thread == true)?
        } else {
            p::Preconditions::new()
        };
        let hash = p::PayloadHash::of(kind, &payload, preconditions.as_map())
            .map_err(|_| "Invalid action payload")?;
        let evidence = row
            .events
            .iter()
            .map(|id| {
                let e = self.event(*id).ok_or("Missing evidence")?;
                let c = self
                    .connection(e.connection)
                    .ok_or("Evidence source disconnected")?;
                Ok(json!([e.id, e.revision, c.id, c.revision, c.account]))
            })
            .collect::<Result<Vec<Value>, String>>()?;
        let mut binding = json!({"hash":hash,"evidence":evidence});
        if row.item.is_some() {
            binding["item"] = json!([c.id, c.revision, c.account]);
        }
        if row.payload["binding"]["basis"].is_object() {
            binding["basis"] = row.payload["binding"]["basis"].clone();
        }
        Ok(binding)
    }
    // A reply that an earlier version drafted is also bound to a quiet thread. Once it is found
    // unchanged, it goes out without that.
    pub(in crate::backend) fn drop_quiet_thread(&self, row: &mut Proposal) -> Result<(), String> {
        if row.payload["binding"]["basis"]["quiet_thread"] == true {
            row.payload["binding"]["basis"]["quiet_thread"] = false.into();
            row.payload["binding"] = self.bridge_binding(row)?;
        }
        Ok(())
    }

    /// Refuses what the bridge can't use while the agent can still correct it.
    pub(in crate::backend) fn check_call(&self, row: &Proposal) -> Result<(), String> {
        let c = self.carrier(row).and_then(|id| self.connection(id));
        let c = c.ok_or("Missing connection")?;
        if c.wire.is_none() {
            return Ok(());
        }
        let wire = envelope(self, c, row)?;
        target::problem(c, &wire).map_or(Ok(()), |why| {
            Err(format!("{} can't use this. {why}", c.name))
        })
    }
}
fn envelope(s: &State, c: &Connection, row: &Proposal) -> Result<Value, String> {
    let h = live(c)?;
    let data = &s.destination(row)?;
    let mut wire = json!({"bridge":c.id,"account":c.account,"started":now()});
    match &row.change {
        Change::Read(kind) => {
            let params = parameters(row, kind, data)?;
            let decl = h
                .request_kinds
                .iter()
                .find(|d| d.kind.as_str() == kind)
                .ok_or("Unsupported read")?;
            validate(decl.params_schema.as_ref(), &params)?;
            let call = request(kind, params)?;
            wire["key"] = json!(call.request_id);
            wire["request"] = json!(call);
        }
        Change::Action(kind) => {
            let payload = parameters(row, kind, data)?;
            let decl = h
                .action_kinds
                .iter()
                .find(|d| d.kind.as_str() == kind)
                .ok_or("Unsupported action")?;
            validate(decl.payload_schema.as_ref(), &payload)?;
            let preconditions = conditions(h, data, Some(kind), false)?;
            let action:p::ActionRequest=serde_json::from_value(json!({
                "kind":kind,"payload":payload,"preconditions":preconditions,"idempotency_key":key("act"),
                "deadline":deadline()?,"context":{"proposal_id":format!("prop_{}",row.id),"revision":row.revision,"approved_at":jiff::Timestamp::now()}
            })).map_err(|_|"Invalid action envelope")?;
            if let Some(Err(e)) = action.standard_payload() {
                return Err(format!("Invalid action payload. {}", wrong(&e)));
            }
            wire["hash"] = json!(action.payload_hash().map_err(|_| "Invalid action hash")?);
            wire["key"] = json!(action.idempotency_key);
            wire["action"] = json!(action);
        }
        _ => return Err("Unsupported bridge operation".into()),
    }
    Ok(wire)
}
// The bridge to ask, the cited event and what must still hold.
type Check = (Id, Id, p::CheckRequest);
fn packet(s: &State, row: &Proposal) -> Result<(Value, Vec<Check>), String> {
    let c = s.carrier(row).and_then(|id| s.connection(id));
    let wire = envelope(s, c.ok_or("Missing connection")?, row)?;
    let mut checks = vec![];
    if matches!(row.change, Change::Action(_)) {
        for id in row.events.iter().skip(row.item.is_none().into()) {
            let e = s.event(*id).ok_or("Missing evidence")?;
            let other = s
                .connection(e.connection)
                .ok_or("Missing evidence source")?;
            if other.wire.is_none() {
                continue;
            }
            // A pipeline without a merge request has nothing that can be checked.
            let data = known(row, e);
            let Ok(data) = target::aimed(None, &data) else {
                continue;
            };
            let expected = conditions(live(other)?, &data, None, false)?;
            if !expected.is_empty() {
                checks.push((
                    other.id,
                    e.id,
                    p::CheckRequest {
                        preconditions: expected,
                        ..Default::default()
                    },
                ));
            }
        }
    }
    Ok((wire, checks))
}

/// Whether new settings lead to another place. A custom bridge can keep its address under any
/// name, but a secret is none.
fn moves(c: &Connection, saved: &p::SettingsGet, put: &p::SettingsPut) -> bool {
    let hello = c.wire.as_ref().and_then(|w| w.hello.as_ref());
    let schema = hello.and_then(|h| h.settings_schema.as_ref());
    // The form also writes out what was left to its default, and empty lists.
    let value = |name: &p::Name, given: Option<&Value>| {
        let default = || schema.map(|s| &s["properties"][name.as_str()]["default"]);
        let value = given.or_else(default).cloned();
        value.filter(|v| !(v.is_null() || *v == "" || *v == json!([])))
    };
    let address = |name: &p::Name| {
        c.builtin().is_none() || matches!(name.as_str(), "site" | "base_url" | "organization")
    };
    let (old, new) = (&saved.values, &put.values);
    let mut names = old.keys().chain(new.keys());
    names.any(|n| address(n) && value(n, old.get(n)) != value(n, new.get(n)))
}

impl Engine {
    pub(in crate::backend) fn configure(&mut self, id: Id, rev: u64, put: p::SettingsPut) {
        let client = self
            .state
            .connection(id)
            .filter(|c| {
                c.revision == rev
                    && c.wire
                        .as_ref()
                        .and_then(|w| w.settings.as_ref())
                        .is_some_and(|saved| saved.revision == put.base_revision)
            })
            .ok_or_else(|| "Bridge changed".to_string())
            .and_then(|c| self.protocol.client(c));
        let Ok(client) = client else {
            self.change(|_| Err("Bridge offline or changed. Reopen settings.".into()));
            return;
        };
        if self.change(|s| {
            let c = s.connection(id).ok_or("Connection removed")?;
            let saved = c
                .wire
                .as_ref()
                .and_then(|w| w.settings.as_ref())
                .ok_or("Missing settings")?;
            if let Some(source) = c.builtin() {
                providers::validate_edit(source, saved, &put)?;
            }
            let moves = moves(c, saved, &put);
            s.invalidate(id);
            let (c, mut w) = connection(s, id)?;
            w.settings = None;
            w.edited = true;
            c.policies.clear();
            c.status = "Saving settings…".into();
            c.revision += 1;
            c.wire = Some(w);
            if moves {
                c.moved = c.revision;
                s.settle_failed(id);
            }
            Ok(())
        }) {
            self.protocol.schedule(id, async move {
                let res = client.put_settings(&put).await.map_err(|_| {
                    "Bridge refused the settings. Review the fields and retry.".into()
                });
                Push::Configured(rev + 1, res)
            });
        }
    }
    pub(in crate::backend) fn scan_bridge(&mut self, id: Id) {
        let result = (|| {
            let c = self.state.connection(id).ok_or("Bridge removed")?;
            let client = self.protocol.client(c)?;
            let call = request("scan", json!({}))?;
            let req = PreparedRequest::new(&call).map_err(|_| "Bad scan request")?;
            let rid = call.request_id;
            if self.change(|s| {
                let (c, mut w) = connection(s, id)?;
                w.scan = Some(rid);
                c.wire = Some(w);
                c.status = SCANNING.into();
                Ok(())
            }) {
                self.protocol.schedule(id, async move {
                    match read(client, req).await {
                        Err(_) => Push::ScanFailed(LOOKUP_FAILED.into()),
                        Ok(result) => Push::Reply(0, Ok(result)),
                    }
                });
            }
            Ok::<_, String>(())
        })();
        if let Err(e) = result {
            self.change(|_| Err(e));
        }
    }
    pub(in crate::backend) fn start_bridge_call(&mut self, p: &Proposal) -> Result<(), String> {
        self.state.check_dispatch(p)?;
        let (wire, checks) = packet(&self.state, p)?;
        let id = wire["bridge"].as_u64().ok_or("Missing bridge")?;
        let client = self
            .protocol
            .client(self.state.connection(id).ok_or("Unknown bridge")?)?;
        let pid = p.id;
        let mut other = vec![];
        for (id, event, check) in checks {
            let c = self.state.connection(id).ok_or("Missing dependency")?;
            other.push((self.protocol.client(c)?, event, check));
        }
        let call = wire.clone();
        if !self.change(|s| {
            let row = s
                .proposals
                .iter_mut()
                .find(|p| p.id == pid)
                .ok_or("Proposal removed")?;
            row.payload["wire"] = wire;
            Ok(())
        }) {
            return Ok(());
        }
        self.protocol.schedule(id, async move {
            for (bridge, event, check) in other {
                let why = match bridge.check_preconditions(&check).await {
                    Ok(p::CheckResponse::Ok) => continue,
                    Ok(p::CheckResponse::Failed {
                        precondition,
                        found,
                        message,
                    }) => {
                        let message = message.unwrap_or_default();
                        let e = p::ErrorDetail::new(Code::PreconditionFailed, message)
                            .with_field(format!("preconditions.{precondition}"))
                            .with_found(&found);
                        return Push::Cited(pid, event, Box::new(e));
                    }
                    Ok(p::CheckResponse::Unsupported { message, .. }) => {
                        unverified(Some(&p::ErrorDetail::new(Code::Internal, message)))
                    }
                    Err(e) => unverified(detail(&e)),
                };
                return Push::Reply(pid, Err(providers::outdated(&why)));
            }
            if call["action"].is_object() {
                // Return to the writer to revalidate approvals after slow remote checks.
                Push::Checked(pid)
            } else {
                let req = serde_json::from_value(call["request"].clone())
                    .ok()
                    .and_then(|r| PreparedRequest::new(&r).ok());
                Push::Reply(
                    pid,
                    match req {
                        Some(req) => read(client, req).await,
                        None => Err("Invalid read".into()),
                    },
                )
            }
        });
        Ok(())
    }
    pub(super) fn checked(&mut self, id: Id, pid: Id) -> Result<(), String> {
        let row = self
            .state
            .proposal(pid)
            .filter(|p| p.status == Status::Sending)
            .ok_or("Approval changed")?;
        self.state.check_dispatch(row)?;
        let saved = &row.payload["wire"];
        let c = self.state.connection(id).ok_or("Missing bridge")?;
        let h = live(c)?;
        let client = self.protocol.client(c)?;
        let action: p::ActionRequest =
            serde_json::from_value(saved["action"].clone()).map_err(|_| "No approved action")?;
        if saved["hash"] != row.payload["binding"]["hash"]
            || saved["account"] != c.account
            || saved["hash"] != json!(action.payload_hash().map_err(|_| "Invalid action")?)
            || saved["bridge"] != id
            || !h.action_kinds.iter().any(|d| d.kind == action.kind)
        {
            return Err("Approved action changed".into());
        }
        let req = PreparedAction::new(&action).map_err(|_| "Invalid action")?;
        self.protocol.schedule(id, async move {
            let result = match client.post_action(&req).await {
                Ok(p::ActionReply::Final { outcome }) => Ok(Some(Outcome::Action(*outcome))),
                Ok(_) => Ok(None),
                Err(e) => rejected(req.key(), &e)
                    .map(Some)
                    .ok_or_else(|| "Unknown: checking the original action key".into()),
            };
            Push::Reply(pid, result)
        });
        Ok(())
    }
    pub(super) fn reconcile_bridges(&mut self, at: Time) {
        let state = self.state.clone();
        for row in state.proposals.iter().filter(|p| {
            matches!(p.status, Status::Sending | Status::Unknown) && p.payload["wire"].is_object()
        }) {
            let wire = &row.payload["wire"];
            let age = at.saturating_sub(wire["started"].as_i64().unwrap_or(at));
            let pid = row.id;
            if row.status == Status::Sending && age > 150 {
                self.change(|s| {
                    s.dispatched(
                        pid,
                        Err("Unknown: bridge did not confirm the operation".into()),
                    );
                    Ok(())
                });
            }
            if !wire["action"].is_object()
                || !(10..=7 * 86400).contains(&age)
                || self
                    .protocol
                    .reconcile
                    .get(&pid)
                    .is_some_and(|next| *next > at)
            {
                continue;
            }
            let Some(c) = wire["bridge"].as_u64().and_then(|id| state.connection(id)) else {
                continue;
            };
            let Ok(client) = self.protocol.client(c) else {
                continue;
            };
            let Ok(key) = serde_json::from_value::<p::IdempotencyKey>(wire["key"].clone()) else {
                continue;
            };
            self.protocol.reconcile.insert(pid, at + 60);
            self.protocol.schedule(c.id, async move {
                match client.get_action(&key).await {
                    Ok(Some(p::ActionReply::Final { outcome })) => {
                        Push::Found(Box::new(Outcome::Action(*outcome)))
                    }
                    _ => Push::Reply(pid, Ok(None)),
                }
            });
        }
    }
}

/// The events that a lookup has brought so far.
fn brought(p: &Proposal) -> std::collections::BTreeSet<Id> {
    let ids = p.payload["wire"]["events"].as_array();
    ids.into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect()
}
/// Notes the events that lookups brought, given as pairs of the request and the event's key. An
/// event itself knows only its last request, and another lookup or a scan can bring it again
/// before the outcome is here.
pub(super) fn remember(s: &mut State, id: Id, asked: &[(String, String)]) {
    const MOST: usize = 1000;
    if asked.is_empty() {
        return;
    }
    let stored = s.events.iter().filter(|e| e.connection == id);
    let stored: HashMap<_, _> = stored.map(|e| (e.data.key.as_str(), e.id)).collect();
    for p in &mut s.proposals {
        let wire = &p.payload["wire"];
        if p.status != Status::Sending || wire["bridge"] != id {
            continue;
        }
        let new = asked.iter().filter(|(request, _)| wire["key"] == *request);
        let mut ids = brought(p);
        ids.extend(new.filter_map(|(_, key)| stored.get(key.as_str())));
        let mut ids = Vec::from_iter(ids);
        if ids.len() > MOST {
            // The answer has room for the newest hundred.
            ids.sort_by_key(|&id| crate::splunk::event(&s.events, id).map(|e| e.data.at));
            ids.drain(..ids.len() - MOST);
        }
        if !ids.is_empty() {
            p.payload["wire"]["events"] = json!(ids);
        }
    }
}

/// What the agent gets for its lookup: the newest events, oldest first, or the result. An agent
/// takes what it reads for everything there is, so the answer says when something is missing.
fn answer(kind: &Value, r: &p::RequestOutcome, mut events: Vec<&Event>) -> String {
    const LIMIT: usize = 240 * 1024;
    let found = events.len();
    let lost = (r.events as usize).saturating_sub(found);
    events.sort_by_key(|e| (e.data.at, e.id));
    let events = events.split_off(events.len().saturating_sub(100));
    let room = if r.result.is_some() { LIMIT / 2 } else { LIMIT };
    let mut rows = event::views(&events, p::limits::MAX_TEXT_BYTES, room, true);
    let mut size: usize = rows.iter().map(|row| event::row_size(row) + 1).sum();
    // A hundred very long names and references can be too much even without any text.
    while size > room && !rows.is_empty() {
        size -= event::row_size(&rows.remove(0)) + 1;
    }
    let mut shortened = rows.iter().any(|row| row.contains_key("shortened"));
    let (older, mut ends) = (found - rows.len(), 0);
    let mut answer = event::Row::new();
    if let Some(result) = &r.result {
        let mut result = json!(result);
        let (cut, gone) = event::fit(&mut result, LIMIT - size);
        shortened |= cut;
        ends = gone;
        answer.insert("result".into(), result);
    }
    if r.result.is_none() || !rows.is_empty() {
        answer.insert("events".into(), json!(rows));
    }
    if older + ends + lost > 0 {
        answer.insert("omitted".into(), json!(older + ends + lost));
    }
    if shortened {
        answer.insert("shortened".into(), json!(true));
    }
    let full = older + ends > 0 || shortened;
    if full || lost > 0 {
        // For these three only the item is sent (see `parameters`), never a part of it.
        let whole = ["thread", "object", "change.diff"]
            .iter()
            .any(|k| kind == k);
        let advice = if full && !whole {
            "Ask for a smaller part if you need the rest, or say what you have not seen."
        } else {
            "A lookup can't bring more of this. Say what you have not seen."
        };
        let note = [
            (older > 0, "The oldest entries are left out."),
            (ends > 0, "Long lists are cut at their end."),
            (shortened, "Long texts are cut."),
            (lost > 0, "The bridge counted more entries than are here."),
            (true, advice),
        ];
        let note = note.iter().filter(|(applies, _)| *applies);
        let note: Vec<_> = note.map(|(_, text)| *text).collect();
        answer.insert("note".into(), json!(note.join(" ")));
    }
    Value::Object(answer).to_string()
}

pub(super) fn outcome(s: &mut State, id: Id, out: Outcome) -> Result<(), Code> {
    if !out.check().is_empty() {
        return Err(Code::InvalidField);
    }
    let key = match &out {
        Outcome::Action(a) => a.idempotency_key.as_str(),
        Outcome::Request(r) => r.request_id.as_str(),
    };
    if let Outcome::Request(r) = &out
        && s.connection(id)
            .and_then(|c| c.wire.as_ref())
            .is_some_and(|w| w.scan.as_ref() == Some(&r.request_id))
    {
        if let Some(c) = s.connections.iter_mut().find(|c| c.id == id) {
            c.status = if r.status == p::requests::RequestStatus::Completed {
                "Complete".into()
            } else {
                "Scan failed".into()
            };
        }
        return Ok(());
    }
    let row = s
        .proposals
        .iter()
        .find(|p| p.payload["wire"]["key"] == key && p.payload["wire"]["bridge"] == id)
        .ok_or(Code::NotFound)?;
    let pid = row.id;
    let prior = &row.payload["wire"]["outcome"];
    if prior == &json!(out) {
        return Ok(());
    }
    if !prior.is_null()
        && !(prior["status"] == "unknown"
            && matches!(&out,Outcome::Action(a) if a.status.may_replace(p::ActionStatus::Unknown)))
    {
        return Err(Code::Conflict);
    }
    let reply = match &out {
        Outcome::Action(a) => match a.status {
            p::ActionStatus::Succeeded => Ok(format!("Confirmed · {}", json!(a.receipt))),
            p::ActionStatus::Failed | p::ActionStatus::Rejected => Err(refusal(a.error.as_ref())),
            p::ActionStatus::Unknown => {
                Err("Unknown: verify the destination before retrying".into())
            }
        },
        Outcome::Request(r) => {
            let kind = &row.payload["wire"]["request"]["kind"];
            if let Some(v) = &r.result
                && let Some(h) = s
                    .connection(id)
                    .and_then(|c| c.wire.as_ref()?.hello.as_ref())
            {
                let schema = h
                    .request_kinds
                    .iter()
                    .find(|k| k.kind.as_str() == kind)
                    .and_then(|k| k.result_schema.as_ref());
                validate(schema, v.as_value()).map_err(|_| Code::InvalidField)?;
            }
            if r.status == p::requests::RequestStatus::Completed {
                let brought = brought(row);
                let events = s.events.iter().filter(|e| {
                    e.connection == id
                        && (brought.contains(&e.id) || e.data.target["v1"]["request_id"] == key)
                });
                Ok(answer(kind, r, events.collect()))
            } else {
                Err(reason(r.error.as_ref(), LOOKUP_FAILED))
            }
        }
    };
    let at = s.id();
    let row = s
        .proposals
        .iter_mut()
        .find(|p| p.id == pid)
        .ok_or(Code::NotFound)?;
    let imported = row.imported();
    // The answer has what was remembered for it.
    if let Some(wire) = row.payload["wire"].as_object_mut() {
        wire.remove("events");
    }
    row.payload["wire"]["outcome"] = json!(out);
    // An agent that is at work has only seen what came before its turn. What you have confirmed
    // yourself was no news anymore.
    if !imported && row.status != Status::Sent {
        row.payload["wire"]["answered"] = json!(at);
    }
    // A late confirmation also corrects "Verified not sent", which can be tried again.
    if row.status == Status::Unknown || row.failed_send() && reply.is_ok() {
        row.status = Status::Sending
    }
    let (target, item) = (row.target_event(), row.item.clone());
    let asked = row.payload["wire"]["request"]["params"]["ref"].clone();
    s.dispatched(pid, reply);
    // What the bridge saw back then is no news about the target.
    if imported {
        return Ok(());
    }
    // There can be an event of a named item by now.
    let target = target.or_else(|| {
        let item = item.as_ref()?;
        let same = |e: &&Event| {
            e.connection == item.connection && stale::item(&e.data) == Some(item.id.as_str())
        };
        Some(s.events.iter().rev().find(same)?.id)
    });
    let Some(e) = target.and_then(|id| s.event(id)) else {
        let head = match &out {
            Outcome::Action(a) => {
                let e = a.error.as_ref();
                e.filter(|e| condition(e) == "gitlab.head_sha")
                    .and_then(|e| e.found.as_deref())
            }
            Outcome::Request(r) => r.result.as_ref().and_then(|v| {
                let v = v.as_value();
                let head = v["fields"]["head_sha"].as_str();
                head.or(v["head_sha"].as_str())
            }),
        };
        if let Some((item, head)) = item.zip(head) {
            s.learned_of(&item, head);
        }
        return Ok(());
    };
    let (target, same) = (e.id, stale::item(&e.data) == asked.as_str());
    match &out {
        Outcome::Action(a) => {
            if let Some(e) = &a.error {
                found(s, target, e);
            }
        }
        // The agent has seen the item as it is now.
        Outcome::Request(r) => {
            if let Some(v) = r.result.as_ref().map(|v| v.as_value()).filter(|_| same) {
                let read = &v["fields"];
                for (field, value) in [
                    (stale::COMMIT, &read["head_sha"]),
                    (stale::COMMIT, &v["head_sha"]),
                    (stale::STATUS, &read["status"]),
                ] {
                    if let Some(value) = value.as_str() {
                        s.learned(target, field, value);
                    }
                }
            }
        }
    }
    Ok(())
}
// Something that the draft cites isn't as it was.
pub(super) fn cited(s: &mut State, pid: Id, event: Id, e: &p::ErrorDetail) {
    s.dispatched(pid, Err(providers::outdated(&changed(e, true))));
    found(s, event, e);
}
// The next draft is for what a failed condition found, also before the next scan.
fn found(s: &mut State, event: Id, e: &p::ErrorDetail) {
    let Some(found) = e
        .found
        .as_deref()
        .filter(|_| e.code == Code::PreconditionFailed)
    else {
        return;
    };
    match condition(e) {
        "gitlab.head_sha" => s.learned(event, stale::COMMIT, found),
        "jira.ticket_status" | "sentry.ticket_status" => s.learned(event, stale::STATUS, found),
        _ => {}
    }
}
