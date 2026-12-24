//! The message pages of the Slack connector: channel history, a thread, search results.
//!
//! The three share one shape. A record starts with a marker line, has `Key: value` lines,
//! then the message text with each line quoted by `>`. The last quoted lines can be the
//! connector's own `Thread:` and `Reactions:` lines. Emails in the records are dropped.

use serde_json::Value;

use crate::slack;

const MAX_NAME: usize = 100;

/// One message, as the connector showed it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    /// The channel, private group or DM it is in.
    pub channel: String,
    /// `#name` for a channel, as the record or the page names it.
    pub channel_label: Option<String>,
    pub ts: String,
    /// The thread's root, when this message is a reply in a thread.
    pub thread_ts: Option<String>,
    pub user: Option<String>,
    pub user_name: Option<String>,
    pub bot: bool,
    /// The text as Slack has it: its markup (`<@U123|zzz>`) is kept.
    pub raw: String,
    pub reactions: Vec<(String, u32)>,
    pub reply_count: Option<u32>,
    pub permalink: Option<String>,
    /// For a DM: each person in it, with their id.
    pub participants: Vec<(String, String)>,
}

impl Message {
    pub fn is_reply(&self) -> bool {
        self.thread_ts.as_ref().is_some_and(|t| *t != self.ts)
    }
}

/// The messages of one answer, and the cursor of the next page if there is one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub messages: Vec<Message>,
    pub cursor: Option<String>,
    pub end: End,
    /// Slack says that the workspace's plan hides older messages.
    pub hidden: bool,
}

/// What an answer says about what comes after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum End {
    /// Nothing does, or its cursor leads there.
    #[default]
    Known,
    /// It says nothing about it.
    Silent,
    /// It says something the bridge can't read, such as a cursor of another form.
    Unclear,
}

impl Page {
    /// Whether there can be more than these messages, with no cursor for it. `limit` is how many
    /// were asked for.
    pub fn looks_cut(&self, limit: u32) -> bool {
        match self.end {
            End::Known => false,
            End::Silent => u32::try_from(self.messages.len()).map_or(true, |n| n >= limit),
            End::Unclear => true,
        }
    }
}

/// A `slack_read_channel` answer: the channel's top-level messages, newest first.
pub fn parse_history(text: &str, channel: &str) -> Result<Page, String> {
    let (body, mut page) = wrapper(text, "messages")?;
    let label = channel_header(&body, channel)?;
    page.messages = records(&body)?;
    for message in &mut page.messages {
        message.channel = channel.to_owned();
        message.channel_label.clone_from(&label);
    }
    Ok(page)
}

/// A `slack_read_thread` answer: the root first, then the replies, oldest first.
/// Asked with a reply's ts, the connector gives that reply alone, as its own root.
pub fn parse_thread(text: &str, channel: &str, asked_ts: &str) -> Result<Page, String> {
    let mut page = parse_history(text, channel)?;
    let Some(root_ts) = page.messages.first().map(|root| root.ts.clone()) else {
        return Err(format!("the thread of {asked_ts} has no messages"));
    };
    if !page.messages.iter().any(|m| m.ts == asked_ts) {
        return Err(format!("the thread does not hold {asked_ts}"));
    }
    for message in &mut page.messages {
        message.thread_ts = Some(root_ts.clone());
    }
    Ok(page)
}

/// A later page of the thread of `root`: more replies. It may start with the root again.
pub fn parse_more_replies(text: &str, channel: &str, root: &str) -> Result<Page, String> {
    let mut page = parse_history(text, channel)?;
    page.messages.retain(|m| m.ts != root);
    for message in &mut page.messages {
        message.thread_ts = Some(root.to_owned());
    }
    Ok(page)
}

/// A `slack_search_public_and_private` answer. Each record names its own channel.
pub fn parse_search(text: &str) -> Result<Page, String> {
    let (body, mut page) = wrapper(text, "results")?;
    page.messages = records(&body)?;
    if let Some(bad) = page.messages.iter().find(|m| m.channel.is_empty()) {
        return Err(format!("search result {} names no channel", bad.ts));
    }
    Ok(page)
}

/// The page text, and a page with no messages yet, from the connector's JSON.
fn wrapper(text: &str, field: &str) -> Result<(String, Page), String> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| "the answer is not the connector's JSON")?;
    let Some(body) = value.get(field).and_then(Value::as_str) else {
        return Err(format!("the answer has no {field} text"));
    };
    let pagination = value
        .get("pagination_info")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cursor = cursor(pagination);
    let hidden = value.get("is_limited") == Some(&Value::Bool(true)) || is_hidden(pagination);
    let end = if cursor.is_some() || hidden || pagination.to_ascii_lowercase().contains("no more") {
        End::Known
    } else if pagination.trim().is_empty() {
        End::Silent
    } else {
        End::Unclear
    };
    let page = Page {
        messages: Vec::new(),
        cursor,
        end,
        hidden,
    };
    Ok((body.to_owned(), page))
}

/// Whether Slack's own words, never a message's, say that the plan hides older messages.
pub fn is_hidden(words: &str) -> bool {
    let words = words.to_ascii_lowercase();
    let says = |parts: &[&str]| parts.iter().any(|part| words.contains(part));
    says(&["history_limit"])
        || (says(&["plan"]) && says(&["hidden", "hide", "limit", "upgrade", "older"]))
}

/// "... use cursor: `bmV4dF90czox`": the text between the backticks.
fn cursor(pagination: &str) -> Option<String> {
    if !pagination.contains("cursor") {
        return None;
    }
    let (_, rest) = pagination.split_once('`')?;
    let (cursor, _) = rest.split_once('`')?;
    let cursor = cursor.trim();
    let ok = !cursor.is_empty()
        && cursor.len() <= 512
        && cursor
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'=' | b'+' | b'/' | b'_' | b'-'));
    ok.then(|| cursor.to_owned())
}

/// The `#name` of "Channel: #name (C123)", the first line of a history or thread answer.
fn channel_header(body: &str, channel: &str) -> Result<Option<String>, String> {
    let first = body.lines().next().unwrap_or_default();
    let Some((label, id)) = first.strip_prefix("Channel: ").and_then(labelled) else {
        return Err("the answer has no channel header".to_owned());
    };
    if id != channel {
        return Err(format!("the answer is about {id}, not {channel}"));
    }
    Ok(label)
}

/// "#name (C123)" or "#name (ID: C123)": the label, if it is not empty, and the id.
fn labelled(text: &str) -> Option<(Option<String>, String)> {
    let (label, id) = text.trim().strip_suffix(')')?.rsplit_once(" (")?;
    let id = id.strip_prefix("ID:").unwrap_or(id).trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some((name(label), id.to_owned()))
}

#[derive(Default)]
struct Record {
    message: Message,
    body: Vec<String>,
    in_body: bool,
}

fn records(body: &str) -> Result<Vec<Message>, String> {
    let mut done: Vec<Record> = Vec::new();
    let mut current: Option<Record> = None;
    for line in body.lines() {
        if let Some(start) = start(line) {
            done.extend(current.take());
            current = Some(start);
            continue;
        }
        let Some(record) = current.as_mut() else {
            continue;
        };
        if let Some(quoted) = quoted(line) {
            record.in_body = true;
            record.body.push(quoted.to_owned());
        } else if record.in_body {
            // The text ended. The record has nothing after it.
            done.extend(current.take());
        } else if let Some((key, value)) = line.split_once(':') {
            header(&mut record.message, key.trim(), value.trim());
        }
    }
    done.extend(current);
    done.into_iter().map(finish).collect()
}

/// A line that starts a record, with what the line itself says.
fn start(line: &str) -> Option<Record> {
    let line = line.trim_end();
    let mut record = Record::default();
    if let Some(rest) = line.strip_prefix("=== Message from ") {
        // History: "=== Message from zzz <zed@example.com> (U123) at 2026-12-18 12:18:25 PST ==="
        let rest = rest.strip_suffix("===")?.trim_end();
        let (who, _local_time) = rest.rsplit_once(" at ")?;
        person(&mut record.message, who);
        return Some(record);
    }
    let thread = line == "=== THREAD PARENT MESSAGE ==="
        || (line.starts_with("--- Reply ") && line.ends_with(" ---"));
    let search = line.starts_with("### Result ");
    (thread || search).then_some(record)
}

fn quoted(line: &str) -> Option<&str> {
    if line == ">" {
        return Some("");
    }
    line.strip_prefix("> ")
}

fn header(message: &mut Message, key: &str, value: &str) {
    match key {
        "From" => person(message, value),
        "Message TS" | "Message_ts" => message.ts = value.to_owned(),
        "Channel" => {
            if let Some((label, id)) = labelled(value) {
                message.channel = id;
                message.channel_label = label;
            }
        }
        "Participants" => message.participants = participants(value),
        "Reply count" => message.reply_count = value.parse().ok(),
        "Permalink" => {
            message.permalink = value
                .strip_prefix("[link](")
                .and_then(|v| v.strip_suffix(')'))
                .filter(|url| url.starts_with("https://"))
                .map(str::to_owned);
            message.thread_ts = message
                .permalink
                .as_deref()
                .and_then(|url| query(url, "thread_ts"))
                .filter(|ts| is_ts(ts))
                .map(str::to_owned);
        }
        _ => {}
    }
}

/// "Zed Ward <zed@example.com> (ID: U123)", "DX (ID: U456)  [BOT]" or "zzz (U123)".
fn person(message: &mut Message, text: &str) {
    let mut text = text.trim();
    if let Some(rest) = text.strip_suffix("[BOT]") {
        message.bot = true;
        text = rest.trim_end();
    }
    let Some((who, id)) = text.strip_suffix(')').and_then(|t| t.rsplit_once('(')) else {
        return;
    };
    let id = id.strip_prefix("ID:").unwrap_or(id).trim();
    message.user = is_person_id(id).then(|| id.to_owned());
    // The email, in angle brackets, is never kept.
    let who = who.split_once(" <").map_or(who, |(name, _)| name);
    message.user_name = name(who);
}

fn participants(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("(ID: ") {
        let Some((id, tail)) = after.split_once(')') else {
            break;
        };
        let who = before.trim().trim_start_matches(',').trim();
        if let Some(who) = name(who)
            && is_person_id(id.trim())
        {
            found.push((id.trim().to_owned(), who));
        }
        rest = tail;
    }
    found
}

fn finish(record: Record) -> Result<Message, String> {
    let Record {
        mut message,
        mut body,
        ..
    } = record;
    if !is_ts(&message.ts) {
        return Err(format!("a message has a bad ts {:?}", message.ts));
    }
    // The connector's own lines, after the text: in either order, each at most once.
    for _ in 0..2 {
        let Some(last) = body.last() else {
            break;
        };
        if let Some(reactions) = last.strip_prefix("Reactions: ").and_then(reactions) {
            message.reactions = reactions;
        } else if last.strip_prefix("Thread: ").is_some_and(is_thread_line) {
            // The reply count is all the bridge needs, and the search says it too.
        } else {
            break;
        }
        body.pop();
    }
    while body.last().is_some_and(|l| l.trim().is_empty()) {
        body.pop();
    }
    message.raw = body.join("\n");
    Ok(message)
}

/// "eyes (1), pepe_love (2)". Anything else is the message's own text.
fn reactions(text: &str) -> Option<Vec<(String, u32)>> {
    text.split(", ")
        .map(|item| {
            let (name, count) = item.strip_suffix(')')?.rsplit_once(" (")?;
            let count: u32 = count.parse().ok().filter(|c| *c > 0)?;
            let ok = !name.is_empty()
                && name.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'\'' | b':')
                });
            ok.then(|| (name.to_owned(), count))
        })
        .collect()
}

/// "2 replies (latest: 2026-12-18 05:57:08 PST)"
fn is_thread_line(text: &str) -> bool {
    let Some((count, rest)) = text.split_once(' ') else {
        return false;
    };
    count.bytes().all(|b| b.is_ascii_digit())
        && !count.is_empty()
        && (rest.starts_with("replies (latest: ") || rest.starts_with("reply (latest: "))
        && rest.ends_with(')')
}

fn query<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let (_, query) = url.split_once('?')?;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

/// A Slack message ts: seconds, a dot, and six digits.
pub fn is_ts(ts: &str) -> bool {
    let Some((secs, micros)) = ts.split_once('.') else {
        return false;
    };
    (9..=11).contains(&secs.len())
        && micros.len() == 6
        && secs
            .bytes()
            .chain(micros.bytes())
            .all(|b| b.is_ascii_digit())
}

/// A person or a bot: a user id, or a B id.
fn is_person_id(id: &str) -> bool {
    slack::is_user_id(id)
        || (id.starts_with('B')
            && (7..=20).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
}

fn name(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.contains('@') {
        return None;
    }
    Some(
        text.chars()
            .filter(|c| !c.is_control())
            .take(MAX_NAME)
            .collect(),
    )
}

/// Slack's markup as plain markdown: `<@U1|zzz>` is `@zzz`, `<url|label>` is `[label](url)`.
pub fn render(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((before, after)) = rest.split_once('<') {
        out.push_str(before);
        let Some((inner, tail)) = after.split_once('>') else {
            out.push('<');
            rest = after;
            continue;
        };
        if inner.contains('<') || inner.contains('\n') {
            out.push('<');
            rest = after;
            continue;
        }
        out.push_str(&markup(inner));
        rest = tail;
    }
    out.push_str(rest);
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn markup(inner: &str) -> String {
    let (target, label) = match inner.split_once('|') {
        Some((target, label)) => (target, Some(label)),
        None => (inner, None),
    };
    if let Some(user) = target.strip_prefix('@') {
        return format!("@{}", label.unwrap_or(user));
    }
    if let Some(channel) = target.strip_prefix('#') {
        return format!("#{}", label.unwrap_or(channel));
    }
    if let Some(special) = target.strip_prefix('!') {
        return match label {
            Some(label) if label.starts_with('@') => label.to_owned(),
            Some(label) => label.to_owned(),
            None => format!("@{special}"),
        };
    }
    let is_link = ["https://", "http://", "mailto:"]
        .iter()
        .any(|p| target.starts_with(p));
    match (is_link, label) {
        (true, Some(label)) => format!("[{label}]({target})"),
        (true, None) => target.to_owned(),
        _ => format!("<{inner}>"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn history(body: &str, pagination: &str) -> String {
        json!({"messages": body, "pagination_info": pagination}).to_string()
    }

    const HISTORY: &str = "Channel: #pay-team (C0PAY00001)\n\n\
=== Message from dana <dana@example.com> (U0DANA0001) at 2026-12-15 02:21:00 PST === \n\
Message TS: 1797333660.000200\n\
> <@U07ZZZ0WARD|zzz> can you look at PAY-42?\n\
>\n\
> Reactions: eyes (2), +1 (1)\n\
> Thread: 2 replies (latest: 2026-12-15 02:30:00 PST)\n\n\
=== Message from sam <sam@example.com> (U0SAM00001) at 2026-12-15 02:20:00 PST === \n\
Message TS: 1797333600.000100\n\
> Release is Thursday\n\
> Reactions: are what we want\n";

    #[test]
    fn history_records_keep_text_reactions_and_drop_emails() {
        let page = parse_history(
            &history(
                HISTORY,
                "There are more messages available. To view the next page, use cursor: `bmV4dA==`\n",
            ),
            "C0PAY00001",
        )
        .unwrap();
        assert_eq!(page.cursor.as_deref(), Some("bmV4dA=="));
        let [dana, sam] = page.messages.as_slice() else {
            panic!("{:?}", page.messages);
        };
        assert_eq!(dana.channel, "C0PAY00001");
        assert_eq!(dana.channel_label.as_deref(), Some("#pay-team"));
        assert_eq!(dana.ts, "1797333660.000200");
        assert_eq!(dana.user.as_deref(), Some("U0DANA0001"));
        assert_eq!(dana.user_name.as_deref(), Some("dana"));
        assert_eq!(dana.raw, "<@U07ZZZ0WARD|zzz> can you look at PAY-42?");
        assert_eq!(
            dana.reactions,
            [("eyes".to_owned(), 2), ("+1".to_owned(), 1)]
        );
        assert!(!dana.is_reply());
        // A last line that only looks like the connector's own stays in the text.
        assert_eq!(sam.raw, "Release is Thursday\nReactions: are what we want");
        assert!(sam.reactions.is_empty());
        assert!(!format!("{page:?}").contains("example.com"));
    }

    #[test]
    fn the_last_page_has_no_cursor() {
        let page = parse_history(
            &history(
                "Channel: #pay-team (C0PAY00001)\n\n",
                "There are no more messages available.\n",
            ),
            "C0PAY00001",
        )
        .unwrap();
        assert_eq!(page, Page::default());
    }

    #[test]
    fn a_history_of_another_channel_is_an_error() {
        let text = history("Channel: #other (C0OTHER001)\n\n", "");
        assert!(parse_history(&text, "C0PAY00001").is_err());
        assert!(parse_history(&history("nothing", ""), "C0PAY00001").is_err());
        let bad_ts = "Channel: #pay-team (C0PAY00001)\n\n=== Message from x (U0DANA0001) at now === \nMessage TS: soon\n> hi\n";
        assert!(parse_history(&history(bad_ts, ""), "C0PAY00001").is_err());
    }

    #[test]
    fn a_thread_starts_with_its_root_and_its_replies_point_at_it() {
        let body = "Channel: #pay-team (C0PAY00001)\n\n\
=== THREAD PARENT MESSAGE ===\n\
From: sam <sam@example.com> (U0SAM00001)\n\
Time: 2026-12-15 02:20:00 PST\n\
Message TS: 1797333600.000100\n\
> Release is Thursday\n\
> Thread: 1 replies (latest: 2026-12-15 02:30:00 PST)\n\n\
=== THREAD REPLIES (1 of 1 replies) ===\n\n\
--- Reply 1 of 1 ---\n\
From: zzz <zed@example.com> (U07ZZZ0WARD)\n\
Time: 2026-12-15 02:30:00 PST\n\
Message TS: 1797334200.000300\n\
> on it\n";
        let text = json!({"messages": body, "pagination_info": "There are no more messages in this thread.\n"}).to_string();
        let page = parse_thread(&text, "C0PAY00001", "1797333600.000100").unwrap();
        let [root, reply] = page.messages.as_slice() else {
            panic!("{:?}", page.messages);
        };
        assert_eq!(root.raw, "Release is Thursday");
        assert!(!root.is_reply());
        assert_eq!(reply.raw, "on it");
        assert_eq!(reply.thread_ts.as_deref(), Some("1797333600.000100"));
        assert!(reply.is_reply());
        assert!(parse_thread(&text, "C0PAY00001", "1797333600.000999").is_err());
        let by_reply = parse_thread(&text, "C0PAY00001", "1797334200.000300").unwrap();
        assert_eq!(by_reply, page);
    }

    #[test]
    fn a_reply_read_as_a_thread_is_alone() {
        let body = "Channel: #pay-team (C0PAY00001)\n\n\
=== THREAD PARENT MESSAGE ===\n\
From: zzz <zed@example.com> (U07ZZZ0WARD)\n\
Time: 2026-12-15 02:30:00 PST\n\
Message TS: 1797334200.000300\n\
> on it\n\
> Reactions: +1 (1)\n\n\
No thread messsages\n";
        let text = json!({"messages": body, "pagination_info": "There are no more messages in this thread.\n"}).to_string();
        let page = parse_thread(&text, "C0PAY00001", "1797334200.000300").unwrap();
        let [alone] = page.messages.as_slice() else {
            panic!("{:?}", page.messages);
        };
        assert_eq!(alone.raw, "on it");
        assert!(!alone.is_reply());
    }

    #[test]
    fn a_search_without_results_is_empty() {
        let text = json!({"results": "# Search Results for: \n\nNo results found.\n",
                          "pagination_info": "End of results - No more pages available.\n"})
        .to_string();
        assert_eq!(parse_search(&text).unwrap(), Page::default());
    }

    #[test]
    fn search_results_name_their_channel_thread_and_people() {
        let body = "# Search Results for: \n\n## Messages (3 results)\n\
### Result 1 of 3\n\
Channel: #pay-team (ID: C0PAY00001)\n\
From: Dana Kim <dana@example.com> (ID: U0DANA0001) \n\
Time: 2026-12-15 02:21:00 PST\n\
Message_ts: 1797333660.000200\n\
Permalink: [link](https://acme.enterprise.slack.com/archives/C0PAY00001/p1797333660000200?thread_ts=1797333600.000100&cid=C0PAY00001)\n\
Text: \n\
> <@U07ZZZ0WARD|zzz> see <https://gitlab.example.com/pay/api/-/merge_requests/118|!118>\n\n---\n\n\
### Result 2 of 3\n\
Channel: DM (ID: D0MARCO001)\n\
Participants: Zed Ward (ID: U07ZZZ0WARD), DX (ID: U0BOTDX001)\n\
From: DX (ID: U0BOTDX001)  [BOT]\n\
Time: 2026-12-15 02:22:00 PST\n\
Message_ts: 1797333720.000300\n\
Permalink: [link](https://acme.enterprise.slack.com/archives/D0MARCO001/p1797333720000300)\n\
Text: \n\n\n---\n\n\
### Result 3 of 3\n\
Channel: #pay-team (ID: C0PAY00001)\n\
From:  (ID: U00) \n\
Time: 2026-12-15 02:20:00 PST\n\
Message_ts: 1797333600.000100\n\
Reply count: 4\n\
Permalink: [link](https://acme.enterprise.slack.com/archives/C0PAY00001/p1797333600000100?thread_ts=1797333600.000100&cid=C0PAY00001)\n\
Text: \n\
> joined\n\n---\n\n";
        let text = json!({"results": body, "pagination_info": "For the next page of results use cursor `Q1VS`\n"}).to_string();
        let page = parse_search(&text).unwrap();
        assert_eq!(page.cursor.as_deref(), Some("Q1VS"));
        let [reply, dm, root] = page.messages.as_slice() else {
            panic!("{:?}", page.messages);
        };
        assert_eq!(reply.channel, "C0PAY00001");
        assert_eq!(reply.channel_label.as_deref(), Some("#pay-team"));
        assert_eq!(reply.user_name.as_deref(), Some("Dana Kim"));
        assert_eq!(reply.thread_ts.as_deref(), Some("1797333600.000100"));
        assert!(reply.is_reply());
        assert!(
            reply
                .permalink
                .as_deref()
                .unwrap()
                .starts_with("https://acme.")
        );
        assert_eq!(dm.channel, "D0MARCO001");
        assert!(dm.bot);
        assert_eq!(dm.raw, "");
        assert_eq!(
            dm.participants,
            [
                ("U07ZZZ0WARD".to_owned(), "Zed Ward".to_owned()),
                ("U0BOTDX001".to_owned(), "DX".to_owned())
            ]
        );
        assert_eq!(root.user, None);
        assert_eq!(root.user_name, None);
        assert_eq!(root.reply_count, Some(4));
        assert!(!root.is_reply());
    }

    #[test]
    fn markup_becomes_markdown() {
        assert_eq!(
            render("<@U07ZZZ0WARD|zzz> and <@U0SAM00001>, see <#C0PAY00001|pay-team>"),
            "@zzz and @U0SAM00001, see #pay-team"
        );
        assert_eq!(
            render("<https://example.com/a?b=1&amp;c=2|the doc> or <https://example.com>"),
            "[the doc](https://example.com/a?b=1&c=2) or https://example.com"
        );
        assert_eq!(
            render("<!here> <!subteam^S0TEAM|@payments> a &lt; b &amp;&amp; <weird>"),
            "@here @payments a < b && <weird>"
        );
        assert_eq!(render("1 < 2 and 3 > 2"), "1 < 2 and 3 > 2");
    }

    #[test]
    fn cursors_are_plain_tokens() {
        assert_eq!(
            cursor("use cursor: `bmV4dF90czox`\n").as_deref(),
            Some("bmV4dF90czox")
        );
        assert_eq!(cursor("There are no more messages available.\n"), None);
        assert_eq!(cursor("use cursor: `a b`"), None);
    }

    #[test]
    fn a_page_that_may_have_more_looks_cut() {
        let page =
            |pagination: &str| parse_history(&history(HISTORY, pagination), "C0PAY00001").unwrap();
        let last = page("There are no more messages available.\n");
        assert!(!last.looks_cut(2) && !last.hidden);
        assert!(!page("To view the next page, use cursor: `bmV4dA==`\n").looks_cut(2));
        // Without a word about it, a page as full as asked for may not be the last.
        assert!(page("").looks_cut(2));
        assert!(!page("").looks_cut(3));
        // A cursor of another form leads somewhere, only not for the bridge.
        assert!(page("use cursor: `a b`").looks_cut(100));
        assert!(page("Showing the first 2 of 340").looks_cut(100));
    }

    #[test]
    fn only_slacks_own_words_say_that_messages_are_hidden() {
        let says = "Older messages are hidden on your workspace's plan.\n";
        assert!(
            parse_history(&history(HISTORY, says), "C0PAY00001")
                .unwrap()
                .hidden
        );
        let mut limited: Value = serde_json::from_str(&history(HISTORY, "")).unwrap();
        limited["is_limited"] = json!(true);
        assert!(
            parse_history(&limited.to_string(), "C0PAY00001")
                .unwrap()
                .hidden
        );
        let body = HISTORY.replace("Release is Thursday", says.trim());
        let page = parse_history(
            &history(&body, "There are no more messages.\n"),
            "C0PAY00001",
        );
        assert!(!page.unwrap().hidden);
        assert!(is_hidden("over_history_limit"));
        assert!(!is_hidden("ratelimited"));
    }

    #[test]
    fn a_later_page_of_a_thread_may_repeat_its_root() {
        let page = parse_more_replies(&history(HISTORY, ""), "C0PAY00001", "1797333600.000100");
        let page = page.unwrap();
        let [reply] = page.messages.as_slice() else {
            panic!("{:?}", page.messages);
        };
        assert_eq!(reply.ts, "1797333660.000200");
        assert_eq!(reply.thread_ts.as_deref(), Some("1797333600.000100"));
    }

    #[test]
    fn a_ts_has_six_digits_after_the_dot() {
        assert!(is_ts("1797333600.000100"));
        assert!(!is_ts("1797333600"));
        assert!(!is_ts("1797333600.1"));
        assert!(!is_ts("17973a3600.000100"));
    }
}
