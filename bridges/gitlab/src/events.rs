//! GitLab data as protocol events (SPEC §10, §15.1).
//!
//! Each event id comes from GitLab's own ids, so a scan of the same window gives the same ids,
//! and the same `text` and `title` while nothing changed at the source (SPEC §6.2, §10.2).

use armageddon_proto::limits::{
    MAX_CONTEXT_ITEMS, MAX_CONTEXT_TEXT_BYTES, MAX_FIELD_LIST_ITEMS, MAX_FIELD_STRING_BYTES,
    MAX_REFS, MAX_TEXT_BYTES,
};
use armageddon_proto::{Event, Timestamp, Window};
use serde_json::{Map, Value, json};

use crate::client::User;
use crate::model::{Discussion, MergeRequest, Note, Pipeline, UserRef, Version};

pub const EVENT_KINDS: [&str; 10] = [
    "change.opened",
    "change.updated",
    "change.commented",
    "change.review_requested",
    "change.approved",
    "change.unapproved",
    "change.merged",
    "change.closed",
    "pipeline.failed",
    "pipeline.succeeded",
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

/// Why the bridge reads an MR: the scan of a scope, or a request (SPEC §10.1).
#[derive(Clone, Copy, Debug)]
pub enum Origin<'a> {
    Scope(&'a str),
    /// The request's id. The SDK sets it again as it pushes the events.
    Request(&'a str),
}

/// One merge request, seen by one person, for one scan or request.
pub struct MrView<'a> {
    pub mr: &'a MergeRequest,
    pub path: String,
    me: &'a User,
    origin: Origin<'a>,
}

impl<'a> MrView<'a> {
    /// `None` when GitLab didn't say which project the MR is in.
    pub fn new(mr: &'a MergeRequest, me: &'a User, origin: Origin<'a>) -> Option<Self> {
        let full = mr.references.full.as_deref()?;
        let (path, iid) = full.rsplit_once('!')?;
        if path.is_empty() || iid != mr.iid.to_string() {
            return None;
        }
        Some(Self {
            mr,
            path: path.to_owned(),
            me,
            origin,
        })
    }

    /// An MR read by its ref: GitLab's own path for it, else the ref's.
    pub fn read(mr: &'a MergeRequest, me: &'a User, path: &str, origin: Origin<'a>) -> Self {
        Self::new(mr, me, origin).unwrap_or_else(|| Self {
            mr,
            path: path.to_owned(),
            me,
            origin,
        })
    }

    pub fn mr_ref(&self) -> String {
        format!("gitlab:mr:{}!{}", self.path, self.mr.iid)
    }

    fn note_ref(&self, note: &Note) -> String {
        format!("gitlab:note:{}!{}:{}", self.path, self.mr.iid, note.id)
    }

    fn note_url(&self, note: &Note) -> String {
        format!("{}#note_{}", self.mr.web_url, note.id)
    }

    fn subject_title(&self) -> String {
        format!("!{} {}", self.mr.iid, self.mr.title)
    }

    fn location(&self) -> Value {
        let url = self
            .mr
            .web_url
            .split_once("/-/")
            .map(|(project, _)| project.to_owned());
        json!({
            "label": self.path,
            "ref": format!("gitlab:project:{}", self.path),
            "url": url,
        })
    }

    /// The fields SPEC §15.1 lists for changes, as the MR is now.
    pub fn fields(&self) -> Map<String, Value> {
        let mr = self.mr;
        let state = match mr.state.as_str() {
            "merged" => "merged",
            "closed" => "closed",
            // GitLab's "locked" is an open MR that is being merged.
            _ => "opened",
        };
        let mut fields = Map::new();
        fields.insert("state".into(), json!(state));
        fields.insert("draft".into(), json!(mr.draft));
        fields.insert("source_branch".into(), json!(mr.source_branch));
        fields.insert("target_branch".into(), json!(mr.target_branch));
        if let Some(sha) = &mr.sha {
            fields.insert("head_sha".into(), json!(sha));
        }
        fields.insert("author".into(), json!(mr.author.username));
        // Not in SPEC §15.1: the Coder matches it against the account.
        fields.insert("author_id".into(), json!(mr.author.id.to_string()));
        let reviewers: Vec<&str> = mr.reviewers.iter().map(|r| r.username.as_str()).collect();
        fields.insert("reviewers".into(), json!(reviewers));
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
            subject: self.mr_ref(),
            subject_title: Some(self.subject_title()),
            title: None,
            text: None,
            actor: None,
            mentions_me: false,
            location: Some(self.location()),
            url: Some(self.mr.web_url.clone()),
            context: Vec::new(),
            refs: Vec::new(),
            fields: self.fields(),
        }
    }

    fn actor(&self, user: &UserRef) -> Value {
        actor(user, self.me)
    }

    fn mentions_me(&self, text: &str) -> bool {
        mentions(text, &self.me.username)
    }
}

/// The MR's own happenings in the window: opened, merged, closed.
pub fn mr_events(view: &MrView<'_>, window: Window, found: &mut Found) {
    let mr = view.mr;
    if let Some(at) = time(&mr.created_at).filter(|t| window.contains(*t)) {
        found.add(opened(view, at));
    }
    if mr.state == "merged"
        && let Some(at) = mr.merged_at.as_deref().and_then(time)
        && window.contains(at)
    {
        let id = format!("gitlab:state:{}!{}:merged", view.path, mr.iid);
        let mut draft = view.draft(id, "change.merged", at);
        draft.title = Some("Merged".to_owned());
        draft.actor = mr
            .merge_user
            .as_ref()
            .or(mr.merged_by.as_ref())
            .map(|u| view.actor(u));
        found.add(draft);
    }
    if mr.state == "closed"
        && let Some(at) = mr.closed_at.as_deref().and_then(time)
        && window.contains(at)
    {
        let id = format!("gitlab:state:{}!{}:closed:{at}", view.path, mr.iid);
        let mut draft = view.draft(id, "change.closed", at);
        draft.title = Some("Closed".to_owned());
        draft.actor = mr.closed_by.as_ref().map(|u| view.actor(u));
        found.add(draft);
    }
}

/// The MR as one event, whenever it was opened: a search hit.
pub fn opened_event(view: &MrView<'_>, found: &mut Found) {
    match time(&view.mr.created_at) {
        Some(at) => found.add(opened(view, at)),
        None => found
            .problems
            .push(format!("{}: no creation time", view.mr_ref())),
    }
}

fn opened(view: &MrView<'_>, at: Timestamp) -> Draft {
    let mr = view.mr;
    let mut draft = view.draft(view.mr_ref(), "change.opened", at);
    let description = mr.description.clone().unwrap_or_default();
    draft.title = Some(mr.title.clone());
    draft.mentions_me = view.mentions_me(&description);
    draft.refs = jira_refs(&format!("{}\n{description}", mr.title));
    draft.text = Some(description).filter(|d| !d.is_empty());
    draft.actor = Some(view.actor(&mr.author));
    draft
}

/// Comments, and the system notes that are events: review requests to the person,
/// approvals, and description changes.
pub fn discussion_events(
    view: &MrView<'_>,
    discussions: &[Discussion],
    window: Window,
    found: &mut Found,
) {
    for discussion in discussions {
        for (i, note) in discussion.notes.iter().enumerate() {
            let Some(at) = time(&note.created_at).filter(|t| window.contains(*t)) else {
                continue;
            };
            let draft = if note.system {
                system_note(view, note, at)
            } else {
                Some(comment(
                    view,
                    note,
                    discussion.notes.get(..i).unwrap_or_default(),
                    at,
                ))
            };
            if let Some(draft) = draft {
                found.add(draft);
            }
        }
    }
}

fn comment(view: &MrView<'_>, note: &Note, before: &[Note], at: Timestamp) -> Draft {
    let mut draft = view.draft(view.note_ref(note), "change.commented", at);
    draft.text = Some(note.body.clone());
    draft.actor = Some(view.actor(&note.author));
    draft.mentions_me = view.mentions_me(&note.body);
    draft.url = Some(view.note_url(note));
    draft.refs = jira_refs(&note.body);
    draft.context = before
        .iter()
        .filter(|n| !n.system)
        .map(|n| {
            json!({
                "text": cut(&n.body, MAX_CONTEXT_TEXT_BYTES),
                "id": view.note_ref(n),
                "actor": view.actor(&n.author),
                "occurred_at": time(&n.created_at),
                "url": view.note_url(n),
            })
        })
        .collect();
    if let Some(position) = &note.position {
        // A removed line has a number only in the old file, which can have another path.
        let removed = position.new_line.is_none() && position.old_line.is_some();
        let (path, other) = if removed {
            (&position.old_path, &position.new_path)
        } else {
            (&position.new_path, &position.old_path)
        };
        if let Some(path) = path.as_ref().or(other.as_ref()) {
            draft.fields.insert("path".into(), json!(path));
        }
        if let Some(line) = position.new_line.or(position.old_line) {
            draft.fields.insert("line".into(), json!(line));
        }
        if removed {
            draft.fields.insert("side".into(), json!("old"));
        }
    }
    if note.resolvable {
        draft.fields.insert("resolved".into(), json!(note.resolved));
    }
    draft
}

fn system_note(view: &MrView<'_>, note: &Note, at: Timestamp) -> Option<Draft> {
    let body = note.body.trim();
    let kind = if body.starts_with("requested review from") {
        if !view.mentions_me(body) {
            return None;
        }
        "change.review_requested"
    } else if body.starts_with("unapproved this merge request") {
        "change.unapproved"
    } else if body.starts_with("approved this merge request") {
        "change.approved"
    } else if body.starts_with("changed the description") {
        "change.updated"
    } else {
        return None;
    };
    let mut draft = view.draft(view.note_ref(note), kind, at);
    draft.text = Some(body.to_owned());
    draft.actor = Some(view.actor(&note.author));
    draft.mentions_me = view.mentions_me(body);
    draft.url = Some(view.note_url(note));
    Some(draft)
}

/// A push: each diff version but the first, which came with the MR.
pub fn version_events(view: &MrView<'_>, versions: &[Version], window: Window, found: &mut Found) {
    version_events_with_older(view, versions, false, window, found);
}

/// Like [`version_events`], but when `has_older` is true (pagination stopped early after passing
/// `window.from()`), the MR's initial push is already older than `versions`, so no version in
/// `versions` is excluded by minimum id.
pub fn version_events_with_older(
    view: &MrView<'_>,
    versions: &[Version],
    has_older: bool,
    window: Window,
    found: &mut Found,
) {
    let first = if has_older {
        None
    } else {
        let Some(min_id) = versions.iter().map(|v| v.id).min() else {
            return;
        };
        Some(min_id)
    };
    for version in versions.iter().filter(|v| Some(v.id) != first) {
        let Some(at) = time(&version.created_at).filter(|t| window.contains(*t)) else {
            continue;
        };
        let id = format!(
            "gitlab:version:{}!{}:{}",
            view.path, view.mr.iid, version.id
        );
        let mut draft = view.draft(id, "change.updated", at);
        draft.title = Some("New commits".to_owned());
        draft.url = Some(format!("{}/diffs?diff_id={}", view.mr.web_url, version.id));
        draft
            .fields
            .insert("head_sha".into(), json!(version.head_commit_sha));
        found.add(draft);
    }
}

/// A pipeline of the MR that finished at `finished`, with the names of its failed jobs.
pub fn pipeline_event(
    view: &MrView<'_>,
    pipeline: &Pipeline,
    failed_jobs: &[String],
    finished: Timestamp,
    found: &mut Found,
) {
    let kind = match pipeline.status.as_str() {
        "failed" => "pipeline.failed",
        "success" => "pipeline.succeeded",
        _ => return,
    };
    let subject = format!("gitlab:pipeline:{}#{}", view.path, pipeline.id);
    let mut draft = view.draft(format!("{subject}:{finished}"), kind, finished);
    draft.subject = subject;
    draft.subject_title = Some(format!(
        "Pipeline #{} of !{} {}",
        pipeline.id, view.mr.iid, view.mr.title
    ));
    draft.title = Some(match (kind, failed_jobs.is_empty()) {
        ("pipeline.succeeded", _) => "Pipeline passed".to_owned(),
        (_, true) => "Pipeline failed".to_owned(),
        (_, false) => format!("Pipeline failed: {}", failed_jobs.join(", ")),
    });
    draft.url = Some(pipeline.web_url.clone());
    draft.refs.push(view.mr_ref());
    if is_sha(&pipeline.sha) {
        draft
            .refs
            .push(format!("gitlab:commit:{}@{}", view.path, pipeline.sha));
    }
    let fields = &mut draft.fields;
    fields.insert("status".into(), json!(pipeline.status));
    fields.insert("pipeline_status".into(), json!(pipeline.status));
    fields.insert("ref".into(), json!(pipeline.git_ref));
    fields.insert("sha".into(), json!(pipeline.sha));
    fields.insert("failed_jobs".into(), json!(failed_jobs));
    found.add(draft);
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

fn actor(user: &UserRef, me: &User) -> Value {
    json!({
        "id": user.id.to_string(),
        "name": user.username,
        "display_name": user.name,
        "is_me": user.id == me.id,
        "is_bot": is_bot(&user.username),
    })
}

/// The users GitLab makes for project and group access tokens.
fn is_bot(username: &str) -> bool {
    let Some((owner, rest)) = username.split_once('_') else {
        return false;
    };
    let Some((id, rest)) = rest.split_once('_') else {
        return false;
    };
    matches!(owner, "project" | "group")
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && rest.starts_with("bot")
}

/// A window that holds every happening: for a request about a whole MR.
pub fn all_time() -> Option<Window> {
    let from = Timestamp::parse("1970-01-01T00:00:00Z").ok()?;
    let to = Timestamp::parse("9999-01-01T00:00:00Z").ok()?;
    Window::new(from, to).ok()
}

pub fn time(text: &str) -> Option<Timestamp> {
    Timestamp::parse(text).ok()
}

/// The longest start of `text` that fits in `max` bytes.
pub fn cut(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

pub fn is_sha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
}

/// Whether `text` holds `@username` as a whole word.
pub fn mentions(text: &str, username: &str) -> bool {
    let wanted = format!("@{username}");
    text.match_indices(&wanted).any(|(start, _)| {
        let before = start
            .checked_sub(1)
            .and_then(|i| text.as_bytes().get(i))
            .is_some_and(|&b| is_name_byte(b));
        let rest = text
            .as_bytes()
            .get(start + wanted.len()..)
            .unwrap_or_default();
        // A dot ends a sentence, or goes on with a longer username.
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
    fn mentions_need_a_whole_username() {
        assert!(mentions("@zzz can you look?", "zzz"));
        assert!(mentions("cc @zzz.", "zzz"));
        assert!(mentions("requested review from @a, @zzz, and @b", "zzz"));
        assert!(!mentions("@zzzz look", "zzz"));
        assert!(!mentions("mail@zzz", "zzz"));
        assert!(!mentions("@zzz-team", "zzz"));
        assert!(!mentions("@zzz.bot", "zzz"));
    }

    #[test]
    fn jira_keys_become_refs() {
        assert_eq!(
            jira_refs("Closes PAY-42, see CHK-7 and PAY-42 again (PAY_X-9)"),
            [
                "jira:issue:PAY-42",
                "jira:issue:CHK-7",
                "jira:issue:PAY_X-9"
            ]
        );
        assert!(jira_refs("UTF-8, SHA-256, X-1, PAY-0, aPAY-4, PAY-4a, pay-4").is_empty());
    }

    #[test]
    fn bots_are_access_token_users() {
        assert!(is_bot("project_123_bot_8f2a"));
        assert!(is_bot("group_7_bot"));
        assert!(!is_bot("dana"));
        assert!(!is_bot("project_x_bot"));
        assert!(!is_bot("robot_123_bot"));
    }

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut("héllo", 2), "h");
        assert_eq!(cut("héllo", 3), "hé");
        assert_eq!(cut("abc", 10), "abc");
    }
}
