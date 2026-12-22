//! Jira data as protocol events (SPEC §10, §15.1).
//!
//! Each event id comes from Jira's own ids, so a scan of the same window gives the same ids,
//! and the same `text` and `title` while nothing changed at the source (SPEC §6.2, §10.2).

use armageddon_proto::limits::{
    MAX_CONTEXT_ITEMS, MAX_CONTEXT_TEXT_BYTES, MAX_FIELD_LIST_ITEMS, MAX_FIELD_STRING_BYTES,
    MAX_REFS, MAX_TEXT_BYTES,
};
use armageddon_proto::{Event, Timestamp, Window};
use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::adf::{self, Plain};
use crate::client::User;
use crate::model::{self, ChangeItem, Comment, History, Issue, UserRef};
use crate::refs;

pub const EVENT_KINDS: [&str; 6] = [
    "ticket.created",
    "ticket.assigned",
    "ticket.commented",
    "ticket.mentioned",
    "ticket.transitioned",
    "ticket.updated",
];

/// What a scan found: the events, and what could not be made into one.
#[derive(Debug, Default)]
pub struct Found {
    pub events: Vec<Event>,
    pub problems: Vec<String>,
}

impl Found {
    fn add(&mut self, draft: Draft) {
        match draft.build() {
            Ok(event) => self.events.push(event),
            Err(why) => self.problems.push(why),
        }
    }
}

/// Why the bridge reads an issue: the scan of a scope, or a request (SPEC §10.1).
#[derive(Clone, Copy, Debug)]
pub enum Origin<'a> {
    Scope(&'a str),
    /// The request's id. The SDK sets it again as it pushes the events.
    Request(&'a str),
}

/// One issue, seen by one person, for one scan or request.
pub struct IssueView<'a> {
    pub issue: &'a Issue,
    site: &'a Url,
    me: &'a User,
    origin: Origin<'a>,
    description: Plain,
}

impl<'a> IssueView<'a> {
    pub fn new(issue: &'a Issue, site: &'a Url, me: &'a User, origin: Origin<'a>) -> Self {
        let description = issue
            .fields
            .description
            .as_ref()
            .map(adf::plain)
            .unwrap_or_default();
        Self {
            issue,
            site,
            me,
            origin,
            description,
        }
    }

    fn key(&self) -> &str {
        &self.issue.key
    }

    /// The description as plain text.
    pub fn description(&self) -> &str {
        &self.description.text
    }

    pub fn issue_ref(&self) -> String {
        format!("jira:issue:{}", self.key())
    }

    /// The issue's page. The site's URL ends with a slash.
    pub fn url(&self) -> String {
        format!("{}browse/{}", self.site, self.key())
    }

    fn comment_ref(&self, comment: &Comment) -> String {
        format!("jira:comment:{}:{}", self.key(), comment.id)
    }

    fn comment_url(&self, comment: &Comment) -> String {
        format!("{}?focusedCommentId={}", self.url(), comment.id)
    }

    pub fn title(&self) -> String {
        match self.issue.fields.summary.as_deref() {
            Some(summary) if !summary.is_empty() => format!("{} {summary}", self.key()),
            _ => self.key().to_owned(),
        }
    }

    fn location(&self) -> Option<Value> {
        let project = &self.issue.fields.project.as_ref()?.key;
        Some(json!({
            "label": project,
            "ref": format!("jira:project:{project}"),
            "url": format!("{}browse/{project}", self.site),
        }))
    }

    /// The fields SPEC §15.1 lists for tickets, as the issue is now. A person is their
    /// account id, which the daemon matches against the account, and a name beside it.
    pub fn fields(&self) -> Map<String, Value> {
        let f = &self.issue.fields;
        let mut fields = Map::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                fields.insert(key.into(), value);
            }
        };
        put("status", f.status.as_ref().map(|s| json!(s.name)));
        put("priority", f.priority.as_ref().map(|p| json!(p.name)));
        put("issue_type", f.issuetype.as_ref().map(|t| json!(t.name)));
        put("assignee", f.assignee.as_ref().map(|u| json!(u.account_id)));
        put("assignee_name", f.assignee.as_ref().map(|u| json!(name(u))));
        put("reporter", f.reporter.as_ref().map(|u| json!(u.account_id)));
        put("reporter_name", f.reporter.as_ref().map(|u| json!(name(u))));
        put("project", f.project.as_ref().map(|p| json!(p.key)));
        put("summary", f.summary.as_ref().map(|s| json!(s)));
        put("labels", Some(json!(f.labels)));
        put("due", f.duedate.as_ref().map(|d| json!(d)));
        put("parent", f.parent.as_ref().map(|p| json!(p.key)));
        fields
    }

    fn draft(&self, id: String, kind: &'static str, at: Timestamp) -> Draft {
        Draft {
            id,
            kind,
            occurred_at: at,
            origin: match self.origin {
                Origin::Scope(scope) => (Some(scope.to_owned()), None),
                Origin::Request(id) => (None, Some(id.to_owned())),
            },
            subject: self.issue_ref(),
            subject_title: Some(self.title()),
            title: None,
            text: None,
            actor: None,
            mentions_me: false,
            location: self.location(),
            url: Some(self.url()),
            context: Vec::new(),
            refs: Vec::new(),
            fields: self.fields(),
        }
    }

    fn actor(&self, user: &UserRef) -> Value {
        json!({
            "id": user.account_id,
            "name": name(user),
            "display_name": user.display_name,
            "is_me": user.account_id == self.me.account_id,
            "is_bot": user.account_type.as_deref() == Some("app"),
        })
    }

    /// Refs in a text of this issue, its parent first.
    fn refs(&self, text: &str, links: &[String]) -> Vec<String> {
        let parent = self.issue.fields.parent.as_ref();
        parent
            .map(|p| format!("jira:issue:{}", p.key))
            .into_iter()
            .chain(refs::refs(text, links, self.key()))
            .collect()
    }

    fn created_at(&self) -> Option<Timestamp> {
        model::time(&self.issue.fields.created)
    }

    fn creator(&self) -> Option<&UserRef> {
        let f = &self.issue.fields;
        f.creator.as_ref().or(f.reporter.as_ref())
    }
}

fn name(user: &UserRef) -> &str {
    user.display_name.as_deref().unwrap_or(&user.account_id)
}

/// The issue's creation, if it falls in the window.
pub fn created_event(view: &IssueView<'_>, window: Window, found: &mut Found) {
    if let Some(at) = view.created_at().filter(|t| window.contains(*t)) {
        found.add(created(view, at));
    }
}

/// The issue as one event, whenever it was created: a search hit.
pub fn issue_event(view: &IssueView<'_>, found: &mut Found) {
    match view.created_at() {
        Some(at) => found.add(created(view, at)),
        None => found
            .problems
            .push(format!("{}: no creation time", view.issue_ref())),
    }
}

fn created(view: &IssueView<'_>, at: Timestamp) -> Draft {
    let summary = view.issue.fields.summary.clone().unwrap_or_default();
    let description = &view.description;
    let mut draft = view.draft(view.issue_ref(), "ticket.created", at);
    draft.title = Some(summary.clone()).filter(|s| !s.is_empty());
    draft.text = Some(description.text.clone()).filter(|t| !t.is_empty());
    draft.mentions_me = description.mentions(&view.me.account_id);
    draft.actor = view.creator().map(|u| view.actor(u));
    let text = format!("{summary}\n{}", description.text);
    draft.refs = view.refs(&text, &description.links);
    draft
}

/// Jira's changelog has no entry for the assignee an issue was created with, so an issue
/// created in the window and assigned to the person then is an assignment of its own.
pub fn created_assignment(
    view: &IssueView<'_>,
    histories: &[History],
    window: Window,
    found: &mut Found,
) {
    let Some(at) = view.created_at().filter(|t| window.contains(*t)) else {
        return;
    };
    let mut ordered: Vec<&History> = histories.iter().collect();
    ordered.sort_by_key(|h| model::time(&h.created));
    let first_change = ordered
        .iter()
        .flat_map(|h| &h.items)
        .find(|item| field_key(item) == "assignee");
    let first = match first_change {
        Some(item) => item.from.clone(),
        None => view
            .issue
            .fields
            .assignee
            .as_ref()
            .map(|u| u.account_id.clone()),
    };
    if first.as_deref() != Some(view.me.account_id.as_str()) {
        return;
    }
    let id = format!("jira:assignment:{}:created", view.key());
    let mut draft = view.draft(id, "ticket.assigned", at);
    draft.title = Some(format!("Assigned to {}", view.me.display_name));
    draft.actor = view.creator().map(|u| view.actor(u));
    draft
        .fields
        .insert("assignee".into(), json!(view.me.account_id));
    draft
        .fields
        .insert("assignee_name".into(), json!(view.me.display_name));
    found.add(draft);
}

/// What one edit in the changelog says, as up to four events: a move, an assignment that
/// involves the person, a mention of them in the description, and the other changes.
pub fn history_events(
    view: &IssueView<'_>,
    histories: &[History],
    window: Window,
    found: &mut Found,
) {
    let me = view.me.account_id.as_str();
    for history in histories {
        let Some(at) = model::time(&history.created).filter(|t| window.contains(*t)) else {
            continue;
        };
        let mut drafts: Vec<(&str, Draft)> = Vec::new();
        let mut changed: Vec<&str> = Vec::new();
        let mut moved = None;
        let mut assigned = None;
        let mut mentioned = None;
        for item in &history.items {
            match field_key(item).as_str() {
                "status" => moved = Some(item),
                "assignee"
                    if item.to.as_deref() == Some(me)
                        || (item.from.as_deref() == Some(me) && item.to.is_some()) =>
                {
                    assigned = Some(item);
                }
                "description"
                    if item
                        .to_string
                        .as_deref()
                        .is_some_and(|t| refs::wiki_mentions(t, me))
                        && !item
                            .from_string
                            .as_deref()
                            .is_some_and(|t| refs::wiki_mentions(t, me)) =>
                {
                    mentioned = Some(item);
                }
                // Board order changes all the time and says nothing.
                "rank" => {}
                _ => {
                    if !changed.contains(&item.field.as_str()) {
                        changed.push(&item.field);
                    }
                }
            }
        }
        let base = |kind| {
            let mut draft = view.draft(String::new(), kind, at);
            draft.actor = history.author.as_ref().map(|u| view.actor(u));
            draft
        };
        if let Some(item) = moved {
            let mut draft = base("ticket.transitioned");
            let from = item.from_string.as_deref().unwrap_or("?");
            let to = item.to_string.as_deref().unwrap_or("?");
            draft.title = Some(format!("{from} → {to}"));
            draft.fields.insert("from_status".into(), json!(from));
            draft.fields.insert("to_status".into(), json!(to));
            drafts.push(("transitioned", draft));
        }
        if let Some(item) = assigned {
            let mut draft = base("ticket.assigned");
            let to = item.to_string.as_deref().unwrap_or("?");
            draft.title = Some(format!("Assigned to {to}"));
            let fields = &mut draft.fields;
            fields.insert("assignee".into(), json!(item.to));
            fields.insert("assignee_name".into(), json!(to));
            if let Some(from) = &item.from {
                fields.insert("previous_assignee".into(), json!(from));
                fields.insert("previous_assignee_name".into(), json!(item.from_string));
            }
            drafts.push(("assigned", draft));
        }
        if let Some(item) = mentioned {
            let mut draft = base("ticket.mentioned");
            let text = item.to_string.clone().unwrap_or_default();
            draft.title = Some("Mentioned you in the description".to_owned());
            draft.mentions_me = true;
            draft.refs = view.refs(&text, &[]);
            draft.text = Some(text);
            drafts.push(("mentioned", draft));
        }
        if !changed.is_empty() {
            let mut draft = base("ticket.updated");
            draft.title = Some(format!("Changed {}", changed.join(", ")));
            draft.fields.insert("changed".into(), json!(changed));
            drafts.push(("updated", draft));
        }
        let id = format!("jira:changelog:{}:{}", view.key(), history.id);
        for (i, (suffix, mut draft)) in drafts.into_iter().enumerate() {
            draft.id = if i == 0 {
                id.clone()
            } else {
                format!("{id}:{suffix}")
            };
            found.add(draft);
        }
    }
}

/// Comments made in the window. One that mentions the person is a mention.
pub fn comment_events(
    view: &IssueView<'_>,
    comments: &[Comment],
    window: Window,
    found: &mut Found,
) {
    let mut ordered: Vec<(&Comment, Option<Timestamp>, Plain)> = comments
        .iter()
        .map(|c| {
            let body = c.body.as_ref().map(adf::plain).unwrap_or_default();
            (c, model::time(&c.created), body)
        })
        .collect();
    ordered.sort_by_key(|(c, at, _)| (*at, c.id.clone()));
    ordered.dedup_by(|a, b| a.0.id == b.0.id);
    for (i, (comment, at, body)) in ordered.iter().enumerate() {
        let Some(at) = at.filter(|t| window.contains(*t)) else {
            continue;
        };
        let mentions_me = body.mentions(&view.me.account_id);
        let kind = if mentions_me {
            "ticket.mentioned"
        } else {
            "ticket.commented"
        };
        let mut draft = view.draft(view.comment_ref(comment), kind, at);
        draft.text = Some(body.text.clone());
        draft.mentions_me = mentions_me;
        draft.actor = comment.author.as_ref().map(|u| view.actor(u));
        draft.url = Some(view.comment_url(comment));
        draft.refs = view.refs(&body.text, &body.links);
        draft.context = context(view, ordered.get(..i).unwrap_or_default());
        found.add(draft);
    }
}

/// The description, then the comments before this one, oldest first.
fn context(view: &IssueView<'_>, before: &[(&Comment, Option<Timestamp>, Plain)]) -> Vec<Value> {
    let mut items = Vec::new();
    if !view.description.text.is_empty() {
        items.push(json!({
            "text": cut(&view.description.text, MAX_CONTEXT_TEXT_BYTES),
            "id": view.issue_ref(),
            "actor": view.issue.fields.reporter.as_ref().map(|u| view.actor(u)),
            "occurred_at": view.created_at(),
            "url": view.url(),
        }));
    }
    for (comment, at, body) in before {
        items.push(json!({
            "text": cut(&body.text, MAX_CONTEXT_TEXT_BYTES),
            "id": view.comment_ref(comment),
            "actor": comment.author.as_ref().map(|u| view.actor(u)),
            "occurred_at": at,
            "url": view.comment_url(comment),
        }));
    }
    items
}

/// The changelog's id for a field, else its name, in lower case.
fn field_key(item: &ChangeItem) -> String {
    let field = item.field.to_ascii_lowercase();
    if field == "rank" {
        return field;
    }
    item.field_id
        .as_deref()
        .map_or(field, str::to_ascii_lowercase)
}

/// An event before its limits are applied and its types are checked.
struct Draft {
    id: String,
    kind: &'static str,
    occurred_at: Timestamp,
    /// The scope, or the request id.
    origin: (Option<String>, Option<String>),
    subject: String,
    subject_title: Option<String>,
    title: Option<String>,
    text: Option<String>,
    actor: Option<Value>,
    mentions_me: bool,
    location: Option<Value>,
    url: Option<String>,
    context: Vec<Value>,
    refs: Vec<String>,
    fields: Map<String, Value>,
}

impl Draft {
    fn build(self) -> Result<Event, String> {
        let (text, truncated) = match &self.text {
            Some(text) => {
                let kept = cut(text, MAX_TEXT_BYTES);
                (Some(kept), kept.len() < text.len())
            }
            None => (None, false),
        };
        let mut refs: Vec<&String> = Vec::new();
        for r in &self.refs {
            if !refs.contains(&r) && refs.len() < MAX_REFS {
                refs.push(r);
            }
        }
        let skip = self.context.len().saturating_sub(MAX_CONTEXT_ITEMS);
        let context = self.context.get(skip..).unwrap_or_default();
        let fields: Map<String, Value> = self
            .fields
            .into_iter()
            .map(|(key, value)| (key, bounded(value)))
            .collect();
        let value = json!({
            "id": self.id,
            "kind": self.kind,
            "occurred_at": self.occurred_at,
            "scope": self.origin.0,
            "request_id": self.origin.1,
            "subject": self.subject,
            "subject_title": self.subject_title,
            "title": self.title,
            "text": text,
            "text_format": text.map(|_| "plain"),
            "actor": self.actor,
            "mentions_me": self.mentions_me,
            "location": self.location,
            "url": self.url,
            "context": context,
            "refs": refs,
            "fields": fields,
            "truncated": truncated,
        });
        let event: Event =
            serde_json::from_value(value).map_err(|e| format!("event {}: {e}", self.id))?;
        if let Some(problem) = event.check().first() {
            return Err(format!(
                "event {}: {}: {}",
                self.id, problem.path, problem.message
            ));
        }
        Ok(event)
    }
}

/// A window that holds every happening: for a request about a whole issue.
pub fn all_time() -> Option<Window> {
    let from = Timestamp::parse("1970-01-01T00:00:00Z").ok()?;
    let to = Timestamp::parse("9999-01-01T00:00:00Z").ok()?;
    Window::new(from, to).ok()
}

/// A field value cut to SPEC §18's limits.
pub fn bounded(value: Value) -> Value {
    match value {
        Value::String(s) => json!(cut(&s, MAX_FIELD_STRING_BYTES)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .take(MAX_FIELD_LIST_ITEMS)
                .map(bounded)
                .collect(),
        ),
        other => other,
    }
}

/// The longest start of `text` that fits in `max` bytes.
pub fn cut(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut("héllo", 2), "h");
        assert_eq!(cut("héllo", 3), "hé");
        assert_eq!(cut("abc", 10), "abc");
    }

    #[test]
    fn jira_times_read_as_timestamps() {
        let at = model::time("2026-12-15T10:00:00.000+0000").unwrap();
        assert_eq!(at, Timestamp::parse("2026-12-15T10:00:00Z").unwrap());
        let at = model::time("2026-12-15T12:30:00.000+0230").unwrap();
        assert_eq!(at, Timestamp::parse("2026-12-15T10:00:00Z").unwrap());
        assert!(model::time("2026-12-15").is_none());
    }

    #[test]
    fn issue_keys_are_checked() {
        assert!(model::is_issue_key("PAY-42"));
        assert!(model::is_issue_key("OPS_2-7"));
        for bad in ["PAY", "PAY-", "PAY-0", "PAY-01", "pay-1", "PAY-1/x", "P-1"] {
            assert!(!model::is_issue_key(bad), "{bad}");
        }
    }
}
