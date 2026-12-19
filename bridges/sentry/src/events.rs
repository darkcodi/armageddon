//! Sentry data as protocol events (SPEC §10, §15.1).
//!
//! Each event id comes from Sentry's own ids, so a scan of the same window gives the same ids,
//! and the same `text` and `title` while nothing changed at the source (SPEC §6.2, §10.2).

use armageddon_proto::limits::{
    MAX_CONTEXT_ITEMS, MAX_CONTEXT_TEXT_BYTES, MAX_FIELD_LIST_ITEMS, MAX_FIELD_STRING_BYTES,
    MAX_REFS, MAX_TEXT_BYTES,
};
use armageddon_proto::{Event, Timestamp, Window};
use serde_json::{Map, Value, json};

use crate::client::User;
use crate::model::{Activity, Issue};

pub const EVENT_KINDS: [&str; 4] = [
    "alert.fired",
    "alert.resolved",
    "ticket.assigned",
    "ticket.commented",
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
    me: &'a User,
    origin: Origin<'a>,
}

impl<'a> IssueView<'a> {
    pub fn new(issue: &'a Issue, me: &'a User, origin: Origin<'a>) -> Self {
        Self { issue, me, origin }
    }

    pub fn issue_ref(&self) -> String {
        issue_ref(&self.issue.id)
    }

    fn activity_ref(&self, activity: &Activity) -> String {
        format!("sentry:activity:{}:{}", self.issue.id, activity.id)
    }

    fn comment_ref(&self, activity: &Activity) -> String {
        format!("sentry:comment:{}:{}", self.issue.id, activity.id)
    }

    /// The issue's Activity tab, where Sentry shows every activity.
    fn activity_url(&self) -> String {
        format!("{}/activity/", self.issue.permalink.trim_end_matches('/'))
    }

    fn subject_title(&self) -> String {
        format!("{} {}", self.issue.short_id, self.issue.title)
    }

    fn location(&self) -> Value {
        let project = &self.issue.project;
        // The project's issue list, at the web address the permalink names.
        let url = self
            .issue
            .permalink
            .split_once("/issues/")
            .map(|(web, _)| format!("{web}/issues/?project={}", project.id));
        json!({
            "label": project.slug,
            "ref": format!("sentry:project:{}", project.slug),
            "url": url,
        })
    }

    /// SPEC §15.1's fields for alerts and tickets, as the issue is now.
    pub fn fields(&self) -> Map<String, Value> {
        let issue = self.issue;
        let mut fields = Map::new();
        if let Some(severity) = severity(issue) {
            fields.insert("severity".into(), json!(severity));
        }
        fields.insert("alert_name".into(), json!(issue.title));
        if let Some(count) = issue.count {
            fields.insert("count".into(), json!(count));
        }
        fields.insert("status".into(), json!(issue.status));
        let optional = [
            ("substatus", &issue.substatus),
            ("level", &issue.level),
            ("priority", &issue.priority),
            ("culprit", &issue.culprit),
        ];
        for (key, value) in optional {
            if let Some(value) = value {
                fields.insert(key.into(), json!(value));
            }
        }
        fields.insert("short_id".into(), json!(issue.short_id));
        fields.insert("project".into(), json!(issue.project.slug));
        if let Some(users) = issue.user_count {
            fields.insert("user_count".into(), json!(users));
        }
        for (key, at) in [
            ("first_seen", &issue.first_seen),
            ("last_seen", &issue.last_seen),
        ] {
            if let Some(at) = at.as_deref().and_then(time) {
                fields.insert(key.into(), json!(at));
            }
        }
        if let Some(assignee) = &issue.assigned_to {
            let name = shown(&assignee.name).map_or_else(
                || format!("{} {}", assignee.kind, assignee.id),
                str::to_owned,
            );
            fields.insert("assignee".into(), json!(name));
        }
        if let Some(unhandled) = issue.is_unhandled {
            fields.insert("is_unhandled".into(), json!(unhandled));
        }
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
            subject_title: Some(self.subject_title()),
            title: None,
            text: None,
            actor: None,
            mentions_me: false,
            location: Some(self.location()),
            url: Some(self.issue.permalink.clone()),
            context: Vec::new(),
            refs: Vec::new(),
            fields: self.fields(),
        }
    }

    fn mentions_me(&self, text: &str) -> bool {
        [&self.me.username, &self.me.name]
            .into_iter()
            .any(|name| !name.trim().is_empty() && mentions(text, name.trim()))
    }

    /// Who an activity names as the assignee: the issue knows the name of its own.
    fn assignee_name(&self, kind: &str, id: &str) -> String {
        if kind == "user" && id == self.me.id {
            return person_name(self.me);
        }
        self.issue
            .assigned_to
            .as_ref()
            .filter(|a| a.kind == kind && a.id == id)
            .and_then(|a| shown(&a.name))
            .map_or_else(|| format!("{kind} {id}"), str::to_owned)
    }
}

pub fn issue_ref(id: &str) -> String {
    format!("sentry:issue:{id}")
}

/// The issue as a new alert, at its first event: in the window, or always for a search hit.
pub fn first_seen_event(view: &IssueView<'_>, window: Option<Window>, found: &mut Found) {
    let Some(at) = view.issue.first_seen.as_deref().and_then(time) else {
        if window.is_none() {
            let problem = format!("{}: no first event time", view.issue_ref());
            found.problems.push(problem);
        }
        return;
    };
    if window.is_some_and(|w| !w.contains(at)) {
        return;
    }
    let mut draft = view.draft(view.issue_ref(), "alert.fired", at);
    draft.title = Some(view.issue.title.clone());
    draft.fields.insert("reason".into(), json!("new"));
    found.add(draft);
}

/// The activities in the window that are events. `activities` is newest first, as Sentry
/// gives it.
pub fn activity_events(
    view: &IssueView<'_>,
    activities: &[Activity],
    window: Window,
    found: &mut Found,
) {
    for (i, activity) in activities.iter().enumerate().rev() {
        let Some(at) = time(&activity.date_created).filter(|t| window.contains(*t)) else {
            continue;
        };
        let older = activities.get(i + 1..).unwrap_or_default();
        if let Some(draft) = activity_event(view, activity, older, at) {
            found.add(draft);
        }
    }
}

fn activity_event(
    view: &IssueView<'_>,
    activity: &Activity,
    older: &[Activity],
    at: Timestamp,
) -> Option<Draft> {
    let version = activity.text("version");
    let (kind, title, reason) = match activity.kind.as_str() {
        "note" => return comment(view, activity, older, at),
        "assigned" => return assigned(view, activity, at),
        "set_regression" => ("alert.fired", in_version("Regressed", version), "regressed"),
        "set_escalating" => ("alert.fired", "Escalating".to_owned(), "escalating"),
        "set_resolved" => ("alert.resolved", "Resolved".to_owned(), "resolved"),
        "set_resolved_in_release" => (
            "alert.resolved",
            match version {
                Some(version) => format!("Resolved in {version}"),
                None => "Resolved in the next release".to_owned(),
            },
            "in_release",
        ),
        "set_resolved_in_commit" => (
            "alert.resolved",
            "Resolved in a commit".to_owned(),
            "in_commit",
        ),
        "set_resolved_in_pull_request" => (
            "alert.resolved",
            "Resolved in a pull request".to_owned(),
            "in_pull_request",
        ),
        "set_resolved_by_age" => (
            "alert.resolved",
            "Resolved for its age".to_owned(),
            "by_age",
        ),
        _ => return None,
    };
    let mut draft = view.draft(view.activity_ref(activity), kind, at);
    draft.title = Some(title);
    draft.actor = actor(activity, view.me);
    draft.url = Some(view.activity_url());
    let key = if kind == "alert.fired" {
        "reason"
    } else {
        "resolution"
    };
    draft.fields.insert(key.into(), json!(reason));
    if let Some(version) = version {
        draft.fields.insert("version".into(), json!(version));
    }
    Some(draft)
}

fn in_version(what: &str, version: Option<&str>) -> String {
    match version {
        Some(version) => format!("{what} in {version}"),
        None => what.to_owned(),
    }
}

fn comment(
    view: &IssueView<'_>,
    activity: &Activity,
    older: &[Activity],
    at: Timestamp,
) -> Option<Draft> {
    let text = activity.text("text")?;
    let mut draft = view.draft(view.comment_ref(activity), "ticket.commented", at);
    draft.text = Some(text.to_owned());
    draft.actor = actor(activity, view.me);
    draft.mentions_me = view.mentions_me(text);
    draft.url = Some(view.activity_url());
    draft.refs = jira_refs(text);
    draft.context = older
        .iter()
        .rev()
        .filter(|a| a.kind == "note")
        .filter_map(|a| {
            Some(json!({
                "text": cut(a.text("text")?, MAX_CONTEXT_TEXT_BYTES),
                "id": view.comment_ref(a),
                "actor": actor(a, view.me),
                "occurred_at": time(&a.date_created),
                "url": view.activity_url(),
            }))
        })
        .collect();
    Some(draft)
}

fn assigned(view: &IssueView<'_>, activity: &Activity, at: Timestamp) -> Option<Draft> {
    let id = activity.text("assignee")?;
    let kind = activity.text("assigneeType").unwrap_or("user");
    let name = view.assignee_name(kind, id);
    let mut draft = view.draft(view.activity_ref(activity), "ticket.assigned", at);
    draft.title = Some(format!("Assigned to {name}"));
    draft.actor = actor(activity, view.me);
    draft.url = Some(view.activity_url());
    let fields = &mut draft.fields;
    fields.insert("assignee".into(), json!(name));
    fields.insert("assignee_type".into(), json!(kind));
    // Not in SPEC §15.1: the Coder matches it against the account.
    fields.insert("assignee_id".into(), json!(id));
    Some(draft)
}

/// SPEC §15.1's severity: from the issue's priority, and `fatal` is always critical.
fn severity(issue: &Issue) -> Option<&'static str> {
    if issue.level.as_deref() == Some("fatal") {
        return Some("critical");
    }
    match issue.priority.as_deref() {
        Some("high") => return Some("high"),
        Some("medium") => return Some("medium"),
        Some("low") => return Some("low"),
        _ => {}
    }
    match issue.level.as_deref()? {
        "error" => Some("high"),
        "warning" => Some("medium"),
        "info" => Some("info"),
        "debug" | "sample" => Some("low"),
        _ => None,
    }
}

/// An actor: a person, or an integration. Sentry's own changes, such as an auto-resolve, have
/// none.
fn actor(activity: &Activity, me: &User) -> Option<Value> {
    if let Some(user) = &activity.user {
        return Some(json!({
            "id": user.id,
            "name": person_name(user),
            "display_name": shown(&user.name),
            "is_me": user.id == me.id,
        }));
    }
    let app = activity.sentry_app.as_ref()?;
    Some(json!({
        "id": format!("app:{}", app.slug),
        "name": app.slug,
        "display_name": shown(&app.name),
        "is_bot": true,
    }))
}

/// A name to show. Sentry's usernames and names are often emails, which events leave out.
fn shown(name: &str) -> Option<&str> {
    Some(name.trim()).filter(|n| !n.is_empty() && !n.contains('@'))
}

fn person_name(user: &User) -> String {
    shown(&user.username)
        .or_else(|| shown(&user.name))
        .map_or_else(|| format!("user {}", user.id), str::to_owned)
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
            "text_format": text.map(|_| "markdown"),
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

/// A window that holds every happening: for a request about a whole issue.
pub fn all_time() -> Option<Window> {
    let from = Timestamp::parse("1970-01-01T00:00:00Z").ok()?;
    let to = Timestamp::parse("9999-01-01T00:00:00Z").ok()?;
    Window::new(from, to).ok()
}

pub fn time(text: &str) -> Option<Timestamp> {
    Timestamp::parse(text).ok()
}

/// `at` in whole seconds: Sentry's search takes at most 6 digits of a fraction.
pub fn search_time(at: Timestamp) -> String {
    let text = at.to_string();
    match text.split_once('.') {
        Some((whole, _)) => format!("{whole}Z"),
        None => text,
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

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
}

/// Whether `text` holds `@name` as a whole word.
pub fn mentions(text: &str, name: &str) -> bool {
    let wanted = format!("@{name}");
    text.match_indices(&wanted).any(|(start, _)| {
        let before = start
            .checked_sub(1)
            .and_then(|i| text.as_bytes().get(i))
            .is_some_and(|&b| is_name_byte(b));
        let rest = text
            .as_bytes()
            .get(start + wanted.len()..)
            .unwrap_or_default();
        // A dot ends a sentence, or goes on with a longer name.
        let continues = match rest {
            [b'.', next, ..] => is_name_byte(*next),
            [b, ..] => *b != b'.' && is_name_byte(*b),
            [] => false,
        };
        !before && !continues
    })
}

/// Words that look like a Jira key but name a standard.
const NOT_JIRA: [&str; 10] = [
    "AES", "CVE", "GPL", "HTTP", "ISO", "RFC", "RSA", "SHA", "TLS", "UTF",
];

/// Jira keys in `text`, such as PAY-42, as refs in the Jira bridge's form (SPEC §6.1).
pub fn jira_refs(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut refs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let starts_word = i == 0 || !bytes.get(i - 1).is_some_and(|b| b.is_ascii_alphanumeric());
        if !starts_word || !bytes.get(i).is_some_and(u8::is_ascii_uppercase) {
            i += 1;
            continue;
        }
        let key_end = i + bytes
            .get(i..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || **b == b'_')
            .count();
        let digits = bytes
            .get(key_end + 1..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let end = key_end + 1 + digits;
        let project = text.get(i..key_end).unwrap_or_default();
        let ends_word = !bytes.get(end).is_some_and(|b| b.is_ascii_alphanumeric());
        if bytes.get(key_end) == Some(&b'-')
            && (2..=10).contains(&project.len())
            && digits > 0
            && bytes.get(key_end + 1) != Some(&b'0')
            && ends_word
            && !NOT_JIRA.contains(&project)
        {
            let key = format!("jira:issue:{}", text.get(i..end).unwrap_or_default());
            if !refs.contains(&key) {
                refs.push(key);
            }
            i = end;
        } else {
            i = key_end.max(i + 1);
        }
    }
    refs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_need_a_whole_name() {
        assert!(mentions("@zward can you look?", "zward"));
        assert!(mentions("cc @Zed Ward.", "Zed Ward"));
        assert!(!mentions("@zwards look", "zward"));
        assert!(!mentions("mail@zward", "zward"));
    }

    #[test]
    fn jira_keys_become_refs() {
        assert_eq!(
            jira_refs("Fixed by PAY-42, see CHK-7 (UTF-8)"),
            ["jira:issue:PAY-42", "jira:issue:CHK-7"]
        );
    }

    #[test]
    fn search_times_have_whole_seconds() {
        let at = |s: &str| Timestamp::parse(s).unwrap();
        assert_eq!(
            search_time(at("2026-12-15T09:50:00Z")),
            "2026-12-15T09:50:00Z"
        );
        assert_eq!(
            search_time(at("2026-12-15T09:50:00.123456789Z")),
            "2026-12-15T09:50:00Z"
        );
    }

    #[test]
    fn emails_are_never_shown() {
        assert_eq!(shown(" Zed Ward "), Some("Zed Ward"));
        assert_eq!(shown("zed@example.com"), None);
        assert_eq!(shown(""), None);
    }

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut("héllo", 2), "h");
        assert_eq!(cut("abc", 10), "abc");
    }
}
