//! Translate an approved, event-bound desktop proposal to the v1 envelope.
//! Persist the exact envelope before the first POST. Recovery only queries
//! an existing key, never replays an interrupted write.
use super::*;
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
async fn read(client: Arc<BridgeClient>, req: PreparedRequest) -> Result<Option<Outcome>, String> {
    match client
        .send_request(&req, Duration::from_secs(120), &TokioPacer::start())
        .await
        .delivery
    {
        RequestDelivery::Accepted => Ok(None),
        RequestDelivery::Final(outcome) => Ok(Some(Outcome::Request(*outcome))),
        _ => Err("Bridge request failed".into()),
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
fn conditions(h: &p::Hello, e: &Value, kind: Option<&str>) -> Result<p::Preconditions, String> {
    let mut checks = json!({});
    let subject = &e["subject"];
    let fields = &e["fields"];
    for d in h.preconditions.iter() {
        let k = d.name.as_str();
        if let Some(action) = kind
            && !(k == "slack.thread_quiet_since" && action == "message.reply")
            && !d.for_actions.iter().any(|n| n.as_str() == action)
        {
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
// Bind the reviewed payload to the actual destination, sender and evidence.
// A refresh can keep an event ID while changing its channel or MR head.
impl State {
    pub(in crate::backend) fn bridge_binding(&self, row: &Proposal) -> Result<Value, String> {
        let kind = match &row.change {
            Change::Read(k) | Change::Action(k) => k,
            _ => return Ok(Value::Null),
        };
        let id = self.carrier(row).ok_or("Missing bridge target")?;
        let c = self.connection(id).ok_or("Missing connection")?;
        if c.wire.is_none() {
            return Ok(Value::Null);
        }
        let h = live(c)?;
        let data = self.destination(row)?;
        let payload = parameters(row, kind, &data)?;
        let preconditions = if matches!(row.change, Change::Action(_)) {
            conditions(h, &data, Some(kind))?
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
                // Sorting gives an event another revision. One from outside the workstream
                // may still be waiting for that, so only its contents count.
                let version = if row.unlinked.contains(id) {
                    e.changed
                } else {
                    e.revision
                };
                Ok(json!([e.id, version, c.id, c.revision, c.account]))
            })
            .collect::<Result<Vec<Value>, String>>()?;
        let mut binding = json!({"hash":hash,"evidence":evidence});
        if row.item.is_some() {
            binding["item"] = json!([c.id, c.revision, c.account]);
        }
        Ok(binding)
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
            let preconditions = conditions(h, data, Some(kind))?;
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
fn packet(s: &State, row: &Proposal) -> Result<(Value, Vec<(Id, p::CheckRequest)>), String> {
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
            let Ok(data) = target::aimed(None, &e.data.target["v1"]) else {
                continue;
            };
            let expected = conditions(live(other)?, &data, None)?;
            if !expected.is_empty() {
                checks.push((
                    other.id,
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
            if let Some(source) = c.builtin() {
                let saved = c
                    .wire
                    .as_ref()
                    .and_then(|w| w.settings.as_ref())
                    .ok_or("Missing settings")?;
                providers::validate_edit(source, saved, &put)?;
            }
            s.invalidate(id);
            let (c, mut w) = connection(s, id)?;
            w.settings = None;
            c.policies.clear();
            c.status = "Saving settings…".into();
            c.revision += 1;
            c.wire = Some(w);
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
                        Err(e) => Push::ScanFailed(e),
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
        for (id, check) in checks {
            let c = self.state.connection(id).ok_or("Missing dependency")?;
            other.push((self.protocol.client(c)?, check));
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
            for (bridge, check) in other {
                if !matches!(
                    bridge.check_preconditions(&check).await,
                    Ok(p::CheckResponse::Ok)
                ) {
                    return Push::Reply(
                        pid,
                        Err(providers::outdated(
                            "Supporting evidence could not be verified",
                        )),
                    );
                }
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
                Err(CallError::Status { status: 422, .. }) => {
                    Err("Bridge rejected the action or its preconditions".into())
                }
                Err(_) => Err("Unknown: checking the original action key".into()),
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
                let result = match client.get_action(&key).await {
                    Ok(Some(p::ActionReply::Final { outcome })) => Some(Outcome::Action(*outcome)),
                    _ => None,
                };
                Push::Reply(pid, Ok(result))
            });
        }
    }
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
            p::ActionStatus::Failed | p::ActionStatus::Rejected => {
                Err("Bridge failed or refused this action".into())
            }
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
            let results: Vec<_> = s
                .events
                .iter()
                .filter(|e| e.connection == id && e.data.target["v1"]["request_id"] == key)
                .take(30)
                .map(|e| json!({"id":e.id,"title":e.data.title,"body":e.data.body}))
                .collect();
            if r.status == p::requests::RequestStatus::Completed {
                Ok(json!({"result":r.result,"events":results})
                    .to_string()
                    .chars()
                    .take(16000)
                    .collect())
            } else {
                Err("Bridge request failed".into())
            }
        }
    };
    let at = s.id();
    let row = s
        .proposals
        .iter_mut()
        .find(|p| p.id == pid)
        .ok_or(Code::NotFound)?;
    row.payload["wire"]["outcome"] = json!(out);
    // An agent that is at work has only seen what came before its turn.
    row.payload["wire"]["answered"] = json!(at);
    if row.status == Status::Unknown {
        row.status = Status::Sending
    }
    s.dispatched(pid, reply);
    Ok(())
}
