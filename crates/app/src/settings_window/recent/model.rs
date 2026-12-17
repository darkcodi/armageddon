//! Keep only the columns we draw. Params, gist, arbitrary errors and
//! credentials don't belong in the page state or the hover text.
use armageddon_proto::{
    ActionKind, ErrorCode, ErrorDetail, IdempotencyKey, RequestId, Timestamp,
    local_api::{Bridge, ProposalId, recent::*},
};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Request(RequestId),
    Action(IdempotencyKey, ProposalId, ActionKind),
}

impl Key {
    pub fn id(&self) -> &str {
        match self {
            Self::Request(id) => id.as_str(),
            Self::Action(id, ..) => id.as_str(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Request(RequestState),
    Action(ActionState),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub key: Key,
    pub at: Timestamp,
    pub who: &'static str,
    pub what: String,
    pub state: State,
    pub outcome: String,
    pub detail: Option<String>,
    pub receipt: Option<String>,
}

fn who(by: Asker) -> &'static str {
    use armageddon_proto::local_api::proposals::AgentRole::*;
    match by {
        Asker::You => "You",
        Asker::Daemon => "Daemon",
        Asker::Policy => "Autonomy",
        Asker::Agent { role } => match role {
            Triage => "Triage",
            Summarize => "Summarize",
            Drafter => "Drafter",
            Assistant => "Assistant",
            Investigator => "Investigator",
            Reviewer => "Reviewer",
            Coder => "Coder",
        },
    }
}

fn safe(raw: &str) -> String {
    let s = armageddon_proto::text::cleaned(raw, 160);
    if s.contains("armb_") || raw.contains("armb_") {
        "[redacted]".into()
    } else {
        s
    }
}

fn hint(params: &Value, name: &str) -> Option<String> {
    params
        .get(name)?
        .as_str()
        .map(safe)
        .filter(|s| !s.is_empty())
}

fn request(kind: &str, label: Option<&str>, params: &Value) -> String {
    let label = label.filter(|l| !l.trim().is_empty()).unwrap_or(kind);
    match kind {
        "gitlab.file" | "change.diff" if let Some(path) = hint(params, "path") => {
            if let Some(at) = hint(params, "ref") {
                format!("Read {path} at {at}")
            } else {
                format!("Read {path}")
            }
        }
        "object" if let Some(id) = hint(params, "ref") => {
            if let Ok(reference) = id.parse::<armageddon_proto::Ref>()
                && reference.system() == "gitlab"
                && reference.ref_type() == "pipeline"
            {
                return format!("{} for {}", safe(label), reference.key());
            }
            format!("{} for {id}", safe(label))
        }
        _ => safe(label),
    }
}

fn action(kind: &str, label: Option<&str>, place: Option<String>, gist: &Value) -> String {
    let verb = match kind {
        "change.approve" => "Approve",
        "change.comment"
            if gist
                .get("in_reply_to")
                .and_then(Value::as_str)
                .is_some_and(|id| id.parse::<armageddon_proto::Ref>().is_ok()) =>
        {
            "Reply in"
        }
        "change.comment" | "ticket.comment" => "Comment on",
        "message.reply" => "Reply in",
        "message.send" => "Post in",
        "message.react" => "React to",
        _ => label.unwrap_or(kind),
    };
    if let Some(place) = place.filter(|p| !p.trim().is_empty()) {
        format!("{} {}", safe(verb), safe(&place))
    } else {
        safe(label.unwrap_or(kind))
    }
}

fn error_text(error: &ErrorDetail) -> String {
    // Only the code describes this outcome. A remote message may include
    // submitted content, access tokens or even a response body.
    match &error.code {
        ErrorCode::Other(_) => "Bridge error".into(),
        code => code.as_str().replace('_', " "),
    }
}

impl Row {
    pub fn new(item: RecentItem, bridge: &Bridge) -> Self {
        let who = who(item.by);
        let at = item.at;
        let hello = bridge.hello.as_ref();
        match item.call {
            RecentCall::Request {
                id,
                kind,
                params,
                status,
                error,
                latency_ms,
                ..
            } => {
                let label = hello
                    .and_then(|h| h.request_kinds.iter().find(|k| k.kind == kind))
                    .and_then(|k| k.label.as_deref());
                let what = request(kind.as_str(), label, &params);
                let outcome = match status {
                    RequestState::Pending => "Pending".into(),
                    RequestState::Completed => {
                        latency_ms.map_or_else(|| "Completed".into(), |ms| format!("{ms} ms"))
                    }
                    RequestState::Failed
                        if error
                            .as_ref()
                            .is_some_and(|e| e.code == ErrorCode::RateLimited) =>
                    {
                        "Rate-limited".into()
                    }
                    RequestState::Failed => "Failed".into(),
                };
                Self {
                    key: Key::Request(id),
                    at,
                    who,
                    what: safe(&what),
                    state: State::Request(status),
                    outcome,
                    detail: error
                        .as_ref()
                        .filter(|e| e.code != ErrorCode::RateLimited)
                        .map(error_text),
                    receipt: None,
                }
            }
            RecentCall::Action {
                idempotency_key,
                proposal,
                kind,
                place,
                gist,
                status,
                receipt,
                error,
                ..
            } => {
                let label = hello
                    .and_then(|h| h.action_kinds.iter().find(|k| k.kind == kind))
                    .map(|k| k.label.as_str());
                let what = action(kind.as_str(), label, place.map(|p| p.label), &gist);
                let outcome = match status {
                    ActionState::Pending => "Pending",
                    ActionState::Succeeded => "Sent",
                    ActionState::Failed => "Failed",
                    ActionState::Rejected => "Rejected",
                    ActionState::Unknown => "Unknown",
                };
                let receipt = receipt
                    .filter(|_| status == ActionState::Succeeded)
                    .and_then(|r| r.url)
                    .and_then(|link| {
                        link.web()
                            .filter(|url| {
                                url.len() <= 2048
                                    && !url.contains("armb_")
                                    && !url.chars().any(armageddon_proto::text::is_escaped)
                            })
                            .map(str::to_owned)
                    });
                Self {
                    key: Key::Action(idempotency_key, proposal, kind),
                    at,
                    who,
                    what: safe(&what),
                    state: State::Action(status),
                    outcome: outcome.into(),
                    detail: error.as_ref().map(error_text),
                    receipt,
                }
            }
        }
    }

    pub fn unknown(&self) -> Option<&IdempotencyKey> {
        match &self.key {
            Key::Action(key, ..) if self.state == State::Action(ActionState::Unknown) => Some(key),
            _ => None,
        }
    }

    pub fn same_call(&self, other: &Self) -> bool {
        self.key == other.key && self.at == other.at && self.who == other.who
    }
}
