//! Slack messages as protocol events (SPEC §10, §15.1).
//!
//! An event id is the message's channel and ts, so each scan gives the same ids. The text
//! is the connector's text with Slack's markup made readable, the same in each scope.

use std::collections::HashSet;
use std::time::Duration;

use armageddon_proto::limits::{
    MAX_CONTEXT_ITEMS, MAX_CONTEXT_TEXT_BYTES, MAX_FIELD_LIST_ITEMS, MAX_FIELD_STRING_BYTES,
    MAX_REFS, MAX_TEXT_BYTES,
};
use armageddon_proto::{Event, Timestamp};
use serde_json::{Map, Value, json};

use crate::messages::{Message, is_ts, render};
use crate::slack::Profile;

pub const DM: &str = "message.dm";
pub const MENTION: &str = "message.mention";
pub const THREAD_REPLY: &str = "message.thread_reply";
pub const CHANNEL: &str = "message.channel";
pub const EVENT_KINDS: [&str; 4] = [DM, MENTION, THREAD_REPLY, CHANNEL];

const MAX_SUBJECT_TITLE: usize = 80;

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

/// Why the bridge reads a message: the scan of a scope, or a request (SPEC §10.1).
#[derive(Clone, Copy, Debug)]
pub enum Origin<'a> {
    Scope(&'a str),
    /// The request's id. The SDK sets it again as it pushes the events.
    Request(&'a str),
}

/// Who reads, where Slack lives, and why.
#[derive(Clone, Copy, Debug)]
pub struct View<'a> {
    pub me: &'a Profile,
    /// The workspace's base URL, e.g. https://acme.slack.com, once the bridge knows it.
    pub workspace: Option<&'a str>,
    pub origin: Origin<'a>,
}

/// Where a message is, as the event's location shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub channel: String,
    pub label: String,
    /// A DM or a group DM: each of its messages is a `message.dm`.
    pub dm: bool,
}

impl Place {
    /// A channel the search or a thread named: its label says if it is a DM.
    pub fn named(channel: &str, label: Option<&str>) -> Self {
        let dm = is_dm(channel, label);
        Self {
            channel: channel.to_owned(),
            label: if dm {
                "Direct message".to_owned()
            } else {
                channel_label(label, channel)
            },
            dm,
        }
    }
}

/// A DM's id starts with D. A group DM shows as DM, Group DM, or its mpdm- name.
pub fn is_dm(channel: &str, label: Option<&str>) -> bool {
    channel.starts_with('D')
        || label.is_some_and(|l| {
            let l = l.trim_start_matches('#');
            l == "DM" || l.starts_with("Group DM") || l.starts_with("mpdm-")
        })
}

/// The other people in a DM, by name.
pub fn dm_label(message: &Message, me: &str) -> String {
    let names: Vec<&str> = message
        .participants
        .iter()
        .filter(|(id, _)| id != me)
        .map(|(_, name)| name.as_str())
        .collect();
    if names.is_empty() {
        "Direct message".to_owned()
    } else {
        names.join(", ")
    }
}

/// The workspace's base URL, from a permalink such as https://acme.slack.com/archives/...
pub fn workspace_of(message: &Message) -> Option<String> {
    let host = message
        .permalink
        .as_deref()?
        .strip_prefix("https://")?
        .split_once('/')?
        .0;
    let slack = host.ends_with(".slack.com")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    slack.then(|| format!("https://{host}"))
}

pub fn channel_label(label: Option<&str>, id: &str) -> String {
    match label {
        Some(label) if label.starts_with('#') => label.to_owned(),
        Some(label) => format!("#{label}"),
        None => format!("#{id}"),
    }
}

/// What an event holds besides the message itself.
#[derive(Clone, Copy, Debug)]
pub struct Around<'a> {
    pub kind: &'static str,
    /// The thread's root, when the bridge has it.
    pub root: Option<&'a Message>,
    /// The messages before this one that explain it, oldest first.
    pub context: &'a [&'a Message],
}

impl View<'_> {
    pub fn mentions_me(&self, message: &Message) -> bool {
        let id = &self.me.id;
        message.raw.contains(&format!("<@{id}>")) || message.raw.contains(&format!("<@{id}|"))
    }

    pub fn is_mine(&self, message: &Message) -> bool {
        message.user.as_deref() == Some(self.me.id.as_str())
    }

    /// The kind of a message in a watched channel. A mention wins, the same as in the
    /// mentions scope, so both scopes send the same kind for it.
    pub fn channel_kind(&self, message: &Message, took_part: bool) -> &'static str {
        if self.mentions_me(message) {
            MENTION
        } else if message.is_reply() && took_part {
            THREAD_REPLY
        } else {
            CHANNEL
        }
    }

    /// The events of one thread, its root first. `done` holds the ts already sent.
    pub fn thread_events(
        &self,
        place: &Place,
        thread: &[Message],
        keep: impl Fn(&Message) -> bool,
        done: &mut HashSet<String>,
        found: &mut Found,
    ) {
        let Some((root, replies)) = thread.split_first() else {
            return;
        };
        if keep(root) && done.insert(root.ts.clone()) {
            let around = Around {
                kind: self.kind(place, root, false),
                root: Some(root),
                context: &[],
            };
            self.event(place, root, around, found);
        }
        for (i, reply) in replies.iter().enumerate() {
            if !keep(reply) || !done.insert(reply.ts.clone()) {
                continue;
            }
            let before = replies.get(..i).unwrap_or_default();
            let took_part = self.is_mine(root) || before.iter().any(|m| self.is_mine(m));
            let recent = before.len().saturating_sub(MAX_CONTEXT_ITEMS - 1);
            let mut context: Vec<&Message> = vec![root];
            context.extend(before.get(recent..).unwrap_or_default());
            let around = Around {
                kind: self.kind(place, reply, took_part),
                root: Some(root),
                context: &context,
            };
            self.event(place, reply, around, found);
        }
    }

    fn kind(&self, place: &Place, message: &Message, took_part: bool) -> &'static str {
        if place.dm {
            DM
        } else {
            self.channel_kind(message, took_part)
        }
    }

    pub fn event(&self, place: &Place, message: &Message, around: Around<'_>, found: &mut Found) {
        let id = msg_ref(&message.channel, &message.ts);
        let Some(at) = ts_time(&message.ts) else {
            found
                .problems
                .push(format!("{id}: a ts that is not a time"));
            return;
        };
        let root_ts = message.thread_ts.as_deref().unwrap_or(&message.ts);
        let root = around.root.filter(|r| r.ts == root_ts);
        let text = render(&message.raw);
        let subject_title = match root.map(|r| first_line(&render(&r.raw))) {
            Some(line) if !line.is_empty() => format!("{}: {line}", place.label),
            _ => place.label.clone(),
        };
        let mut fields = Map::new();
        if !message.reactions.is_empty() {
            let reactions: Vec<String> = message
                .reactions
                .iter()
                .map(|(name, count)| format!("{name}:{count}"))
                .collect();
            fields.insert("reactions".into(), json!(reactions));
        }
        found.add(Draft {
            id,
            kind: around.kind,
            occurred_at: at,
            origin: match self.origin {
                Origin::Scope(scope) => (Some(scope.to_owned()), None),
                Origin::Request(id) => (None, Some(id.to_owned())),
            },
            subject: msg_ref(&message.channel, root_ts),
            subject_title: Some(subject_title),
            refs: refs(&message.raw, &text),
            text: Some(text).filter(|t| !t.trim().is_empty()),
            actor: self.actor(message),
            mentions_me: self.mentions_me(message),
            location: Some(json!({
                "ref": format!("slack:channel:{}", place.channel),
                "label": place.label,
                "url": self.workspace.map(|w| format!("{w}/archives/{}", place.channel)),
            })),
            url: self.url(message),
            context: around
                .context
                .iter()
                .filter_map(|m| self.context_item(m))
                .collect(),
            fields,
        });
    }

    fn actor(&self, message: &Message) -> Option<Value> {
        let id = message.user.as_ref()?;
        Some(json!({
            "id": id,
            "name": message.user_name.as_deref().unwrap_or(id),
            "is_me": id == &self.me.id,
            "is_bot": message.bot,
        }))
    }

    fn url(&self, message: &Message) -> Option<String> {
        if let Some(permalink) = &message.permalink {
            return Some(permalink.clone());
        }
        let workspace = self.workspace?;
        let p = message.ts.replace('.', "");
        let base = format!("{workspace}/archives/{}/p{p}", message.channel);
        Some(
            match message.thread_ts.as_deref().filter(|_| message.is_reply()) {
                Some(root) => format!("{base}?thread_ts={root}&cid={}", message.channel),
                None => base,
            },
        )
    }

    fn context_item(&self, message: &Message) -> Option<Value> {
        let text = render(&message.raw);
        if text.trim().is_empty() {
            return None;
        }
        Some(json!({
            "id": msg_ref(&message.channel, &message.ts),
            "text": cut(&text, MAX_CONTEXT_TEXT_BYTES),
            "actor": self.actor(message),
            "occurred_at": ts_time(&message.ts),
            "url": self.url(message),
        }))
    }
}

pub fn msg_ref(channel: &str, ts: &str) -> String {
    format!("slack:msg:{channel}:{ts}")
}

/// The time of a Slack ts, to the microsecond.
pub fn ts_time(ts: &str) -> Option<Timestamp> {
    if !is_ts(ts) {
        return None;
    }
    let (secs, micros) = ts.split_once('.')?;
    let secs: u64 = secs.parse().ok()?;
    let micros: u32 = micros.parse().ok()?;
    let epoch = Timestamp::parse("1970-01-01T00:00:00Z").ok()?.as_jiff();
    let at = epoch.checked_add(Duration::new(secs, micros * 1000)).ok()?;
    Some(Timestamp::from(at))
}

/// A whole-second bound for the connector, a second wider than `at` on the given side.
pub fn bound(at: Timestamp, wider: i64) -> String {
    (at.as_jiff().as_second() + wider).to_string()
}

fn first_line(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut short: String = line.trim().chars().take(MAX_SUBJECT_TITLE).collect();
    if line.trim().chars().count() > MAX_SUBJECT_TITLE {
        short.push('…');
    }
    short
}

/// Refs to what a message names: Jira keys, GitLab MRs and other Slack messages.
pub fn refs(raw: &str, text: &str) -> Vec<String> {
    let mut refs = jira_refs(text);
    for url in urls(raw) {
        let found = gitlab_mr_ref(url).or_else(|| slack_msg_ref(url));
        if let Some(r) = found.filter(|r| !refs.contains(r)) {
            refs.push(r);
        }
    }
    refs
}

/// The link targets in Slack's markup: `<https://...|label>` and `<https://...>`.
fn urls(raw: &str) -> impl Iterator<Item = &str> {
    raw.split('<').skip(1).filter_map(|part| {
        let (inner, _) = part.split_once('>')?;
        let target = inner.split_once('|').map_or(inner, |(t, _)| t);
        target.starts_with("https://").then_some(target)
    })
}

/// https://gitlab.example.com/pay/api/-/merge_requests/118 is gitlab:mr:pay/api!118.
fn gitlab_mr_ref(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (_host, path) = rest.split_once('/')?;
    let (project, tail) = path.split_once("/-/merge_requests/")?;
    let iid: String = tail.chars().take_while(char::is_ascii_digit).collect();
    let segment_ok = |s: &str| {
        !s.is_empty()
            && !s.bytes().all(|b| b == b'.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    let ok = project.split('/').count() >= 2
        && project.split('/').all(segment_ok)
        && !iid.is_empty()
        && !iid.starts_with('0');
    ok.then(|| format!("gitlab:mr:{project}!{iid}"))
}

/// https://acme.slack.com/archives/C0123/p1797333600000100 is slack:msg:C0123:1797333600.000100.
fn slack_msg_ref(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if !host.ends_with(".slack.com") {
        return None;
    }
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    let mut parts = path.split('/');
    let (Some("archives"), Some(channel), Some(p), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let digits = p.strip_prefix('p')?;
    if digits.len() < 7 || !channel.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let (secs, micros) = digits.split_at_checked(digits.len() - 6)?;
    let ts = format!("{secs}.{micros}");
    is_ts(&ts).then(|| msg_ref(channel, &ts))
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
fn bounded(value: Value) -> Value {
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

    fn me() -> Profile {
        Profile {
            id: "U07ZZZ0WARD".into(),
            username: Some("zzz".into()),
            real_name: Some("Zed Ward".into()),
        }
    }

    fn message(ts: &str, user: &str, raw: &str) -> Message {
        Message {
            channel: "C0PAY00001".into(),
            channel_label: Some("#pay-team".into()),
            ts: ts.into(),
            user: Some(user.into()),
            user_name: Some(user.to_lowercase()),
            raw: raw.into(),
            ..Message::default()
        }
    }

    fn place() -> Place {
        Place {
            channel: "C0PAY00001".into(),
            label: "#pay-team".into(),
            dm: false,
        }
    }

    #[test]
    fn a_ts_is_a_time_to_the_microsecond() {
        let at = ts_time("1797328800.000100").unwrap();
        assert_eq!(
            at.as_jiff(),
            Timestamp::parse("2026-12-15T10:00:00.0001Z")
                .unwrap()
                .as_jiff()
        );
        assert_eq!(ts_time("1797328800"), None);
        assert_eq!(bound(at, -1), "1797328799");
    }

    #[test]
    fn a_reply_is_an_event_of_its_thread() {
        let me = me();
        let view = View {
            me: &me,
            workspace: Some("https://acme.slack.com"),
            origin: Origin::Scope("channel:C0PAY00001"),
        };
        let root = message(
            "1797328800.000100",
            "U07ZZZ0WARD",
            "Release is Thursday\nanything blocking?",
        );
        let mut reply = message(
            "1797328860.000200",
            "U0DANA0001",
            "<@U0SAM00001|sam> PAY-42 is <https://gitlab.example.com/pay/api/-/merge_requests/118|!118>",
        );
        reply.thread_ts = Some(root.ts.clone());
        reply.reactions = vec![("eyes".into(), 2)];
        let mut found = Found::default();
        let kind = view.channel_kind(&reply, true);
        assert_eq!(kind, THREAD_REPLY);
        view.event(
            &place(),
            &reply,
            Around {
                kind,
                root: Some(&root),
                context: &[&root],
            },
            &mut found,
        );
        assert!(found.problems.is_empty(), "{:?}", found.problems);
        let event = serde_json::to_value(&found.events[0]).unwrap();
        assert_eq!(event["id"], "slack:msg:C0PAY00001:1797328860.000200");
        assert_eq!(event["subject"], "slack:msg:C0PAY00001:1797328800.000100");
        assert_eq!(event["subject_title"], "#pay-team: Release is Thursday");
        assert_eq!(
            event["text"],
            "@sam PAY-42 is [!118](https://gitlab.example.com/pay/api/-/merge_requests/118)"
        );
        assert_eq!(event["text_format"], "markdown");
        assert_eq!(
            event["refs"],
            json!(["jira:issue:PAY-42", "gitlab:mr:pay/api!118"])
        );
        assert_eq!(event["actor"]["id"], "U0DANA0001");
        assert_eq!(event["actor"].get("is_me"), None);
        assert_eq!(event.get("mentions_me"), None);
        assert_eq!(
            event["url"],
            "https://acme.slack.com/archives/C0PAY00001/p1797328860000200?thread_ts=1797328800.000100&cid=C0PAY00001"
        );
        assert_eq!(event["location"]["ref"], "slack:channel:C0PAY00001");
        assert_eq!(event["fields"]["reactions"], json!(["eyes:2"]));
        assert_eq!(
            event["context"][0]["text"],
            "Release is Thursday\nanything blocking?"
        );
        assert_eq!(event["context"][0]["actor"]["is_me"], true);
    }

    #[test]
    fn a_mention_wins_over_the_other_kinds() {
        let me = me();
        let view = View {
            me: &me,
            workspace: None,
            origin: Origin::Scope("channel:C0PAY00001"),
        };
        let mut reply = message("1797328860.000200", "U0DANA0001", "<@U07ZZZ0WARD|zzz> look");
        reply.thread_ts = Some("1797328800.000100".into());
        assert_eq!(view.channel_kind(&reply, true), MENTION);
        let plain = message("1797328860.000200", "U0DANA0001", "<@U07ZZZ0WARDX> look");
        assert_eq!(view.channel_kind(&plain, true), CHANNEL);
        reply.raw = "look".into();
        assert_eq!(view.channel_kind(&reply, false), CHANNEL);
    }

    #[test]
    fn a_message_without_text_has_no_text() {
        let me = me();
        let view = View {
            me: &me,
            workspace: None,
            origin: Origin::Request("req_01HAAAAAAAAAAAAAAAAAAAAAAA"),
        };
        let mut found = Found::default();
        let empty = message("1797328860.000200", "U0DANA0001", "");
        let around = Around {
            kind: CHANNEL,
            root: None,
            context: &[],
        };
        view.event(&place(), &empty, around, &mut found);
        assert!(found.problems.is_empty(), "{:?}", found.problems);
        let event = serde_json::to_value(&found.events[0]).unwrap();
        assert_eq!(event.get("text"), None);
        assert_eq!(event["request_id"], "req_01HAAAAAAAAAAAAAAAAAAAAAAA");
        assert_eq!(event.get("url"), None);
    }

    #[test]
    fn links_to_slack_messages_and_mrs_are_refs() {
        let raw = "<https://acme.slack.com/archives/C0PAY00001/p1797328800000100?thread_ts=1|that> \
                   <https://gitlab.example.com/pay/api/-/merge_requests/118/diffs> \
                   <https://gitlab.example.com/pay/-/merge_requests/9> \
                   <https://evil.example.com/archives/C0PAY00001/p1797328800000100>";
        assert_eq!(
            refs(raw, ""),
            [
                "slack:msg:C0PAY00001:1797328800.000100",
                "gitlab:mr:pay/api!118"
            ]
        );
    }

    #[test]
    fn jira_keys_become_refs() {
        assert_eq!(
            jira_refs("Closes PAY-42, see CHK-7 and PAY-42 again"),
            ["jira:issue:PAY-42", "jira:issue:CHK-7"]
        );
        assert!(jira_refs("UTF-8, SHA-256, X-1, PAY-0, aPAY-4, PAY-4a, pay-4").is_empty());
    }

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut("héllo", 2), "h");
        assert_eq!(cut("héllo", 3), "hé");
        assert_eq!(cut("abc", 10), "abc");
    }
}
