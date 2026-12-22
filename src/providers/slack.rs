use super::*;
use sha2::{Digest, Sha256};

fn channel(c: &str) -> bool {
    c.starts_with(['C', 'D', 'G'])
        && c.len() > 1
        && c.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}
fn seconds(ts: &str) -> Result<Time, String> {
    let (whole, frac) = ts.split_once('.').ok_or(INVALID)?;
    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID.into());
    }
    whole.parse().map_err(|_| INVALID.into())
}
fn state(m: &Value) -> Value {
    json!({"ts":m["ts"], "content":format!("{:x}",Sha256::digest(s(m,"text"))),"user":m["user"],"edit":m["edited"]["ts"],"last":m["latest_reply"]})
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
    if a["ts"] == b["ts"] && activity(after)? > anchor {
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

impl Api<'_> {
    pub(super) fn slack_scan(
        &self,
        scope: &str,
        window: Window,
        out: &mut Vec<Delivery>,
    ) -> Result<(), String> {
        if matches!(scope, "@mentions" | "@dms") {
            let query = if scope == "@mentions" {
                format!("<@{}>", self.user)
            } else {
                "is:dm".into()
            };
            // Search uses calendar days in the user's zone. Pad the
            // boundaries, then enforce the exact timestamps below.
            let after = iso(window.from - 86400)?;
            let before = iso(window.to + 2 * 86400)?;
            let query = format!(
                "{query} after:{} before:{}",
                after.get(..10).ok_or(INVALID)?,
                before.get(..10).ok_or(INVALID)?
            );
            let get_page = |page: u64| {
                self.get(
                    "search.messages",
                    &[
                        ("query", &query),
                        ("sort", "timestamp"),
                        ("sort_dir", "desc"),
                        ("count", "100"),
                        ("page", &page.to_string()),
                    ],
                )
            };
            // A split still shares its calendar day with the newer half.
            // Seek past newer pages so they cannot exhaust every retry.
            let mut page = 1;
            let mut reply = get_page(page)?;
            let results = &reply.data["messages"];
            let pages = results["paging"]["pages"]
                .as_u64()
                .or_else(|| results["pagination"]["page_count"].as_u64());
            if let Some(mut high) = pages
                && high > 5
                && let Some(last) = rows(&results["matches"])?.last()
                && seconds(s(last, "ts"))? >= window.to
            {
                if high > 10_000 {
                    return Err(PARTIAL.into());
                }
                while page < high {
                    let mid = page + (high - page) / 2;
                    let probe = get_page(mid)?;
                    let last = rows(&probe.data["messages"]["matches"])?
                        .last()
                        .ok_or(INVALID)?;
                    if seconds(s(last, "ts"))? >= window.to {
                        page = mid + 1;
                    } else {
                        high = mid;
                    }
                }
                reply = get_page(page)?;
            }
            for offset in 0..5 {
                if offset > 0 {
                    page += 1;
                    reply = get_page(page)?;
                }
                let matches = rows(&reply.data["messages"]["matches"])?;
                for m in matches {
                    let at = seconds(s(m, "ts"))?;
                    if at >= window.to {
                        continue;
                    }
                    if at < window.from {
                        return Ok(());
                    }
                    let c = s(&m["channel"], "id");
                    self.message(c, m, true, out)?;
                }
                if pages.is_some_and(|n| page >= n) || (pages.is_none() && matches.len() < 100) {
                    return Ok(());
                }
            }
            return Err(PARTIAL.into());
        }
        if !channel(scope) {
            return Err("Enter a Slack channel ID".into());
        }
        let oldest = window.from.to_string();
        let latest = window.to.to_string();
        let mut cursor = String::new();
        for _ in 0..5 {
            let mut args = vec![
                ("channel", scope),
                ("oldest", &oldest),
                ("latest", &latest),
                ("inclusive", "true"),
                ("limit", "100"),
            ];
            if !cursor.is_empty() {
                args.push(("cursor", &cursor));
            }
            let data = self.get("conversations.history", &args)?.data;
            for m in rows(&data["messages"])? {
                if window.contains(seconds(s(m, "ts"))?) {
                    self.message(scope, m, false, out)?;
                }
            }
            cursor = s(&data["response_metadata"], "next_cursor").into();
            if cursor.is_empty() {
                return if data["has_more"] == true {
                    Err(PARTIAL.into())
                } else {
                    Ok(())
                };
            }
        }
        Err(PARTIAL.into())
    }

    fn message(
        &self,
        channel_id: &str,
        m: &Value,
        urgent: bool,
        out: &mut Vec<Delivery>,
    ) -> Result<(), String> {
        if !channel(channel_id) {
            return Err(INVALID.into());
        }
        let ts = s(m, "ts");
        let at = seconds(ts)?;
        let root = m["thread_ts"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                let link = Url::parse(s(m, "permalink")).ok()?;
                link.query_pairs()
                    .find(|(name, _)| name == "thread_ts")
                    .map(|(_, v)| v.into_owned())
            })
            .unwrap_or_else(|| ts.into());
        seconds(&root)?;
        let text = s(m, "text");
        let urgent =
            urgent || channel_id.starts_with('D') || text.contains(&format!("<@{}>", self.user));
        emit(
            out,
            Delivery {
                key: format!("{channel_id}/{ts}/{}", s(&m["edited"], "ts")),
                at,
                urgent,
                title: format!(
                    "{channel_id} · {}",
                    text.lines().next().unwrap_or("Message")
                ),
                body: format!("{}\n{text}", s(m, "user")),
                url: format!(
                    "{}/archives/{channel_id}/p{}",
                    self.workspace,
                    ts.replace('.', "")
                ),
                target: json!({"object":format!("{channel_id}/{root}"),"channel":channel_id,"root":root,"ts":ts,"state":state(m),"own":s(m,"user")==self.user}),
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn replies(&self, e: &Delivery) -> Result<Value, String> {
        let c = s(&e.target, "channel");
        let root = s(&e.target, "root");
        if !channel(c) {
            return Err(INVALID.into());
        }
        seconds(root)?;
        Ok(self
            .get(
                "conversations.replies",
                &[("channel", c), ("ts", root), ("limit", "100")],
            )?
            .data)
    }

    pub(super) fn slack_read(&self, e: &Delivery, a: &Action) -> Result<Value, String> {
        if a.kind == "search" {
            Ok(self
                .get("search.messages", &[("query", &a.body), ("count", "15")])?
                .data["messages"]["matches"]
                .take())
        } else {
            Ok(self.replies(e)?["messages"].take())
        }
    }

    pub(super) fn slack_action(&self, e: &Delivery, a: &Action) -> Write {
        let c = s(&e.target, "channel");
        let ts = s(&e.target, "ts");
        let data = self.replies(e)?;
        let messages = rows(&data["messages"])?;
        let partial =
            data["has_more"] == true || !s(&data["response_metadata"], "next_cursor").is_empty();
        if partial && a.kind == "message.reply" {
            return Err("Slack thread is incomplete. Cannot verify intervening replies.".into());
        }
        let message = messages.iter().find(|m| m["ts"] == ts).ok_or_else(|| {
            if partial {
                "Slack message is beyond the current page".into()
            } else {
                outdated("The Slack message no longer exists.")
            }
        })?;
        if a.kind == "message.reply" {
            let anchor = activity(&e.target["state"]).ok_or(INVALID)?;
            for m in messages {
                let current = state(m);
                if activity(&current).ok_or(INVALID)? > anchor {
                    return Err(outdated(if s(m, "user") == self.user && m["ts"] != ts {
                        "You already replied in Slack."
                    } else {
                        "The Slack thread changed after the target message."
                    }));
                }
            }
        }
        fresh(e, state(message))?;
        match a.kind.as_str() {
            "message.react" if simple(&a.body) => Ok((
                Method::POST,
                "reactions.add".into(),
                json!({"channel":c,"timestamp":ts,"name":a.body}),
            )),
            "message.reply" | "message.send" => {
                let mut body =
                    json!({"channel":c,"text":a.body,"unfurl_links":false,"unfurl_media":false});
                if a.kind == "message.reply" {
                    body["thread_ts"] = e.target["root"].clone();
                }
                Ok((Method::POST, "chat.postMessage".into(), body))
            }
            _ => Err("Use an emoji name without colons".into()),
        }
    }
}
