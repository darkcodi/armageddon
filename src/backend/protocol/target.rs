//! What a lookup or draft goes to. An agent names a stored event by its number, or any item of
//! a connected bridge by its reference. The payload, the checks and the card are all made from
//! the v1 data that `State::destination` returns.
use super::*;
use crate::event;
use p::text::{cleaned, is_escaped};
use stale::changed as fresh;
use std::borrow::Cow;

const NAME_IT: &str = "Use the number of an event or the item's reference";
const COMMENTED: &str = "change.commented";

/// The arguments of a bridge tool.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    event: Option<Value>,
    item: Option<Value>,
    #[serde(default)]
    body: Value,
    in_reply_to: Option<Value>,
    #[serde(default)]
    depends_on: Vec<Value>,
}
enum Named {
    Event(Id),
    Item(String),
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn deleted(e: &Event) -> bool {
    e.data.target["deleted"] == true
}
fn v1(e: &Event) -> &Value {
    &e.data.target["v1"]
}
/// What an event brings along from its thread, by its reference.
fn earlier<'a>(e: &'a Event, id: &str) -> Option<&'a Value> {
    let mut rows = v1(e)["context"].as_array()?.iter();
    rows.find(|row| row["id"] == id)
}
fn called(actor: &Value) -> Option<String> {
    Some(cleaned(&event::called(actor)?, 60))
}
/// What an event calls the person with this ID, who did it, spoke before it in the thread or has
/// to do with the ticket.
fn person(e: &Event, id: &str) -> Option<String> {
    let v = v1(e);
    let before = v["context"].as_array().into_iter().flatten();
    let mut people = [&v["actor"]]
        .into_iter()
        .chain(before.map(|row| &row["actor"]));
    if let Some(who) = people.find(|who| who["id"] == id) {
        return called(who);
    }
    let mut keys = ["assignee", "reporter"].into_iter();
    let key = keys.find(|key| v["fields"][key] == id)?;
    Some(cleaned(text(&v["fields"][format!("{key}_name")]), 60))
}
/// A link that fits on a card, with every odd character spelled out. Nothing for another one.
fn link(url: &str) -> String {
    let url = url::Url::parse(url).ok().filter(ingest::safe);
    let url = url.map(String::from).filter(|url| url.len() <= 500);
    url.unwrap_or_default()
}
fn kind(p: &Proposal) -> &str {
    match &p.change {
        Change::Read(k) | Change::Action(k) => k,
        _ => "",
    }
}
fn result(p: &Proposal) -> &Value {
    &p.payload["wire"]["outcome"]["result"]
}
pub(in crate::backend) fn system(c: &Connection) -> &str {
    let hello = c.wire.as_ref().and_then(|w| w.hello.as_ref());
    hello.map_or("", |h| h.system.as_str())
}

/// Whether the body is the whole payload in JSON: a bridge's own kinds, and the standard ones
/// that no form is made for here.
pub(in crate::backend) fn own_format(kind: &str) -> bool {
    let known = "thread object search message.reply message.send message.react ticket.comment \
        ticket.transition ticket.assign change.diff change.comment change.approve";
    kind != RESOLVE && !known.split(' ').any(|k| k == kind)
}

/// Whether a draft for a thread resolves it. The other one reopens it.
pub(super) fn resolves(body: &str) -> Result<bool, String> {
    match body.trim() {
        "resolve" => Ok(true),
        "reopen" => Ok(false),
        _ => Err("Put resolve or reopen in body.".into()),
    }
}

/// How an agent names what `kind` goes to on this bridge.
pub(in crate::backend) fn example(c: &Connection, kind: &str) -> String {
    match (c.builtin(), kind) {
        (Some(Source::GitLab), "object") => {
            "gitlab:mr:group/project!123 or gitlab:pipeline:group/project#456"
        }
        (Some(Source::GitLab), RESOLVE) => "gitlab:note:group/project!123:456",
        (Some(Source::GitLab), _) => "gitlab:mr:group/project!123",
        (Some(Source::Jira), _) => "jira:issue:PAY-42",
        (Some(Source::Sentry), _) => "sentry:issue:4500123",
        (Some(Source::Slack), "message.send") => {
            "slack:channel:C0123ABCDEF or slack:user:U0123ABCDEF"
        }
        (Some(Source::Slack), _) => "slack:msg:C0123ABCDEF:1700000000.000100",
        (Some(Source::Splunk), "object") => "splunk:query:checkout-errors",
        (Some(Source::Splunk), _) => "splunk:event:main~8~4E1F:8:31@1700000000123",
        _ => return format!("{}:type:key", system(c)),
    }
    .into()
}

/// The item that `kind` uses from an event. A pipeline's changes and discussion are those of
/// its merge request, and a log line isn't the watched search that found it.
fn subject<'a>(kind: Option<&str>, v1: &'a Value) -> Result<&'a str, String> {
    let (id, subject) = (text(&v1["id"]), text(&v1["subject"]));
    match kind {
        Some("thread" | "object") if id.starts_with("splunk:event:") => Ok(id),
        None | Some("thread" | "change.diff" | "change.comment" | "change.approve")
            if subject.starts_with("gitlab:pipeline:") =>
        {
            stale::merge_request(v1).ok_or_else(|| "This pipeline doesn't belong to a merge request. Name a merge request, such as gitlab:mr:group/project!123.".into())
        }
        _ => Ok(subject),
    }
}
/// Whether `kind` has something to work with in this event.
pub(in crate::backend) fn applies(kind: &str, e: &Event) -> bool {
    if kind == RESOLVE {
        return v1(e)["kind"] == COMMENTED && v1(e)["fields"]["resolved"].is_boolean();
    }
    !v1(e).is_object() || subject(Some(kind), v1(e)).is_ok()
}
/// The event's v1 data with that item as its subject.
pub(super) fn aimed<'a>(kind: Option<&str>, v1: &'a Value) -> Result<Cow<'a, Value>, String> {
    let to = subject(kind, v1)?;
    if v1["subject"] == to {
        return Ok(Cow::Borrowed(v1));
    }
    let to = json!(to);
    let mut v1 = v1.clone();
    v1["subject"] = to;
    Ok(Cow::Owned(v1))
}
/// Exactly where `kind` goes from an event.
fn place<'a>(kind: &str, v1: &'a Value) -> Result<&'a str, String> {
    match kind {
        "message.send" => Ok(text(&v1["location"]["ref"])),
        "message.react" => Ok(text(&v1["id"])),
        _ => subject(Some(kind), v1),
    }
}

/// What a comment is part of, as far as its reference says so.
fn parent(c: &Connection, r: &str) -> Option<String> {
    use gitlab_bridge::requests::Target as GitLab;
    use jira_bridge::requests::Target as Jira;
    use sentry_bridge::requests::Target as Sentry;
    match c.builtin()? {
        Source::GitLab => match GitLab::parse(r)? {
            GitLab::Note { path, iid, .. } => Some(format!("gitlab:mr:{path}!{iid}")),
            _ => None,
        },
        Source::Jira => match Jira::parse(r)? {
            Jira::Comment { key, .. } => Some(format!("jira:issue:{key}")),
            Jira::Issue { .. } => None,
        },
        Source::Sentry => match Sentry::parse(r)? {
            Sentry::Comment { issue, .. } | Sentry::Activity { issue, .. } => {
                Some(format!("sentry:issue:{issue}"))
            }
            Sentry::Issue(_) => None,
        },
        _ => None,
    }
}

/// What the built-in bridge itself would refuse, asked before the person sees a card.
pub(super) fn problem(c: &Connection, wire: &Value) -> Option<String> {
    let source = c.builtin()?;
    if !system(c).eq_ignore_ascii_case(source.name()) {
        return None;
    }
    let problems = if let Ok(a) = serde_json::from_value(wire["action"].clone()) {
        match source {
            Source::GitLab => gitlab_bridge::actions::check(&a),
            Source::Jira => jira_bridge::actions::check(&a),
            Source::Sentry => sentry_bridge::actions::check(&a),
            Source::Slack => slack_bridge::actions::check(&a),
            _ => vec![],
        }
    } else {
        let call = serde_json::from_value(wire["request"].clone()).ok()?;
        match source {
            Source::GitLab => gitlab_bridge::requests::check(&call, None),
            Source::Jira => jira_bridge::requests::check(&call, None),
            Source::Sentry => sentry_bridge::requests::check(&call, None),
            Source::Slack => slack_bridge::requests::check(&call, None),
            Source::Splunk => splunk_bridge::requests::check(&call, None),
            _ => vec![],
        }
    };
    let first = problems.first()?;
    Some(format!("{}: {}", first.path, first.message))
}

impl State {
    /// The v1 data that the payload and the checks are made from, as the draft was written for it.
    pub(super) fn destination(&self, p: &Proposal) -> Result<Value, String> {
        if let Some(i) = &p.item {
            let fields = &p.payload["binding"]["basis"]["item"];
            return Ok(json!({"id":i.id,"subject":i.id,"location":{"ref":i.id},"fields":fields}));
        }
        let e = p.target_event().and_then(|id| self.event(id));
        let data = calls::known(p, e.ok_or("Missing bridge target")?);
        if data["deleted"] == true {
            return Err("Deleted event".into());
        }
        Ok(aimed(Some(kind(p)), &data)?.into_owned())
    }

    /// Where a bridge operation goes: the connection and the exact item there.
    pub(in crate::backend) fn place(&self, p: &Proposal) -> Option<(Id, String)> {
        if let Some(item) = &p.item {
            return Some((item.connection, item.id.clone()));
        }
        Some(self.goes(kind(p), self.event(p.target_event()?)?))
    }
    /// A lookup, as the agent that made it knows it.
    pub(in crate::backend) fn request(&self, p: &Proposal) -> Value {
        let kind = match &p.change {
            Change::Tool(tool) => tool,
            _ => kind(p),
        };
        let id = crate::backend::claude::proposal_id(p.id);
        let mut request = json!({"proposal_id":id,"kind":kind});
        let at = self.place(p);
        if let Some(bridge) = at.as_ref().map(|(id, _)| format!("connection-{id}")) {
            request["bridge"] = json!(bridge);
        }
        if let Some((_, item)) = at.filter(|(_, item)| !item.is_empty() && kind != "search") {
            request["item"] = json!(item);
        }
        if !p.body.is_empty() {
            let part = event::cut(&p.body, 512);
            request["body"] = json!(part.as_deref().unwrap_or(&p.body));
        }
        request
    }
    /// Whether two of a kind go to the same place and answer the same comment there.
    pub(in crate::backend) fn same_target(&self, a: &Proposal, b: &Proposal) -> bool {
        let reply = |p: &Proposal| p.reply.as_ref().map(|r| r.id.clone());
        let place = self.place(a);
        place.is_some() && place == self.place(b) && reply(a) == reply(b)
    }
    pub(in crate::backend) fn goes(&self, kind: &str, e: &Event) -> (Id, String) {
        let to = place(kind, v1(e)).ok().filter(|to| !to.is_empty());
        let to = to.or_else(|| e.data.target["object"].as_str());
        let to = to.map_or_else(|| format!("event {}", e.id), Into::into);
        (e.connection, to)
    }

    /// Whether the workstream has the item that `kind` uses from this event.
    fn within(&self, stream: Id, kind: &str, e: &Event) -> bool {
        let about = subject(Some(kind), v1(e)).unwrap_or_default();
        let linked = |other: &Event| {
            other.links.contains(&stream)
                && other.connection == e.connection
                && subject(Some(kind), v1(other)) == Ok(about)
        };
        e.links.contains(&stream)
            || !e.removed_links.contains(&stream)
                && !about.is_empty()
                && self.events.iter().any(linked)
    }

    /// Whether this is for something that the workstream doesn't have.
    pub(in crate::backend) fn outside(&self, p: &Proposal, c: &Connection) -> bool {
        // Without a workstream there is nothing to be outside of. That is only so for a lookup.
        if p.stream == 0 && matches!(p.change, Change::Read(_)) {
            return false;
        }
        let event = p.target_event().and_then(|id| self.event(id));
        !event.is_some_and(|e| self.within(p.stream, kind(p), e)) || self.strays(p, c)
    }

    /// Whether the JSON of a bridge's own kind names an item that the workstream doesn't have.
    /// The event given with it is only context.
    fn strays(&self, p: &Proposal, c: &Connection) -> bool {
        if !own_format(kind(p)) {
            return false;
        }
        let linked = |e: &&Event| e.connection == c.id && e.links.contains(&p.stream);
        let ours = |to: &str| {
            self.events.iter().filter(linked).any(|e| {
                let named = [&v1(e)["id"], &v1(e)["subject"], &v1(e)["location"]["ref"]];
                named.into_iter().any(|r| r == to)
            })
        };
        let body: Value = serde_json::from_str(&p.body).unwrap_or_default();
        let mut parts = vec![&body];
        while let Some(part) = parts.pop() {
            match part {
                Value::Array(rows) => parts.extend(rows),
                Value::Object(fields) => parts.extend(fields.values()),
                Value::String(s) => {
                    let item = p::Ref::try_from(s.as_str()).is_ok_and(|r| r.system() == system(c));
                    if item && !ours(s) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Turns what an agent asks for into an exact target, or says what is wrong with it.
    /// `cited` are the events it names as sources.
    pub(in crate::backend) fn aim(
        &self,
        t: &Task,
        c: &Connection,
        change: &Change,
        observed: Id,
        call: Value,
        cited: Vec<Id>,
    ) -> Result<Action, String> {
        let (kind, read) = match change {
            Change::Read(k) => (k.as_str(), true),
            Change::Action(k) => (k.as_str(), false),
            _ => return Err("Unsupported bridge operation".into()),
        };
        let call: Call = serde_json::from_value(call)
            .map_err(|e| format!("{e}. {NAME_IT} as event or item, and put the text in body."))?;
        if read && (call.in_reply_to.is_some() || !call.depends_on.is_empty()) {
            return Err("A lookup takes only event or item, and body.".into());
        }
        if call.in_reply_to.is_some() && kind != "change.comment" {
            return Err("Only change.comment takes in_reply_to.".into());
        }
        let own_format = own_format(kind);
        let mut a = Action {
            observed: Some(observed),
            kind: kind.into(),
            body: match &call.body {
                Value::Null => String::new(),
                Value::String(s) => s.clone(),
                v @ Value::Object(_) if own_format || kind == "change.comment" => {
                    serde_json::to_string_pretty(v).map_err(|_| "Invalid body")?
                }
                _ => return Err("body has to be text.".into()),
            },
            ..Default::default()
        };
        a.aim.turn = Some(t.id);
        a.aim.requester = read.then_some(t.id);
        let mut answers = call.in_reply_to.clone().filter(|v| !v.is_null());
        // The bridge's own form of a comment. It can name a line of the diff.
        let mut line = false;
        if kind == "change.comment" && a.body.trim_start().starts_with('{') {
            let mut form = calls::form(&a.body)?;
            form.retain(|_, v| !v.is_null());
            let known = |k: &&String| matches!(k.as_str(), "text" | "position" | "in_reply_to");
            if let Some(key) = form.keys().find(|k| !known(k)) {
                let key = cleaned(key, 60);
                return Err(format!(
                    "A comment has only text and position in body, not {key}. {NAME_IT} for its merge request."
                ));
            }
            answers = form.remove("in_reply_to").or(answers);
            line = form.contains_key("position");
            if line && answers.is_some() {
                return Err("An answer to a comment takes only text, no position.".into());
            }
            a.body = if line {
                serde_json::to_string_pretty(&form).map_err(|_| "Invalid body")?
            } else {
                form.get("text").map(text).unwrap_or_default().into()
            };
        }
        match kind {
            "thread" | "object" | "change.diff" => a.body.clear(),
            "change.approve" if matches!(a.body.trim(), "" | "approve") => a.body.clear(),
            "change.approve" => {
                return Err(
                    "An approval has no text. Leave body out, and propose a comment separately."
                        .into(),
                );
            }
            RESOLVE => {
                a.body = if resolves(&a.body)? {
                    "resolve"
                } else {
                    "reopen"
                }
                .into();
            }
            _ if a.body.trim().is_empty() => {
                return Err(match kind {
                    "search" => "Put what to search for in body.",
                    _ if own_format => "Put the JSON object that this kind takes in body.",
                    _ => "Put the text or the new value in body.",
                }
                .into());
            }
            _ if a.body.len() > 16_384 => {
                return Err("body is over 16,384 bytes. Shorten it.".into());
            }
            _ => {}
        }
        let answers = answers.map(|v| self.named(c, kind, &v)).transpose()?;
        let nowhere = Item {
            connection: c.id,
            ..Default::default()
        };
        match (&call.event, &call.item) {
            // The query says it all.
            _ if kind == "search" => a.aim.item = Some(nowhere),
            (Some(_), Some(_)) => return Err("Give either event or item, not both.".into()),
            (None, Some(_)) if own_format => {
                return Err("This kind names its target in body. Leave item out.".into());
            }
            (None, None) if own_format => a.aim.item = Some(nowhere),
            (None, None) => {
                return Err(format!("{NAME_IT}, such as {}.", example(c, kind)));
            }
            (Some(v), _) | (_, Some(v)) => match self.named(c, kind, v)? {
                Named::Event(id) => {
                    a.event = self.stored(c, id)?.id;
                    self.comment(c, &mut a, answers, !line)?;
                    self.recall(t.stream, c, &mut a)?;
                }
                Named::Item(_) if own_format => {
                    return Err(
                        "This kind names its target in body. event takes the number of an event."
                            .into(),
                    );
                }
                Named::Item(r) => {
                    let part = self.resolve(t.stream, c, &mut a, r)?;
                    self.comment(c, &mut a, answers.or(part), false)?;
                    self.recall(t.stream, c, &mut a)?;
                }
            },
        }
        // Only the form can carry a text that would be taken for one.
        if kind == "change.comment" && !line && a.aim.reply.is_none() && a.body.starts_with('{') {
            a.body = json!({"text":a.body}).to_string();
        }
        a.depends_on = cited;
        for v in &call.depends_on {
            match self.named(c, kind, v)? {
                Named::Event(id) if self.event(id).is_some_and(|e| !deleted(e)) => {
                    a.depends_on.push(id);
                }
                _ => return Err("depends_on takes the numbers of stored events.".into()),
            }
        }
        a.depends_on.sort_unstable();
        a.depends_on.dedup();
        a.depends_on
            .retain(|id| a.aim.item.is_some() || *id != a.event);
        if a.depends_on.len() > 25 {
            return Err("Cite at most 25 events.".into());
        }
        Ok(a)
    }

    /// The same for what a Lead without tools proposes for a comment in its reply. It knows only
    /// events, and an answer to one of them belongs into its thread.
    pub(in crate::backend) fn aim_comment(&self, t: &Task, a: Action) -> Result<Action, String> {
        let c = self.event(a.event);
        let c = c.and_then(|e| self.connection(e.connection));
        let threads = matches!(a.kind.as_str(), "change.comment" | RESOLVE);
        let Some(c) = c.filter(|c| c.wire.is_some() && threads) else {
            return Ok(a);
        };
        let call = json!({"event":a.event,"body":a.body,"depends_on":a.depends_on});
        let observed = a.observed.unwrap_or(self.next);
        self.aim(t, c, &Change::Action(a.kind), observed, call, vec![])
    }

    fn named(&self, c: &Connection, kind: &str, v: &Value) -> Result<Named, String> {
        let number = |s: &str| {
            let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| s.parse().ok())?
        };
        let raw = text(v).trim();
        // Sources name an event as `gitlab:event:12`. Accept that here too.
        let own = raw.rsplit_once(':').and_then(|(_, n)| number(n));
        let own = own.filter(|&id| {
            let e = self.event(id);
            e.is_some_and(|e| crate::backend::claude::reference(e)["id"] == raw)
        });
        if let Some(id) = v.as_u64().or_else(|| number(raw)).or(own) {
            return Ok(Named::Event(id));
        }
        let good = p::Ref::try_from(raw)
            .is_ok_and(|r| r.system() == system(c) && !raw.chars().any(is_escaped));
        if !good {
            let what = cleaned(raw, 120);
            return Err(format!(
                "{} isn't an item of {}. {NAME_IT}, such as {}.",
                if what.is_empty() { "This" } else { &what },
                c.name,
                example(c, kind)
            ));
        }
        Ok(Named::Item(raw.into()))
    }
    fn stored(&self, c: &Connection, id: Id) -> Result<&Event, String> {
        let e = self
            .event(id)
            .ok_or_else(|| format!("There is no event #{id}. {NAME_IT}."))?;
        if e.connection != c.id {
            let item = v1(e)["subject"].as_str();
            let item = item.and_then(|item| p::Ref::try_from(item).ok());
            let other = self.connection(e.connection);
            return Err(match (other, item) {
                (Some(other), _) if calls::ready(other) => format!(
                    "Event #{id} is from another bridge. Use the tools of connection-{}.",
                    other.id
                ),
                // Another server can have an item of the same name.
                (Some(other), _) if other.wire.is_some() => format!(
                    "Event #{id} is from {}, which is paused, offline or signed out. Try again later.",
                    other.name
                ),
                // It can have been removed and added again since.
                (_, Some(item)) if item.system() == system(c) => format!(
                    "Event #{id} came from a bridge that isn't connected now. Name its item {item} instead."
                ),
                _ => format!("Event #{id} is from a bridge that isn't connected now."),
            });
        }
        if deleted(e) {
            return Err(format!("Event #{id} was deleted at the source."));
        }
        Ok(e)
    }
    /// The finished lookups of this workstream's agents.
    fn lookups(&self, stream: Id) -> impl Iterator<Item = &Proposal> + Clone {
        self.proposals.iter().filter(move |p| {
            p.stream == stream && p.status == Status::Sent && matches!(p.change, Change::Read(_))
        })
    }
    fn asked(&self, stream: Id, e: &Event) -> bool {
        let id = &v1(e)["request_id"];
        id.is_string()
            && self
                .lookups(stream)
                .any(|p| p.payload["wire"]["key"] == *id)
    }

    /// Takes the stored event that stands for a reference, or the reference itself when there is
    /// none. Returns the comment, when that is what the reference names.
    fn resolve(
        &self,
        stream: Id,
        c: &Connection,
        a: &mut Action,
        r: String,
    ) -> Result<Option<Named>, String> {
        let kind = a.kind.clone();
        let observed = a.observed.unwrap_or(self.next);
        let best = |fits: &dyn Fn(&Event) -> bool| {
            let events = self
                .events
                .iter()
                .filter(|e| e.connection == c.id && fresh(e) <= observed && !deleted(e) && fits(e));
            events.max_by_key(|e| {
                let ours = (e.links.contains(&stream), self.asked(stream, e));
                (ours, e.data.at, fresh(e))
            })
        };
        let goes = |to: &str| best(&|e| place(&kind, v1(e)) == Ok(to));
        let mut item = |id| {
            a.aim.item = Some(Item {
                connection: c.id,
                id,
                ..Default::default()
            });
        };
        // A post to a channel or person answers none of the messages there.
        if kind == "message.send" {
            item(r);
            return Ok(None);
        }
        if let Some(e) = goes(&r) {
            a.event = e.id;
            return Ok(None);
        }
        // The event of a comment, a message or a pipeline knows what it is part of.
        let pipeline = r.starts_with("gitlab:pipeline:");
        if let Some(e) = best(&|e| e.data.key == r || pipeline && v1(e)["subject"] == r) {
            a.event = e.id;
            return Ok((v1(e)["kind"] == COMMENTED).then_some(Named::Event(e.id)));
        }
        if let Some(to) = parent(c, &r).filter(|_| kind != "thread") {
            match goes(&to) {
                Some(e) => a.event = e.id,
                None => item(to),
            }
            let threads = matches!(kind.as_str(), "change.comment" | RESOLVE);
            return Ok(threads.then_some(Named::Item(r)));
        }
        if pipeline && kind != "object" {
            return Err(format!(
                "Armageddon doesn't know the merge request of {r}. Name the merge request, such as {}.",
                example(c, &kind)
            ));
        }
        item(r);
        Ok(None)
    }

    /// Puts a comment under the one it answers: the one the agent names, or else the target
    /// itself when `own` is set. A thread is resolved by any of its comments.
    fn comment(
        &self,
        c: &Connection,
        a: &mut Action,
        answers: Option<Named>,
        own: bool,
    ) -> Result<(), String> {
        let resolve = match a.kind.as_str() {
            "change.comment" => None,
            RESOLVE => Some(resolves(&a.body)?),
            _ => return Ok(()),
        };
        let event = self.event(a.event).filter(|_| a.aim.item.is_none());
        let own = event.filter(|e| own && v1(e)["kind"] == COMMENTED);
        let Some(answers) = answers.or(own.map(|e| Named::Event(e.id))) else {
            return match resolve {
                None => Ok(()),
                Some(_) => Err(format!(
                    "Name a review comment of the thread, by the number of its event or such as {}.",
                    example(c, RESOLVE)
                )),
            };
        };
        let change = match (&a.aim.item, event) {
            (Some(item), _) => item.id.clone(),
            (_, Some(e)) => place(&a.kind, v1(e))?.into(),
            _ => return Err("Missing action target".into()),
        };
        let other = || {
            format!(
                "That comment is on another merge request, not on {change}. Name the one it is on, or leave in_reply_to out."
            )
        };
        let of = |e: &&Event| e.connection == c.id && !deleted(e);
        let stored = match &answers {
            Named::Event(id) => Some(self.stored(c, *id)?),
            Named::Item(r) => self.events.iter().filter(of).find(|e| e.data.key == *r),
        };
        let (e, id, actor) = if let Some(e) = stored {
            if v1(e)["kind"] != COMMENTED {
                return Err("in_reply_to has to name a review comment.".into());
            }
            if v1(e)["subject"] != change {
                return Err(other());
            }
            (e, e.data.key.clone(), &v1(e)["actor"])
        } else {
            let Named::Item(r) = answers else {
                return Err("Missing comment".into());
            };
            if parent(c, &r).is_some_and(|mr| mr != change) {
                return Err(other());
            }
            // The newest comment of a thread brings the earlier ones along.
            let on_it = self.events.iter().filter(of);
            let on_it = on_it.filter(|e| v1(e)["subject"] == change);
            let threads = on_it.filter_map(|e| Some((e, earlier(e, &r)?)));
            let seen = |e: &Event| fresh(e) <= a.observed.unwrap_or(self.next);
            let newest = threads.max_by_key(|(e, _)| (seen(e), e.data.at, fresh(e)));
            let Some((e, row)) = newest else {
                return Err(format!(
                    "Armageddon doesn't know the comment {r}. Look up the thread first, then propose this again."
                ));
            };
            (e, r, &row["actor"])
        };
        if let Some(resolve) = resolve {
            match v1(e)["fields"]["resolved"].as_bool() {
                None => {
                    return Err("That comment isn't part of a thread that can be resolved.".into());
                }
                Some(resolved) if resolved == resolve => {
                    let state = if resolved { "resolved" } else { "open" };
                    return Err(format!(
                        "That thread is already {state}. If this has changed, look it up with thread first."
                    ));
                }
                Some(_) => {}
            }
        }
        // The card shows that comment or its thread, and an edit of it has to reach the draft.
        a.event = e.id;
        a.aim.item = None;
        let mine = actor["is_me"] == true;
        let who = called(actor).filter(|_| !mine);
        let what = if let Some(resolve) = resolve {
            let verb = if resolve { "Resolve" } else { "Reopen" };
            let whose = match who {
                _ if mine => "your".into(),
                Some(who) => format!("{who}’s"),
                None => "a".into(),
            };
            format!("{verb} {whose} thread")
        } else if mine {
            "Reply to your comment".into()
        } else {
            format!("Reply to {}", who.as_deref().unwrap_or("a comment"))
        };
        let on = self.heading(c.id, &change).map_or(String::new(), |(t, _)| {
            // “!118 Fix login” is named in full further down.
            let bare = t.split_once(' ').filter(|(n, _)| n.starts_with('!'));
            format!(" on {}", bare.map_or(t.as_str(), |(_, t)| t))
        });
        a.aim.reply = Some(Reply {
            id,
            title: format!("{what}{on}"),
        });
        Ok(())
    }

    /// An item's title and link, from the newest event that has them.
    fn heading(&self, connection: Id, to: &str) -> Option<(String, String)> {
        let events = self.events.iter().rev();
        let mut events = events.filter(|e| e.connection == connection && !deleted(e));
        events.find_map(|e| {
            let titles = [&v1(e)["subject_title"], &v1(e)["title"]].map(text);
            let title = titles.into_iter().find(|t| !t.is_empty())?;
            if v1(e)["subject"] == to {
                let url = e.data.url.split('#').next().unwrap_or_default();
                return Some((cleaned(title, 200), link(url)));
            }
            // “Pipeline #77 of !118 Fix login”
            let (_, title) = title.split_once(" of ")?;
            (subject(None, v1(e)) == Ok(to)).then(|| (cleaned(title, 200), String::new()))
        })
    }

    /// Adds the title of a named item. The bridge checks the head commit or status of a target once
    /// more before it acts, so nothing can be proposed for one that the agent doesn't know.
    fn recall(&self, stream: Id, c: &Connection, a: &mut Action) -> Result<(), String> {
        let event = self.event(a.event).filter(|_| a.aim.item.is_none());
        let data = event.map(|e| aimed(Some(&a.kind), v1(e))).transpose()?;
        let to = match (&a.aim.item, &data) {
            (Some(item), _) => item.id.clone(),
            (_, Some(data)) => text(&data["subject"]).into(),
            _ => return Err("Missing action target".into()),
        };
        if let Some(item) = &mut a.aim.item {
            let looked = self.lookups(stream).filter(|p| {
                let wire = &p.payload["wire"];
                kind(p) == "object"
                    && wire["bridge"] == c.id
                    && wire["request"]["params"]["ref"] == to
            });
            if let Some(object) = looked.last().map(result) {
                item.title = cleaned(text(&object["title"]), 200);
                item.url = link(text(&object["url"]));
            } else if a.kind != "message.send"
                && let Some(heading) = self.heading(c.id, &to)
            {
                (item.title, item.url) = heading;
            }
        }
        if a.aim.requester.is_some() {
            return Ok(());
        }
        let knows = |field| self.is_told(a, &(c.id, to.clone()), field);
        let ready = match (system(c), a.kind.as_str()) {
            ("gitlab", "change.comment" | "change.approve" | RESOLVE) => knows(stale::COMMIT),
            ("jira" | "sentry", "ticket.comment" | "ticket.transition" | "ticket.assign") => {
                knows(stale::STATUS)
            }
            (_, "message.reply" | "message.react") => {
                data.is_some_and(|d| d["occurred_at"].is_string())
            }
            _ => true,
        };
        if !ready {
            let off = Self::withheld(c, &Change::Read("object".into())).is_some();
            let look = match a.kind.starts_with("message.") {
                true => "Look it up with thread",
                // The events of this workstream tell it as well.
                false if off => "Find its events with events_search",
                false => "Look it up with object",
            };
            return Err(format!(
                "You haven't seen the current state of {to}. {look} first, then propose this again."
            ));
        }
        Ok(())
    }

    /// The name of a person or channel, so that a wrong ID can be noticed. A bridge gives the ID
    /// itself where it doesn't know the name.
    fn name(&self, c: &Connection, r: &str) -> String {
        let (_, item) = r.split_once(':').unwrap_or_default();
        let (kind, id) = item.split_once(':').unwrap_or_default();
        let known = |name: &String| {
            !name.is_empty() && name.trim_start_matches('#') != id && !event::is_you(name)
        };
        let events = self.events.iter().rev().filter(|e| e.connection == c.id);
        let mut names = events.filter_map(|e| {
            let place = &v1(e)["location"];
            if place["ref"] == r {
                return Some(cleaned(text(&place["label"]), 200));
            }
            person(e, id).filter(|_| kind == "user")
        });
        let watched = || {
            let hello = c.wire.as_ref()?.hello.as_ref()?;
            let scope = hello.scopes.iter().find(|s| s.id.as_str() == item)?;
            Some(cleaned(&scope.label, 200)).filter(known)
        };
        let name = names.find(known).or_else(watched);
        name.unwrap_or_else(|| "Name unknown".into())
    }

    /// A compact destination for comment cards. Use the structured target, never a
    /// URL found in the draft, the formatted target text or supporting evidence.
    pub(crate) fn comment_mr(&self, q: &Proposal) -> Option<(String, Option<url::Url>)> {
        let target = self.review_target(q)?;
        let gitlab_bridge::requests::Target::Mr { path, iid } =
            gitlab_bridge::requests::Target::parse(&target.subject)?
        else {
            return None;
        };
        let (title, raw) = if let Some(item) = &q.item {
            (item.title.clone(), item.url.clone())
        } else {
            let e = self.event(q.target_event()?)?;
            if v1(e)["subject"] == target.subject {
                let title = v1(e)["subject_title"].as_str().unwrap_or(&e.data.title);
                (title.to_owned(), e.data.url.clone())
            } else {
                // The target of a pipeline comment is its MR, not the pipeline.
                self.heading(target.bridge, &target.subject)
                    .unwrap_or_default()
            }
        };
        let mut label = format!("{path}!{iid}");
        let title = title.strip_prefix(&format!("!{iid} ")).unwrap_or(&title);
        if q.reply.is_none() && !title.trim().is_empty() {
            label.push_str(" · ");
            label.push_str(&event::line(title, 300));
        }

        // A comment or a version may have a note anchor or a diff query.
        let url = url::Url::parse(&raw)
            .ok()
            .filter(ingest::safe)
            .and_then(|mut url| {
                let route = url.path().trim_end_matches('/');
                let mr = route.strip_suffix("/diffs").unwrap_or(route).to_owned();
                if !mr.ends_with(&format!("/{path}/-/merge_requests/{iid}")) {
                    return None;
                }
                url.set_path(&mr);
                url.set_query(None);
                url.set_fragment(None);
                Some(url)
            });
        Some((label, url))
    }

    /// The lines of a card that say where it goes.
    pub(in crate::backend) fn target_text(&self, c: &Connection, p: &Proposal) -> String {
        let kind = kind(p);
        let data = self.destination(p).unwrap_or_default();
        let mut to = place(kind, &data).unwrap_or_default();
        let event = p.target_event().and_then(|id| self.event(id));
        let (mut title, url) = match (&p.item, event) {
            (Some(item), _) => (item.title.clone(), item.url.clone()),
            (_, Some(_)) if kind == "message.send" => Default::default(),
            (_, Some(e))
                if !v1(e).is_object()
                    || v1(e)["subject"] == data["subject"]
                    || e.data.key == to =>
            {
                (cleaned(&event::headline(e), 640), e.data.url.clone())
            }
            (_, Some(e)) => self.heading(e.connection, to).unwrap_or_default(),
            _ => Default::default(),
        };
        if kind == "message.send" && title.is_empty() {
            title = self.name(c, to);
        }
        // An event's own link can be to a comment, “…/118#note_902”. An answer has the link of
        // the one it is for, and what is for the merge request as a whole has none of them.
        let mut url = url.as_str();
        if let (Some(reply), Some(e)) = (&p.reply, event) {
            to = &reply.id;
            if e.data.key != reply.id {
                url = earlier(e, to).map_or("", |row| text(&row["url"]));
            }
        } else if kind.starts_with("change.") {
            url = url.split('#').next().unwrap_or_default();
        }
        let check = match (&p.change, kind.split_once('.')) {
            (Change::Action(_), _) if stale::for_commit(kind) => text(&data["fields"]["head_sha"]),
            (Change::Action(_), Some(("ticket", _))) => text(&data["fields"]["status"]),
            _ => "",
        };
        // The text of an assignment is the person's reference, or else “me”.
        let who = match p::Ref::try_from(p.body.as_str()) {
            Ok(_) if kind == "ticket.assign" => self.name(c, &p.body),
            _ => String::new(),
        };
        let from = format!("{} · {} · {}", c.name, c.address, c.account);
        let check = cleaned(check, 200);
        let lines = [&from, &title, &link(url), to, &check, &who];
        let lines: Vec<_> = lines.into_iter().filter(|l| !l.is_empty()).collect();
        lines.join("\n")
    }
}
