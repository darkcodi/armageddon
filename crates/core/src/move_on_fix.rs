//! The deterministic part of the GitLab → Jira playbook (M8b).
//!
//! The store must supply current, watched events from one registration, one
//! active workstream with both links, and the two matching object receipts.
//! Repeat the checks in the writer before passing the draft to ordinary
//! proposal validation and autonomy. This module has no authority to send.

use armageddon_proto::{
    BridgeId, BridgeState, CommitSha, Fields, Hello, Ref, TextFormat, Timestamp,
    events::ChangeState,
    hello::Account,
    local_api::{
        Packet, Provenance,
        agents::review::contains_merge_request,
        bounds::MAX_LABEL_CHARS,
        events::FoundEvent,
        proposals::{ContextObject, Source},
    },
    payloads::TicketTransition,
    requests::ObjectResult,
};

/// The only proposed write is the typed transition. Everything else stays
/// local as evidence for the preview and the frozen ticket preconditions.
pub struct Draft {
    pub transition: TicketTransition,
    pub packet: Packet,
    pub objects: Vec<ContextObject>,
}

/// Require the checked Jira action and both ticket preconditions even before
/// starting the first read. Recheck when building the draft.
pub(crate) fn destination(hello: &Hello) -> Option<&Account> {
    let account = readable(hello, "jira")?;
    let action = hello
        .action_kinds
        .iter()
        .find(|k| k.kind.as_str() == "ticket.transition")?;
    ["exists", "ticket_status"]
        .iter()
        .all(|name| action.preconditions.iter().any(|p| p.as_str() == *name))
        .then_some(account)
}

fn readable<'a>(hello: &'a Hello, system: &str) -> Option<&'a Account> {
    if hello.system.as_str() != system
        || !matches!(hello.state, BridgeState::Ok | BridgeState::Degraded)
        || !hello
            .request_kinds
            .iter()
            .any(|k| k.kind.as_str() == "object")
    {
        return None;
    }
    hello.account.as_ref()
}

fn own(account: &Account, field: &str) -> bool {
    !field.trim().is_empty()
        && (account.id.as_str() == field || account.name.as_deref() == Some(field))
}

fn only<'a>(refs: &'a [Ref], kind: &str) -> Option<&'a Ref> {
    let mut matches = refs.iter().filter(|r| r.ref_type() == kind);
    let one = matches.next()?;
    matches.next().is_none().then_some(one)
}

fn number(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

/// The opening event links the issue, the pipeline links the MR, and
/// the current description must still explicitly name that fix. A passing
/// mention or a key extracted from the title is insufficient.
fn closes(text: &str, ticket: &Ref) -> bool {
    let text = text.trim_end();
    let Some(line) = text.lines().next_back() else {
        return false;
    };
    if line.starts_with(char::is_whitespace)
        || line.contains(['>', '<', '"', '“', '”'])
        || text.contains("```")
    {
        return false;
    }
    let end = line.strip_suffix('.').unwrap_or(line);
    let Some(prefix) = end.strip_suffix(ticket.key()) else {
        return false;
    };
    let Some(before) = prefix.strip_suffix("Closes ") else {
        return false;
    };
    before.is_empty() || before.ends_with(". ")
}

/// Only project paths can flow into the generated comment. Do not copy
/// titles, branches, URLs, descriptions or arbitrary source fields.
fn safe_label(s: &str) -> bool {
    s.len() <= MAX_LABEL_CHARS
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))
        && crate::token::mask_all(s) == s
}

pub struct Fix<'a> {
    pipeline: &'a FoundEvent,
    change: &'a Ref,
    ticket: &'a Ref,
    account: &'a Account,
    head: CommitSha,
}

impl<'a> Fix<'a> {
    /// Establish both ends of the link before requesting either object.
    pub fn select(
        opened: &'a FoundEvent,
        pipeline: &'a FoundEvent,
        gitlab: &'a Hello,
    ) -> Option<Self> {
        let account = readable(gitlab, "gitlab")?;
        let start = &opened.event;
        let passed = &pipeline.event;
        let actor = start.actor.as_ref()?;
        let scope = start.scope.as_ref()?;
        let change = only(&passed.refs, "mr")?;
        let ticket = only(&start.refs, "issue")?;
        let (path, _) = change.key().split_once('!')?;
        let project = Ref::try_from(format!("gitlab:project:{path}")).ok()?;
        let (key, n) = ticket.key().split_once('-')?;
        let ci = passed.fields.pipeline().ok()?;
        let head = CommitSha::try_from(ci.sha?.as_str()).ok()?;
        if opened.bridge != pipeline.bridge
            || start.kind.as_str() != "change.opened"
            || passed.kind.as_str() != "pipeline.succeeded"
            || passed.occurred_at < start.occurred_at
            || passed.scope.as_ref() != Some(scope)
            || !gitlab.scopes.iter().any(|s| &s.id == scope)
            || [opened, pipeline].into_iter().any(|row| {
                let e = &row.event;
                row.revision == 0
                    || e.deleted
                    || e.truncated
                    || e.request_id.is_some()
                    || e.id.system() != "gitlab"
                    || !gitlab.event_kinds.contains(&e.kind)
            })
            || !actor.is_me
            || actor.is_bot
            || actor.id != account.id
            || &start.subject != change
            || !contains_merge_request(&project, change)
            || !safe_label(path)
            || change.key().len() > MAX_LABEL_CHARS
            || passed.subject.system() != "gitlab"
            || passed.subject.ref_type() != "pipeline"
            || ticket.system() != "jira"
            || ticket.key().len() > MAX_LABEL_CHARS
            || !key.starts_with(|c: char| c.is_ascii_uppercase())
            || !key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || !number(n)
            || ci.status?.as_str() != "success"
            || !ci.failed_jobs.is_empty()
            || !matches!(head.as_str().len(), 40 | 64)
        {
            return None;
        }
        Some(Self {
            pipeline,
            change,
            ticket,
            account,
            head,
        })
    }

    pub fn change(&self) -> &Ref {
        self.change
    }
    pub fn ticket(&self) -> &Ref {
        self.ticket
    }
    pub fn head(&self) -> &CommitSha {
        &self.head
    }

    /// Check the first read before requesting the issue. A different
    /// branch may have a successful pipeline too.
    pub fn current(&self, change: &ContextObject) -> bool {
        self.matches(change) == Some(true)
    }

    fn matches(&self, change: &ContextObject) -> Option<bool> {
        let object = &change.object;
        let fields = object.fields.change().ok()?;
        let ci = self.pipeline.event.fields.pipeline().ok()?;
        Some(
            change.bridge == self.pipeline.bridge
                && &object.r#ref == self.change
                && change.fetched_at >= self.pipeline.event.occurred_at
                && fields.state == Some(ChangeState::Opened)
                && fields.draft != Some(true)
                && fields.head_sha?.as_str() == self.head.as_str()
                && fields.pipeline_status?.as_str() == "success"
                && own(self.account, fields.author?.as_str())
                && ci
                    .r#ref
                    .is_none_or(|branch| fields.source_branch.as_ref() == Some(&branch))
                && object.text_format.unwrap_or_default() == TextFormat::Plain
                && closes(object.text.as_ref()?.as_str(), self.ticket),
        )
    }

    pub fn draft(
        &self,
        change: &ContextObject,
        jira: &Hello,
        ticket: &ContextObject,
        at: Timestamp,
    ) -> Option<Draft> {
        let account = destination(jira)?;
        let fields = ticket.object.fields.ticket().ok()?;
        if !self.current(change)
            || ticket.bridge == change.bridge
            || &ticket.object.r#ref != self.ticket
            || fields.status?.as_str() != "In Progress"
            || !own(account, fields.assignee?.as_str())
        {
            return None;
        }
        let mr = self.change.key();
        let packet = Packet {
            why_now: format!("The pipeline passed for {mr}"),
            summary: None,
            sources: vec![
                source(
                    &change.bridge,
                    self.change,
                    mr,
                    self.head.as_str(),
                    change.fetched_at,
                ),
                source(
                    &change.bridge,
                    &self.pipeline.event.subject,
                    "Pipeline",
                    "Passed",
                    self.pipeline.event.occurred_at,
                ),
                source(
                    &ticket.bridge,
                    self.ticket,
                    self.ticket.key(),
                    "In Progress",
                    ticket.fetched_at,
                ),
            ],
            checked: vec![],
            risk: None,
            alternatives: vec![],
            provenance: Provenance::Playbook {
                name: "move-on-fix".try_into().ok()?,
            },
            prepared_at: at,
            finding: None,
        };
        packet.check().ok()?;
        Some(Draft {
            transition: TicketTransition {
                ticket: self.ticket.clone(),
                to_status: "In Review".try_into().ok()?,
                comment: Some(format!("Fix in {mr}.").try_into().ok()?),
            },
            packet,
            objects: vec![
                context(ticket, &["status"])?,
                context(change, &["head_sha", "state", "pipeline_status"])?,
            ],
        })
    }
}

fn source(bridge: &BridgeId, target: &Ref, label: &str, note: &str, at: Timestamp) -> Source {
    Source {
        bridge: Some(bridge.clone()),
        r#ref: Some(target.clone()),
        label: label.into(),
        note: Some(note.into()),
        at: Some(at),
        url: None,
    }
}

fn context(read: &ContextObject, keys: &[&str]) -> Option<ContextObject> {
    let mut fields = Fields::new();
    for key in keys {
        fields
            .insert(
                (*key).try_into().ok()?,
                read.object.fields.get(key)?.clone(),
            )
            .ok()?;
    }
    Some(ContextObject {
        bridge: read.bridge.clone(),
        fetched_at: read.fetched_at,
        object: ObjectResult {
            r#ref: read.object.r#ref.clone(),
            fields,
            title: None,
            url: None,
            text: None,
            text_format: None,
        },
    })
}

#[cfg(test)]
mod tests;
