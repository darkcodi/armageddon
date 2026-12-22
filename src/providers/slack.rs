use super::*;
use sha2::{Digest, Sha256};

mod connector;
mod messages;
#[cfg(test)]
mod tests;
use connector::Call;
pub(super) use connector::Connector as Slack;
use messages::{Message, Page};

/// A channel (C), a private group (G) or a DM (D).
pub(crate) fn is_conversation_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'C' | b'G' | b'D'))
        && (9..=20).contains(&id.len())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_user_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'U' | b'W'))
        && (7..=20).contains(&id.len())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn seconds(ts: &str) -> Result<Time, String> {
    let (whole, frac) = ts.split_once('.').ok_or(INVALID)?;
    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID.into());
    }
    whole.parse().map_err(|_| INVALID.into())
}
fn state(m: &Message) -> Value {
    json!({"ts":m.ts, "content":format!("{:x}",Sha256::digest(&m.raw)),"user":m.user})
}

// Slack message ids are decimal seconds. Never round two replies in the
// same second together, or compare the numeric part lexicographically.
fn instant(ts: &str) -> Option<(Time, u32)> {
    let (_, fraction) = ts.split_once('.')?;
    if fraction.len() > 9 {
        return None;
    }
    Some((
        seconds(ts).ok()?,
        fraction.parse::<u32>().ok()? * 10u32.pow(9 - fraction.len() as u32),
    ))
}

fn activity(state: &Value) -> Option<(Time, u32)> {
    let ts = instant(s(state, "ts"))?;
    Some(if state["edit"].is_null() {
        ts
    } else {
        ts.max(instant(s(state, "edit"))?)
    })
}

pub(crate) fn slack_changed(
    base: &Delivery,
    incoming: &Delivery,
    thread: bool,
) -> Option<&'static str> {
    let a = &base.target;
    let b = &incoming.target;
    let before = &a["state"];
    let after = &b["state"];
    let anchor = activity(before)?;
    if a["ts"] == b["ts"]
        && (activity(after)? > anchor
            || (before["content"].is_string() && before["content"] != after["content"]))
    {
        return Some("The Slack message was edited");
    }
    if thread {
        if activity(after)? > anchor {
            return Some(if b["own"] == true {
                "You already replied in Slack"
            } else {
                "The Slack thread changed"
            });
        }
        let last = instant(s(after, "last"));
        if last > Some(anchor) && last > instant(s(before, "last")) {
            return Some("The Slack thread has a new reply");
        }
    }
    None
}

fn thread_call(channel: &str, root: &str) -> Call {
    Call {
        tool: "slack_read_thread",
        input: json!({"channel_id":channel,"message_ts":root,"limit":1000}),
    }
}

fn thread_page(text: &str, channel: &str, root: &str) -> Result<Page, String> {
    let page = messages::parse_thread(text, channel, root).map_err(|_| INVALID)?;
    if !page.messages.first().is_some_and(|m| m.ts == root) {
        return Err(INVALID.into());
    }
    Ok(page)
}

impl Slack<'_> {
    pub(super) fn scan(&self, c: &Connection, at: Time) -> Result<Scan, String> {
        let mut workspace = None;
        let mut scan = scan_scopes(
            c,
            at,
            self.user.clone(),
            |scope, window, out| self.watch(scope, window, out, &mut workspace),
            || self.expired(),
        )?;
        // History and thread pages omit links. Only construct one when a
        // search result supplied the workspace for this scan.
        if let Some(origin) = workspace {
            for d in &mut scan.deliveries {
                let channel = s(&d.target, "channel");
                let ts = s(&d.target, "ts");
                let root = s(&d.target, "root");
                d.url = format!("{origin}/archives/{channel}/p{}", ts.replace('.', ""));
                if ts != root {
                    d.url.push_str(&format!("?thread_ts={root}&cid={channel}"));
                }
            }
        }
        Ok(scan)
    }

    fn watch(
        &self,
        scope: &str,
        window: Window,
        out: &mut Vec<Delivery>,
        workspace: &mut Option<String>,
    ) -> Result<(), String> {
        use std::collections::{HashMap, HashSet, VecDeque};
        // Slack's bounds are exclusive. Filter the padded results to the exact
        // half-open window, including after the coordinator splits a busy watch.
        let after = window.from.saturating_sub(1).to_string();
        let before = window.to.saturating_add(1).to_string();
        let mut queue = VecDeque::new();
        let mut search = json!({"after":after,"before":before,"sort":"timestamp","limit":20,
            "include_context":false,"include_bots":true,"natural_language_query":""});
        match scope {
            "@mentions" => {
                search["keywords"] = json!([format!("<@{}>", self.user)]);
                search["channel_types"] = json!("public_channel,private_channel");
            }
            "@dms" => search["channel_types"] = json!("im,mpim"),
            id if is_conversation_id(id) => {
                queue.push_back(Call {
                    tool: "slack_read_channel",
                    input: json!({"channel_id":id,"oldest":after,"latest":before,"limit":100}),
                });
                // History omits replies, including activity under older roots.
                search["filters"] = json!(format!("in:<#{id}> is:thread"));
            }
            _ => return Err("Enter a Slack channel ID".into()),
        }
        queue.push_back(Call {
            tool: "slack_search_public_and_private",
            input: search,
        });
        let mut roots = HashSet::new();
        let mut delivered = HashMap::new();
        let mut missed = None;
        for _ in 0..6 {
            let batch: Vec<_> = queue.drain(..queue.len().min(25)).collect();
            let replies = self.batch(&batch)?;
            for (mut call, answer) in batch.into_iter().zip(replies) {
                let threads =
                    call.tool == "slack_search_public_and_private" && !scope.starts_with('@');
                let page = answer.and_then(|text| match call.tool {
                    "slack_read_channel" => {
                        messages::parse_history(&text, scope).map_err(|_| INVALID.to_owned())
                    }
                    "slack_read_thread" => thread_page(&text, scope, s(&call.input, "message_ts")),
                    _ => messages::parse_search(&text).map_err(|_| INVALID.to_owned()),
                });
                let page = match page {
                    Ok(page) => page,
                    Err(error) => {
                        missed = Some(error);
                        continue;
                    }
                };
                if let Some(cursor) = page.cursor {
                    if call.tool == "slack_read_thread" {
                        missed = Some("Slack returned an incomplete thread.".into());
                    } else {
                        call.input["cursor"] = json!(cursor);
                        queue.push_front(call);
                    }
                }
                for m in page.messages {
                    if !window.contains(seconds(&m.ts)?) {
                        continue;
                    }
                    if workspace.is_none()
                        && let Some(url) = m
                            .permalink
                            .as_deref()
                            .and_then(|link| Url::parse(link).ok())
                        && url.domain().is_some_and(|d| d.ends_with(".slack.com"))
                        && url.port().is_none()
                        && url.path()
                            == format!("/archives/{}/p{}", m.channel, m.ts.replace('.', ""))
                    {
                        *workspace = Some(url.origin().ascii_serialization());
                    }
                    if threads {
                        if m.channel == scope
                            && m.is_reply()
                            && let Some(root) = m.thread_ts
                            && roots.insert(root.clone())
                        {
                            queue.push_back(thread_call(scope, &root));
                        }
                    } else {
                        // Slack search can also return keyword matches without a mention.
                        let mentioned = m.raw.contains(&format!("<@{}>", self.user))
                            || m.raw.contains(&format!("<@{}|", self.user));
                        if scope == "@mentions" && !mentioned {
                            continue;
                        }
                        let dm = scope == "@dms" || m.channel.starts_with('D');
                        let delivery = self.delivery(&m, mentioned, dm)?;
                        // A reply broadcast to the channel also appears in history
                        // without its parent. Prefer the thread's destination.
                        let idx = *delivered.entry(delivery.key.clone()).or_insert(out.len());
                        if idx == out.len() || m.is_reply() {
                            emit(out, delivery)?;
                            if idx + 1 < out.len() {
                                out.swap_remove(idx);
                            }
                        }
                    }
                }
            }
            if queue.is_empty() {
                return missed.map_or(Ok(()), Err);
            }
        }
        Err(PARTIAL.into())
    }

    fn delivery(&self, m: &Message, mentioned: bool, dm: bool) -> Result<Delivery, String> {
        let channel = &m.channel;
        if !is_conversation_id(channel) {
            return Err(INVALID.into());
        }
        let ts = &m.ts;
        let root = m.thread_ts.as_ref().unwrap_or(ts);
        let text = messages::render(&m.raw);
        let label = if dm {
            let names: Vec<_> = m
                .participants
                .iter()
                .filter(|(id, _)| id != &self.user)
                .map(|(_, name)| name.as_str())
                .collect();
            if names.is_empty() {
                "Direct message".into()
            } else {
                names.join(", ")
            }
        } else {
            m.channel_label.as_ref().unwrap_or(channel).clone()
        };
        let sender = m
            .user_name
            .as_ref()
            .or(m.user.as_ref())
            .map_or("Slack", String::as_str);
        Ok(Delivery {
            key: format!("{channel}/{ts}/"),
            at: seconds(ts)?,
            urgent: dm || mentioned,
            title: format!("{label} · {}", text.lines().next().unwrap_or("Message")),
            body: format!("{sender}\n{text}"),
            target: json!({"object":format!("{channel}/{root}"),"channel":channel,"root":root,"ts":ts,
                "state":state(m),"own":m.user.as_ref()==Some(&self.user)}),
            ..Default::default()
        })
    }

    fn thread(&self, e: &Delivery) -> Result<Page, String> {
        let channel = s(&e.target, "channel");
        let root = s(&e.target, "root");
        if !is_conversation_id(channel)
            || !messages::is_ts(root)
            || !messages::is_ts(s(&e.target, "ts"))
            || e.target["object"] != format!("{channel}/{root}")
        {
            return Err(INVALID.into());
        }
        thread_page(&self.one(thread_call(channel, root))?, channel, root)
    }

    pub(super) fn read(&self, e: &Delivery, a: &Action) -> Result<String, String> {
        let page = match a.kind.as_str() {
            "thread" => self.thread(e)?,
            "search" if !a.body.trim().is_empty() => {
                let (words, filters) = split_query(&a.body);
                let mut input = json!({"limit":15,"include_bots":true,"include_context":false,"natural_language_query":""});
                if !words.is_empty() {
                    input["keywords"] = json!(words);
                }
                if !filters.is_empty() {
                    input["filters"] = json!(filters.join(" "));
                }
                messages::parse_search(&self.one(Call {
                    tool: "slack_search_public_and_private",
                    input,
                })?)
                .map_err(|_| INVALID)?
            }
            _ => return Err("Unsupported or empty Slack read".into()),
        };
        let items: Vec<_> = page
            .messages
            .iter()
            .map(|m| {
                json!({
                    "channel":m.channel, "ts":m.ts, "thread_ts":m.thread_ts,
                    "user":m.user, "name":m.user_name, "text":messages::render(&m.raw),
                    "reactions":m.reactions,
                })
            })
            .collect();
        Ok(limit(
            &json!({"messages":items,"has_more":page.cursor.is_some()}).to_string(),
            16000,
        ))
    }

    pub(super) fn execute(&self, e: &Delivery, a: &Action) -> Result<String, String> {
        let channel = s(&e.target, "channel");
        let ts = s(&e.target, "ts");
        if a.body.trim().is_empty() {
            return Err("Action content is empty".into());
        }
        let call = match a.kind.as_str() {
            "message.reply" | "message.send" => {
                let mut input = json!({"channel_id":channel,"message":a.body});
                if a.kind == "message.reply" {
                    input["thread_ts"] = e.target["root"].clone();
                }
                Call {
                    tool: "slack_send_message",
                    input,
                }
            }
            "message.react"
                if a.body.len() <= 100
                    && a.body.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-+'".contains(&b)
                    }) =>
            {
                Call {
                    tool: "slack_add_reaction",
                    input: json!({"channel_id":channel,"message_ts":ts,"emoji":a.body}),
                }
            }
            _ => return Err("Unsupported Slack action or emoji name".into()),
        };
        let page = self.thread(e)?;
        if page.cursor.is_some() && a.kind == "message.reply" {
            return Err("Slack thread is incomplete. Cannot verify intervening replies.".into());
        }
        let target = page.messages.iter().find(|m| m.ts == ts).ok_or_else(|| {
            if page.cursor.is_some() {
                "Slack message is beyond the current page".to_owned()
            } else {
                outdated("The Slack message no longer exists.")
            }
        })?;
        fresh(e, state(target))?;
        if a.kind == "message.reply" {
            let anchor = instant(ts).ok_or(INVALID)?;
            for m in &page.messages {
                if instant(&m.ts).ok_or(INVALID)? > anchor {
                    return Err(outdated(if m.user.as_ref() == Some(&self.user) {
                        "You already replied in Slack."
                    } else {
                        "The Slack thread changed after the target message."
                    }));
                }
            }
        }
        let text = self.one(call)?;
        let receipt: Value = serde_json::from_str(&text)
            .map_err(|_| "Unknown: Slack did not confirm the action.")?;
        if receipt["ok"] == false || receipt["error"].is_string() {
            return Err("Slack refused the action.".into());
        }
        if receipt["ok"] != true
            && !receipt["message_link"].is_string()
            && !s(&receipt, "result").starts_with("Message sent: ")
            && !s(&receipt, "result").starts_with("Reaction added")
        {
            return Err("Unknown: Slack did not confirm the action.".into());
        }
        Ok("Slack confirmed the action".into())
    }
}
/// A word that starts with one of these is a Slack search filter, not a keyword.
const MODIFIERS: [&str; 11] = [
    "in:", "from:", "with:", "creator:", "has:", "hasmy:", "is:", "before:", "after:", "on:",
    "during:",
];
/// The query's keywords (words and "quoted phrases") and its filters (`from:@sam`).
fn split_query(query: &str) -> (Vec<String>, Vec<String>) {
    let mut keywords = Vec::new();
    let mut filters = Vec::new();
    let mut chars = query.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut token = String::new();
        let mut quoted = false;
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() && !quoted {
                break;
            }
            if c == '"' {
                quoted = !quoted;
            }
            token.push(c);
            chars.next();
        }
        let lower = token.to_lowercase();
        if MODIFIERS.iter().any(|m| lower.starts_with(m)) {
            filters.push(token);
        } else {
            keywords.push(token);
        }
    }
    (keywords, filters)
}
