//! Actions (SPEC §12): a reply, a new message and a reaction, each exactly as approved.
//!
//! The reads that check the preconditions run first. Then the write runs alone: the
//! bridge's mod gives its input to Slack as it is, with no model between them.

use std::fs::OpenOptions;
use std::io;
use std::path::Path;

use armageddon_bridge::sdk::Acted;
use armageddon_proto::ErrorCode;
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::error::{ErrorDetail, Problem};
use armageddon_proto::payloads::{MessageReact, MessageReply, MessageSend, StandardPayload};
use serde_json::json;

use crate::bridge::Session;
use crate::claude::{self, Call, Reply, one_line};
use crate::events::ts_time;
use crate::requests::{Reader, message_ref, read_thread, refused};
use crate::slack::{self, is_conversation_id, is_user_id};

pub const REPLY: &str = "message.reply";
pub const SEND: &str = "message.send";
pub const REACT: &str = "message.react";

/// The connector's limit for one message.
const MAX_TEXT_CHARS: usize = 5000;
const MAX_EMOJI_CHARS: usize = 100;
const EXISTS: &str = "exists";
const NOT_REPLIED_SINCE: &str = "not_replied_since";

/// What an action did, before it is an answer: the bridge logs the rest.
#[derive(Debug)]
pub struct Acting {
    pub acted: Acted,
    /// Claude Code failed in a way that needs the bridge to configure again.
    pub needs_setup: bool,
}

/// Where a message goes: a channel or a DM by its id, or a person by their user id.
fn target(text: &str) -> Option<&str> {
    let (kind, id) = text.strip_prefix("slack:")?.split_once(':')?;
    let ok = match kind {
        "channel" => is_conversation_id(id),
        "user" => is_user_id(id),
        _ => false,
    };
    ok.then_some(id)
}

fn is_emoji(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_EMOJI_CHARS
        && name.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '+' | '\'')
        })
}

/// Problems with a payload that its schema can't see, each at its path below `payload`.
pub fn check(action: &ActionRequest) -> Vec<Problem> {
    let mut problems = Vec::new();
    let text_problem = |text: &str, problems: &mut Vec<Problem>| {
        if text.trim().is_empty() {
            problems.push(Problem::new("text", "the text is empty"));
        } else if text.chars().count() > MAX_TEXT_CHARS {
            let message = format!("Slack takes at most {MAX_TEXT_CHARS} characters");
            problems.push(Problem::new("text", message));
        }
    };
    match action.standard_payload() {
        Some(Ok(StandardPayload::MessageReply(reply))) => {
            if message_ref(reply.r#in.as_str()).is_none() {
                problems.push(Problem::new("in", "not a Slack message ref"));
            }
            text_problem(reply.text.as_str(), &mut problems);
        }
        Some(Ok(StandardPayload::MessageSend(send))) => {
            if target(send.to.as_str()).is_none() {
                problems.push(Problem::new("to", "not a Slack channel or user ref"));
            }
            text_problem(send.text.as_str(), &mut problems);
        }
        Some(Ok(StandardPayload::MessageReact(react))) => {
            if message_ref(react.on.as_str()).is_none() {
                problems.push(Problem::new("on", "not a Slack message ref"));
            }
            if !is_emoji(&react.emoji) {
                problems.push(Problem::new("emoji", "not a Slack emoji name"));
            }
        }
        _ => {}
    }
    problems
}

/// Performs an action, once. `dir` keeps a mark for each action key that got as far as
/// its write.
pub async fn act(session: &Session, action: &ActionRequest, dir: &Path) -> Acting {
    let mark = dir.join(action.idempotency_key.as_str());
    if mark.exists() {
        return Acting {
            acted: Acted::unknown(EARLIER_ATTEMPT),
            needs_setup: false,
        };
    }
    let mut actor = Actor {
        reader: Reader::new(session),
        session,
        action,
        needs_setup: false,
    };
    let acted = match action.standard_payload() {
        Some(Ok(StandardPayload::MessageReply(reply))) => actor.reply(&reply).await,
        Some(Ok(StandardPayload::MessageSend(send))) => actor.send(&send).await,
        Some(Ok(StandardPayload::MessageReact(react))) => actor.react(&react).await,
        Some(Err(e)) => Err(Box::new(Acted::Rejected(ErrorDetail::new(
            ErrorCode::InvalidPayload,
            e.to_string(),
        )))),
        _ => Err(Box::new(Acted::failed(
            ErrorCode::UnknownKind,
            "not a kind of this bridge",
        ))),
    };
    let write = match acted {
        Ok(write) => write,
        Err(acted) => return actor.done(*acted),
    };
    match make_mark(dir, &mark) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return actor.done(Acted::unknown(EARLIER_ATTEMPT));
        }
        Err(e) => {
            let why = format!("can't keep the action's mark: {e}");
            return actor.done(Acted::failed(ErrorCode::Internal, why));
        }
    }
    let ran = session.claude.run(std::slice::from_ref(&write.call)).await;
    let acted = match ran {
        Err(error) => {
            actor.needs_setup = error.needs_setup();
            if error.maybe_sent() {
                Acted::unknown(format!("the write may have happened: {error}"))
            } else {
                Acted::failed(code_of(&error), error.to_string())
            }
        }
        Ok(ran) => match ran.replies.into_iter().next() {
            Some(Ok(Reply::Ok(text))) => Acted::succeeded(write.receipt(&text)),
            Some(Ok(Reply::Failed(text))) => written_failure(&text),
            Some(Err(missing)) if missing.maybe_sent => Acted::unknown(missing.why),
            Some(Err(missing)) => Acted::failed(ErrorCode::UpstreamError, missing.why),
            None => Acted::unknown("no answer to the write"),
        },
    };
    if matches!(acted, Acted::Failed(_) | Acted::Rejected(_)) {
        remove_mark(&mark);
    }
    actor.done(acted)
}

const EARLIER_ATTEMPT: &str = "an earlier attempt got as far as the write, so it may have happened";

/// The mark goes first: after a crash, the write may have happened.
fn make_mark(dir: &Path, mark: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    OpenOptions::new().write(true).create_new(true).open(mark)?;
    Ok(())
}

/// Removes the mark after a definitively unsent failure so the key can be retried.
fn remove_mark(mark: &Path) {
    let _ = std::fs::remove_file(mark);
}

fn code_of(error: &claude::Error) -> ErrorCode {
    match error {
        claude::Error::NotLoggedIn => ErrorCode::Unauthorized,
        _ => ErrorCode::UpstreamError,
    }
}

/// Slack answered the write with an error. A timeout may come after the write itself.
fn written_failure(text: &str) -> Acted {
    let lower = text.to_ascii_lowercase();
    let why = format!("Slack refused: {}", one_line(text));
    if lower.contains("timeout") || lower.contains("timed out") {
        Acted::unknown(why)
    } else if lower.contains("not_found") {
        Acted::failed(ErrorCode::NotFound, why)
    } else {
        Acted::failed(ErrorCode::UpstreamError, why)
    }
}

/// The one write of an action, and what its receipt names.
struct Write {
    call: Call,
    /// A reaction creates no message, so it has no ref.
    creates_message: bool,
}

impl Write {
    /// The posted message's ts and link, from the connector's answer.
    fn receipt(&self, text: &str) -> Receipt {
        let none = Receipt {
            external_id: None,
            r#ref: None,
            url: None,
        };
        if !self.creates_message {
            return none;
        }
        let Some((url, channel, ts)) = permalink(text) else {
            return none;
        };
        serde_json::from_value(json!({
            "external_id": ts,
            "ref": format!("slack:msg:{channel}:{ts}"),
            "url": url,
        }))
        .unwrap_or(none)
    }
}

/// The first Slack message link in a text: https://x.slack.com/archives/C123/p1797328800000100.
fn permalink(text: &str) -> Option<(String, String, String)> {
    let mut rest = text;
    while let Some(at) = rest.find("https://") {
        let tail = rest.get(at..).unwrap_or_default();
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | '|'))
            .unwrap_or(tail.len());
        let url = tail.get(..end).unwrap_or_default();
        if let Some(found) = message_link(url) {
            return Some(found);
        }
        rest = tail.get(end.max(1)..).unwrap_or_default();
    }
    None
}

fn message_link(url: &str) -> Option<(String, String, String)> {
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    if !host.ends_with(".slack.com") {
        return None;
    }
    let path = path.split(['?', '#']).next()?;
    let mut parts = path.split('/');
    let (Some("archives"), Some(channel), Some(p), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let digits = p.strip_prefix('p')?;
    if !is_conversation_id(channel) || digits.len() != 16 {
        return None;
    }
    let ts = format!("{}.{}", digits.get(..10)?, digits.get(10..)?);
    crate::messages::is_ts(&ts).then(|| (url.to_owned(), channel.to_owned(), ts))
}

struct Actor<'a> {
    reader: Reader<'a>,
    session: &'a Session,
    action: &'a ActionRequest,
    needs_setup: bool,
}

/// The write to make, or the answer when there is nothing to write.
type Prepared = Result<Write, Box<Acted>>;

impl Actor<'_> {
    fn done(self, acted: Acted) -> Acting {
        Acting {
            acted,
            needs_setup: self.needs_setup,
        }
    }

    fn stopped(&mut self, error: &claude::Error) -> Acted {
        self.needs_setup = error.needs_setup();
        let why = format!("can't check the preconditions: {error}");
        Acted::failed(code_of(error), why)
    }

    /// What the action asks about its target's existence, or an error if not a bool.
    fn exists(&self) -> Result<Option<bool>, Box<Acted>> {
        match self.action.preconditions.exists() {
            None => Ok(None),
            Some(Ok(wanted)) => Ok(Some(wanted)),
            Some(Err(e)) => Err(Box::new(invalid_precondition(EXISTS, &e.to_string()))),
        }
    }

    /// A read that failed: a gone target fails `exists`, if the action asks that it exists.
    fn gone_or_failed(&self, why: &str, wanted_exists: Option<bool>) -> Acted {
        let (code, why) = refused(why);
        if code == ErrorCode::NotFound && wanted_exists == Some(true) {
            Acted::precondition_failed_finding_nothing(EXISTS)
        } else {
            Acted::failed(code, why)
        }
    }

    async fn reply(&mut self, reply: &MessageReply) -> Prepared {
        let Some((channel, ts)) = message_ref(reply.r#in.as_str()) else {
            return Err(Box::new(invalid("in", "not a Slack message ref")));
        };
        let exists = self.exists()?;
        // The reply goes to the root: Slack does not take a reply's ts as a thread.
        let located = match self.reader.locate(channel, ts).await {
            Ok(Ok(located)) => located,
            Ok(Err((ErrorCode::NotFound, why))) => {
                return Err(Box::new(self.gone_or_failed(&why, exists)));
            }
            Ok(Err((code, why))) => return Err(Box::new(Acted::failed(code, why))),
            Err(error) => return Err(Box::new(self.stopped(&error))),
        };
        if exists == Some(false) {
            return Err(Box::new(Acted::precondition_failed(EXISTS, json!(true))));
        }
        if let Some(since) = self.action.preconditions.not_replied_since() {
            let since = match since {
                Ok(since) => since,
                Err(e) => {
                    return Err(Box::new(invalid_precondition(
                        NOT_REPLIED_SINCE,
                        &e.to_string(),
                    )));
                }
            };
            if !located.complete {
                let why = "the thread is too long to check that you did not reply";
                return Err(Box::new(Acted::failed(ErrorCode::UpstreamError, why)));
            }
            let me = &self.session.me.id;
            let mine = located
                .messages
                .iter()
                .filter(|m| m.user.as_deref() == Some(me.as_str()))
                .filter_map(|m| ts_time(&m.ts))
                .filter(|at| *at > since)
                .max();
            if let Some(at) = mine {
                return Err(Box::new(Acted::precondition_failed(NOT_REPLIED_SINCE, at)));
            }
        }
        let mut input = json!({
            "channel_id": channel,
            "message": reply.text.as_str(),
            "thread_ts": located.root,
        });
        if reply.broadcast {
            input["reply_broadcast"] = json!(true);
        }
        Ok(Write {
            call: Call::new(slack::SEND_MESSAGE, input),
            creates_message: true,
        })
    }

    async fn send(&mut self, send: &MessageSend) -> Prepared {
        let Some(to) = target(send.to.as_str()) else {
            return Err(Box::new(invalid("to", "not a Slack channel or user ref")));
        };
        let exists = self.exists()?;
        if let Some(wanted) = exists {
            let read = if is_user_id(to) {
                Call::new(
                    slack::READ_USER_PROFILE,
                    json!({"user_id": to, "response_format": "concise"}),
                )
            } else {
                Call::new(slack::READ_CHANNEL, json!({"channel_id": to, "limit": 1}))
            };
            match self.reader.read_one(read).await {
                Ok(Ok(_)) if !wanted => {
                    return Err(Box::new(Acted::precondition_failed(EXISTS, json!(true))));
                }
                Ok(Ok(_)) => {}
                Ok(Err(why)) => return Err(Box::new(self.gone_or_failed(&why, exists))),
                Err(error) => return Err(Box::new(self.stopped(&error))),
            }
        }
        Ok(Write {
            call: Call::new(
                slack::SEND_MESSAGE,
                json!({"channel_id": to, "message": send.text.as_str()}),
            ),
            creates_message: true,
        })
    }

    async fn react(&mut self, react: &MessageReact) -> Prepared {
        let Some((channel, ts)) = message_ref(react.on.as_str()) else {
            return Err(Box::new(invalid("on", "not a Slack message ref")));
        };
        let exists = self.exists()?;
        if let Some(wanted) = exists {
            let answer = self.reader.read_one(read_thread(channel, ts)).await;
            let found = match answer {
                Ok(Ok(text)) => crate::messages::parse_thread(&text, channel, ts),
                Ok(Err(why)) => Err(why),
                Err(error) => return Err(Box::new(self.stopped(&error))),
            };
            match found {
                Ok(_) if !wanted => {
                    return Err(Box::new(Acted::precondition_failed(EXISTS, json!(true))));
                }
                Ok(_) => {}
                Err(why) => return Err(Box::new(self.gone_or_failed(&why, exists))),
            }
        }
        Ok(Write {
            call: Call::new(
                slack::ADD_REACTION,
                json!({"channel_id": channel, "message_ts": ts, "emoji": react.emoji}),
            ),
            creates_message: false,
        })
    }
}

fn invalid(field: &str, why: &str) -> Acted {
    Acted::Rejected(
        ErrorDetail::new(ErrorCode::InvalidPayload, why).with_field(format!("payload.{field}")),
    )
}

fn invalid_precondition(name: &str, why: &str) -> Acted {
    Acted::Rejected(
        ErrorDetail::new(ErrorCode::InvalidPayload, why)
            .with_field(format!("preconditions.{name}")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_channels_dms_and_people() {
        assert_eq!(target("slack:channel:C0PAY00001"), Some("C0PAY00001"));
        assert_eq!(target("slack:channel:D0DANA0001"), Some("D0DANA0001"));
        assert_eq!(target("slack:user:U0DANA0001"), Some("U0DANA0001"));
        for bad in [
            "slack:user:C0PAY00001",
            "slack:channel:U0DANA0001",
            "slack:msg:C0PAY00001:1797328800.000100",
            "jira:issue:PAY-1",
        ] {
            assert_eq!(target(bad), None, "{bad}");
        }
    }

    #[test]
    fn emoji_names_are_slack_names() {
        for good in ["eyes", "+1", "white_check_mark", "pepe-party", "t'challa"] {
            assert!(is_emoji(good), "{good}");
        }
        for bad in ["", ":eyes:", "Eyes", "two words", "eyes\n"] {
            assert!(!is_emoji(bad), "{bad}");
        }
    }

    #[test]
    fn the_receipt_comes_from_the_message_link() {
        let write = Write {
            call: Call::new(slack::SEND_MESSAGE, json!({})),
            creates_message: true,
        };
        let text = r#"{"result":"Message sent: https://acme.slack.com/archives/C0PAY00001/p1797328800000100?thread_ts=1797320000.000200&cid=C0PAY00001"}"#;
        let receipt = serde_json::to_value(write.receipt(text)).unwrap();
        assert_eq!(
            receipt,
            json!({
                "external_id": "1797328800.000100",
                "ref": "slack:msg:C0PAY00001:1797328800.000100",
                "url": "https://acme.slack.com/archives/C0PAY00001/p1797328800000100?thread_ts=1797320000.000200&cid=C0PAY00001",
            })
        );
        let nothing = serde_json::to_value(write.receipt("sent")).unwrap();
        assert_eq!(nothing, json!({}));
        let evil = "https://evil.example.com/archives/C0PAY00001/p1797328800000100";
        assert_eq!(
            serde_json::to_value(write.receipt(evil)).unwrap(),
            json!({})
        );
    }
}
