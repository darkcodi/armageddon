//! Actions (SPEC §12): a reply, a new message and a reaction, each exactly as approved.
//!
//! The reads that check the preconditions run first. Then the write runs alone: the
//! bridge's mod gives its input to Slack as it is, with no model between them.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io;
use std::path::Path;

use armageddon_bridge::sdk::{Acted, CheckOutcome};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::check::CheckRequest;
use armageddon_proto::error::{ErrorDetail, Problem};
use armageddon_proto::payloads::{MessageReact, MessageReply, MessageSend, StandardPayload};
use armageddon_proto::{ErrorCode, PreconditionName, Timestamp};
use serde_json::{Value, json};

use crate::bridge::Session;
use crate::claude::{self, Call, Reply, one_line};
use crate::events::ts_time;
use crate::messages::Message;
use crate::requests::{Located, Reader, message_ref, read_thread, refused};
use crate::slack::{self, is_conversation_id, is_user_id};

pub const REPLY: &str = "message.reply";
pub const SEND: &str = "message.send";
pub const REACT: &str = "message.react";

pub const EXISTS: &str = "exists";
pub const NOT_REPLIED_SINCE: &str = "not_replied_since";
pub const SLACK_EXISTS: &str = "slack.exists";
pub const SLACK_NOT_REPLIED_SINCE: &str = "slack.not_replied_since";
pub const SLACK_THREAD_QUIET_SINCE: &str = "slack.thread_quiet_since";

/// The connector's limit for one message.
const MAX_TEXT_CHARS: usize = 5000;
const MAX_EMOJI_CHARS: usize = 100;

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

/// What `POST /v1/check` found, before it becomes a bridge answer.
#[derive(Debug)]
pub struct Checking {
    pub outcome: CheckOutcome,
    /// Claude Code failed in a way that needs the bridge to configure again.
    pub needs_setup: bool,
    /// The workspace's base URL, if a search permalink revealed it.
    pub workspace: Option<String>,
}

impl Checking {
    fn plain(outcome: CheckOutcome) -> Self {
        Self {
            outcome,
            needs_setup: false,
            workspace: None,
        }
    }
}

enum ParsedCheck {
    Exists {
        precondition: PreconditionName,
        target: String,
        wanted: bool,
    },
    NotRepliedSince {
        precondition: PreconditionName,
        thread: String,
        since: Timestamp,
    },
    ThreadQuietSince {
        precondition: PreconditionName,
        thread: String,
        since: Timestamp,
    },
}

/// Evaluates named preconditions without performing any write (`POST /v1/check`, SPEC §9.7).
pub async fn check_preconditions(session: Option<&Session>, req: &CheckRequest) -> Checking {
    if req.preconditions.is_empty() {
        return Checking::plain(CheckOutcome::ok());
    }
    let mut parsed = Vec::with_capacity(req.preconditions.as_map().len());
    for (name, value) in req.preconditions.as_map() {
        let Ok(precondition) = PreconditionName::try_from(name.as_str()) else {
            return Checking::plain(CheckOutcome::error(
                ErrorCode::InvalidPayload,
                format!("invalid precondition name {name}"),
                None,
            ));
        };
        let check = match name.as_str() {
            SLACK_EXISTS => match parse_slack_exists_value(value, None) {
                Ok((target, wanted)) => ParsedCheck::Exists {
                    precondition,
                    target,
                    wanted,
                },
                Err(why) => {
                    return Checking::plain(CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("preconditions.{name}: {why}"),
                        None,
                    ));
                }
            },
            SLACK_NOT_REPLIED_SINCE => match parse_thread_since_value(value, None, false) {
                Ok((thread, since)) => ParsedCheck::NotRepliedSince {
                    precondition,
                    thread,
                    since,
                },
                Err(why) => {
                    return Checking::plain(CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("preconditions.{name}: {why}"),
                        None,
                    ));
                }
            },
            SLACK_THREAD_QUIET_SINCE => match parse_thread_since_value(value, None, false) {
                Ok((thread, since)) => ParsedCheck::ThreadQuietSince {
                    precondition,
                    thread,
                    since,
                },
                Err(why) => {
                    return Checking::plain(CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("preconditions.{name}: {why}"),
                        None,
                    ));
                }
            },
            _ => {
                return Checking::plain(CheckOutcome::unsupported(
                    precondition,
                    format!("Slack bridge does not evaluate precondition {name}"),
                ));
            }
        };
        parsed.push(check);
    }

    let Some(session) = session else {
        return Checking::plain(CheckOutcome::error(
            ErrorCode::Unavailable,
            "the bridge is not configured",
            None,
        ));
    };

    let ignore: HashSet<&str> = req.ignore_receipts.iter().map(|r| r.as_str()).collect();
    let mut reader = Reader::new(session);
    for check in parsed {
        let outcome = match check {
            ParsedCheck::Exists {
                precondition,
                target,
                wanted,
            } => match target_exists(&mut reader, &target).await {
                Ok(Ok(true)) if wanted => None,
                Ok(Ok(true)) => Some(CheckOutcome::failed(
                    precondition,
                    "true",
                    Some(format!("{target} still exists")),
                )),
                Ok(Ok(false)) if !wanted => None,
                Ok(Ok(false)) => Some(CheckOutcome::failed(
                    precondition,
                    "absent",
                    Some(format!("{target} does not exist")),
                )),
                Ok(Err((code, why))) => Some(CheckOutcome::error(code, why, None)),
                Err(error) => {
                    return Checking {
                        outcome: CheckOutcome::error(code_of(&error), error.to_string(), None),
                        needs_setup: error.needs_setup(),
                        workspace: reader.workspace,
                    };
                }
            },
            ParsedCheck::NotRepliedSince {
                precondition,
                thread,
                since,
            } => {
                let Some((channel, ts)) = message_ref(&thread) else {
                    return Checking {
                        outcome: CheckOutcome::error(
                            ErrorCode::InvalidPayload,
                            format!("preconditions.{precondition}: not a Slack message ref"),
                            None,
                        ),
                        needs_setup: false,
                        workspace: reader.workspace,
                    };
                };
                match reader.locate(channel, ts).await {
                    Ok(Ok(located)) => {
                        if !located.complete {
                            Some(CheckOutcome::error(
                                ErrorCode::UpstreamError,
                                "the thread is too long to check that you did not reply",
                                None,
                            ))
                        } else {
                            latest_my_reply(&located, channel, &session.me.id, since, &ignore).map(
                                |at| {
                                    CheckOutcome::failed(
                                        precondition,
                                        at.to_string(),
                                        Some(format!("you replied in thread at {at}")),
                                    )
                                },
                            )
                        }
                    }
                    Ok(Err((ErrorCode::NotFound, _))) => Some(CheckOutcome::failed(
                        precondition,
                        "absent",
                        Some(format!("thread {thread} does not exist")),
                    )),
                    Ok(Err((code, why))) => Some(CheckOutcome::error(code, why, None)),
                    Err(error) => {
                        return Checking {
                            outcome: CheckOutcome::error(code_of(&error), error.to_string(), None),
                            needs_setup: error.needs_setup(),
                            workspace: reader.workspace,
                        };
                    }
                }
            }
            ParsedCheck::ThreadQuietSince {
                precondition,
                thread,
                since,
            } => {
                let Some((channel, ts)) = message_ref(&thread) else {
                    return Checking {
                        outcome: CheckOutcome::error(
                            ErrorCode::InvalidPayload,
                            format!("preconditions.{precondition}: not a Slack message ref"),
                            None,
                        ),
                        needs_setup: false,
                        workspace: reader.workspace,
                    };
                };
                match reader.locate(channel, ts).await {
                    Ok(Ok(located)) => {
                        if !located.complete {
                            Some(CheckOutcome::error(
                                ErrorCode::UpstreamError,
                                "the thread is too long to check that it stayed quiet",
                                None,
                            ))
                        } else {
                            latest_activity(&located, channel, since, &ignore).map(|(at, msg)| {
                                CheckOutcome::failed(
                                    precondition,
                                    at.to_string(),
                                    Some(quiet_message(msg, at)),
                                )
                            })
                        }
                    }
                    Ok(Err((ErrorCode::NotFound, _))) => Some(CheckOutcome::failed(
                        precondition,
                        "absent",
                        Some(format!("thread {thread} does not exist")),
                    )),
                    Ok(Err((code, why))) => Some(CheckOutcome::error(code, why, None)),
                    Err(error) => {
                        return Checking {
                            outcome: CheckOutcome::error(code_of(&error), error.to_string(), None),
                            needs_setup: error.needs_setup(),
                            workspace: reader.workspace,
                        };
                    }
                }
            }
        };
        if let Some(outcome) = outcome {
            return Checking {
                outcome,
                needs_setup: false,
                workspace: reader.workspace,
            };
        }
    }

    Checking {
        outcome: CheckOutcome::ok(),
        needs_setup: false,
        workspace: reader.workspace,
    }
}

enum SlackTarget<'a> {
    Message(&'a str, &'a str),
    ChannelOrUser(&'a str),
}

fn parse_target_ref(text: &str) -> Option<SlackTarget<'_>> {
    if let Some((channel, ts)) = message_ref(text) {
        Some(SlackTarget::Message(channel, ts))
    } else {
        target(text).map(SlackTarget::ChannelOrUser)
    }
}

/// Strictly read-only existence check for a Slack message, channel/DM, or user ref.
async fn target_exists(
    reader: &mut Reader<'_>,
    target_ref: &str,
) -> Result<Result<bool, (ErrorCode, String)>, claude::Error> {
    let Some(kind) = parse_target_ref(target_ref) else {
        return Ok(Err((
            ErrorCode::InvalidPayload,
            "not a Slack message, channel, or user ref".to_owned(),
        )));
    };
    match kind {
        SlackTarget::Message(channel, ts) => {
            let answer = reader.read_one(read_thread(channel, ts)).await?;
            let found = match answer {
                Ok(text) => crate::messages::parse_thread(&text, channel, ts),
                Err(why) => Err(why),
            };
            match found {
                Ok(_) => Ok(Ok(true)),
                Err(why) => {
                    let (code, why) = refused(&why);
                    if code == ErrorCode::NotFound {
                        Ok(Ok(false))
                    } else {
                        Ok(Err((code, why)))
                    }
                }
            }
        }
        SlackTarget::ChannelOrUser(to) => {
            let read = if is_user_id(to) {
                Call::new(
                    slack::READ_USER_PROFILE,
                    json!({"user_id": to, "response_format": "concise"}),
                )
            } else {
                Call::new(slack::READ_CHANNEL, json!({"channel_id": to, "limit": 1}))
            };
            match reader.read_one(read).await? {
                Ok(_) => Ok(Ok(true)),
                Err(why) => {
                    let (code, why) = refused(&why);
                    if code == ErrorCode::NotFound {
                        Ok(Ok(false))
                    } else {
                        Ok(Err((code, why)))
                    }
                }
            }
        }
    }
}

fn is_ignored(channel: &str, ts: &str, ignore: &HashSet<&str>) -> bool {
    if ignore.is_empty() {
        return false;
    }
    let msg_ref = format!("slack:msg:{channel}:{ts}");
    ignore.contains(msg_ref.as_str())
}

fn latest_my_reply(
    located: &Located,
    channel: &str,
    me: &str,
    since: Timestamp,
    ignore: &HashSet<&str>,
) -> Option<Timestamp> {
    located
        .messages
        .iter()
        .filter(|m| m.user.as_deref() == Some(me))
        .filter(|m| !is_ignored(channel, &m.ts, ignore))
        .filter_map(|m| ts_time(&m.ts))
        .filter(|at| *at > since)
        .max()
}

fn latest_activity<'a>(
    located: &'a Located,
    channel: &str,
    since: Timestamp,
    ignore: &HashSet<&str>,
) -> Option<(Timestamp, &'a Message)> {
    located
        .messages
        .iter()
        .filter(|m| !is_ignored(channel, &m.ts, ignore))
        .filter_map(|m| ts_time(&m.ts).map(|at| (at, m)))
        .filter(|(at, _)| *at > since)
        .max_by_key(|(at, _)| *at)
}

fn quiet_message(msg: &Message, at: Timestamp) -> String {
    let who = msg
        .user_name
        .as_deref()
        .or(msg.user.as_deref())
        .unwrap_or("someone");
    let snippet = one_line(&msg.raw);
    if snippet.is_empty() {
        format!("New message from {who} at {at}")
    } else {
        format!("New message from {who} at {at}: {snippet}")
    }
}

fn parse_slack_exists_value(
    value: &Value,
    default_target: Option<&str>,
) -> Result<(String, bool), String> {
    match value {
        Value::Bool(wanted) => {
            let target = default_target.ok_or_else(|| "target is required".to_owned())?;
            Ok((target.to_owned(), *wanted))
        }
        Value::String(s) => {
            if parse_target_ref(s).is_none() {
                return Err("not a Slack message, channel, or user ref".to_owned());
            }
            Ok((s.clone(), true))
        }
        Value::Object(obj) => {
            let wanted = match obj.get("exists") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("exists must be a boolean".to_owned()),
            };
            let target = match obj.get("target").or_else(|| obj.get("ref")) {
                Some(Value::String(s)) => s.as_str(),
                Some(_) => return Err("target must be a string".to_owned()),
                None => default_target.ok_or_else(|| "target is required".to_owned())?,
            };
            if parse_target_ref(target).is_none() {
                return Err("not a Slack message, channel, or user ref".to_owned());
            }
            Ok((target.to_owned(), wanted))
        }
        _ => Err("expected a boolean, ref string, or object".to_owned()),
    }
}

fn parse_thread_since_value(
    value: &Value,
    default_thread: Option<&str>,
    allow_bare_timestamp: bool,
) -> Result<(String, Timestamp), String> {
    if allow_bare_timestamp && let Some(s) = value.as_str() {
        let since = Timestamp::parse(s).map_err(|e| format!("since: {e}"))?;
        let thread = default_thread.ok_or_else(|| "thread is required".to_owned())?;
        if message_ref(thread).is_none() {
            return Err("not a Slack message ref".to_owned());
        }
        return Ok((thread.to_owned(), since));
    }
    let Some(obj) = value.as_object() else {
        return Err("expected an object with thread and since".to_owned());
    };
    let since_str = obj
        .get("since")
        .and_then(Value::as_str)
        .ok_or_else(|| "since must be an RFC 3339 timestamp string".to_owned())?;
    let since = Timestamp::parse(since_str).map_err(|e| format!("since: {e}"))?;
    let thread = match obj
        .get("thread")
        .or_else(|| obj.get("ref"))
        .or_else(|| obj.get("in"))
    {
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("thread must be a string".to_owned()),
        None => default_thread.ok_or_else(|| "thread is required".to_owned())?,
    };
    if message_ref(thread).is_none() {
        return Err("thread is not a Slack message ref".to_owned());
    }
    Ok((thread.to_owned(), since))
}

struct ExistsCheck {
    name: &'static str,
    target: String,
    wanted: bool,
}

struct ThreadSinceCheck {
    name: &'static str,
    thread: String,
    since: Timestamp,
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

    /// Parses `exists` and `slack.exists` preconditions for an action whose own target is `own`.
    fn exists_checks(&self, own: &str) -> Result<Vec<ExistsCheck>, Box<Acted>> {
        let mut checks = Vec::new();
        if let Some(res) = self.action.preconditions.exists() {
            let wanted = res.map_err(|e| Box::new(invalid_precondition(EXISTS, &e.to_string())))?;
            checks.push(ExistsCheck {
                name: EXISTS,
                target: own.to_owned(),
                wanted,
            });
        }
        if let Some(value) = self.action.preconditions.as_map().get(SLACK_EXISTS) {
            let (target, wanted) = parse_slack_exists_value(value, Some(own))
                .map_err(|why| Box::new(invalid_precondition(SLACK_EXISTS, &why)))?;
            checks.push(ExistsCheck {
                name: SLACK_EXISTS,
                target,
                wanted,
            });
        }
        Ok(checks)
    }

    /// Parses `not_replied_since` and `slack.not_replied_since` preconditions.
    fn not_replied_checks(&self, own_thread: &str) -> Result<Vec<ThreadSinceCheck>, Box<Acted>> {
        let mut checks = Vec::new();
        if let Some(res) = self.action.preconditions.not_replied_since() {
            let since =
                res.map_err(|e| Box::new(invalid_precondition(NOT_REPLIED_SINCE, &e.to_string())))?;
            checks.push(ThreadSinceCheck {
                name: NOT_REPLIED_SINCE,
                thread: own_thread.to_owned(),
                since,
            });
        }
        if let Some(value) = self
            .action
            .preconditions
            .as_map()
            .get(SLACK_NOT_REPLIED_SINCE)
        {
            let (thread, since) = parse_thread_since_value(value, Some(own_thread), true)
                .map_err(|why| Box::new(invalid_precondition(SLACK_NOT_REPLIED_SINCE, &why)))?;
            checks.push(ThreadSinceCheck {
                name: SLACK_NOT_REPLIED_SINCE,
                thread,
                since,
            });
        }
        Ok(checks)
    }

    /// Parses `slack.thread_quiet_since` if attached to an action.
    fn thread_quiet_check(
        &self,
        default_thread: Option<&str>,
    ) -> Result<Option<ThreadSinceCheck>, Box<Acted>> {
        let Some(value) = self
            .action
            .preconditions
            .as_map()
            .get(SLACK_THREAD_QUIET_SINCE)
        else {
            return Ok(None);
        };
        let (thread, since) = parse_thread_since_value(value, default_thread, false)
            .map_err(|why| Box::new(invalid_precondition(SLACK_THREAD_QUIET_SINCE, &why)))?;
        Ok(Some(ThreadSinceCheck {
            name: SLACK_THREAD_QUIET_SINCE,
            thread,
            since,
        }))
    }

    /// Evaluates existence checks for targets other than the action's already-checked own target.
    async fn check_other_exists(
        &mut self,
        checks: &[ExistsCheck],
        already_checked: Option<&str>,
    ) -> Result<(), Box<Acted>> {
        for check in checks {
            if already_checked == Some(check.target.as_str()) {
                continue;
            }
            match target_exists(&mut self.reader, &check.target).await {
                Ok(Ok(true)) if !check.wanted => {
                    return Err(Box::new(Acted::precondition_failed(
                        check.name,
                        json!(true),
                    )));
                }
                Ok(Ok(true)) => {}
                Ok(Ok(false)) if check.wanted => {
                    return Err(Box::new(Acted::precondition_failed_finding_nothing(
                        check.name,
                    )));
                }
                Ok(Ok(false)) => {}
                Ok(Err((code, why))) => return Err(Box::new(Acted::failed(code, why))),
                Err(error) => return Err(Box::new(self.stopped(&error))),
            }
        }
        Ok(())
    }

    /// Evaluates `slack.thread_quiet_since`, reusing `cached` if it matches the requested thread.
    async fn check_thread_quiet(
        &mut self,
        check: &ThreadSinceCheck,
        cached: Option<(&str, &Located)>,
    ) -> Result<(), Box<Acted>> {
        let Some((channel, ts)) = message_ref(&check.thread) else {
            return Err(Box::new(invalid_precondition(
                check.name,
                "not a Slack message ref",
            )));
        };
        let owned;
        let located = match cached {
            Some((ref_str, located)) if ref_str == check.thread => located,
            _ => {
                owned = match self.reader.locate(channel, ts).await {
                    Ok(Ok(located)) => located,
                    Ok(Err((ErrorCode::NotFound, _))) => {
                        return Err(Box::new(Acted::precondition_failed_finding_nothing(
                            check.name,
                        )));
                    }
                    Ok(Err((code, why))) => return Err(Box::new(Acted::failed(code, why))),
                    Err(error) => return Err(Box::new(self.stopped(&error))),
                };
                &owned
            }
        };
        if !located.complete {
            let why = "the thread is too long to check that it stayed quiet";
            return Err(Box::new(Acted::failed(ErrorCode::UpstreamError, why)));
        }
        let ignore = HashSet::new();
        if let Some((at, _)) = latest_activity(located, channel, check.since, &ignore) {
            return Err(Box::new(Acted::precondition_failed(check.name, at)));
        }
        Ok(())
    }

    async fn reply(&mut self, reply: &MessageReply) -> Prepared {
        let Some((channel, ts)) = message_ref(reply.r#in.as_str()) else {
            return Err(Box::new(invalid("in", "not a Slack message ref")));
        };
        let own = reply.r#in.as_str();
        let exists_checks = self.exists_checks(own)?;
        let quiet_check = self.thread_quiet_check(Some(own))?;
        // The reply goes to the root: Slack does not take a reply's ts as a thread.
        let located = match self.reader.locate(channel, ts).await {
            Ok(Ok(located)) => located,
            Ok(Err((ErrorCode::NotFound, why))) => {
                if let Some(wanted) = exists_checks.iter().find(|c| c.target == own && c.wanted) {
                    return Err(Box::new(Acted::precondition_failed_finding_nothing(
                        wanted.name,
                    )));
                }
                // The message that it answers can be gone with the thread.
                self.check_other_exists(&exists_checks, Some(own)).await?;
                return Err(Box::new(Acted::failed(ErrorCode::NotFound, why)));
            }
            Ok(Err((code, why))) => return Err(Box::new(Acted::failed(code, why))),
            Err(error) => return Err(Box::new(self.stopped(&error))),
        };
        if let Some(unwanted) = exists_checks.iter().find(|c| c.target == own && !c.wanted) {
            return Err(Box::new(Acted::precondition_failed(
                unwanted.name,
                json!(true),
            )));
        }
        self.check_other_exists(&exists_checks, Some(own)).await?;
        let not_replied = self.not_replied_checks(own)?;
        let ignore = HashSet::new();
        for check in &not_replied {
            let Some((thread_channel, thread_ts)) = message_ref(&check.thread) else {
                return Err(Box::new(invalid_precondition(
                    check.name,
                    "not a Slack message ref",
                )));
            };
            let owned;
            let thread = if check.thread == own {
                &located
            } else {
                owned = match self.reader.locate(thread_channel, thread_ts).await {
                    Ok(Ok(found)) => found,
                    Ok(Err((ErrorCode::NotFound, _))) => {
                        return Err(Box::new(Acted::precondition_failed_finding_nothing(
                            check.name,
                        )));
                    }
                    Ok(Err((code, why))) => return Err(Box::new(Acted::failed(code, why))),
                    Err(error) => return Err(Box::new(self.stopped(&error))),
                };
                &owned
            };
            if !thread.complete {
                let why = "the thread is too long to check that you did not reply";
                return Err(Box::new(Acted::failed(ErrorCode::UpstreamError, why)));
            }
            if let Some(at) = latest_my_reply(
                thread,
                thread_channel,
                &self.session.me.id,
                check.since,
                &ignore,
            ) {
                return Err(Box::new(Acted::precondition_failed(check.name, at)));
            }
        }
        if let Some(quiet) = &quiet_check {
            self.check_thread_quiet(quiet, Some((own, &located)))
                .await?;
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
        let own = send.to.as_str();
        let exists_checks = self.exists_checks(own)?;
        let quiet_check = self.thread_quiet_check(None)?;
        if exists_checks.iter().any(|c| c.target == own) {
            match target_exists(&mut self.reader, own).await {
                Ok(Ok(true)) => {
                    if let Some(unwanted) =
                        exists_checks.iter().find(|c| c.target == own && !c.wanted)
                    {
                        return Err(Box::new(Acted::precondition_failed(
                            unwanted.name,
                            json!(true),
                        )));
                    }
                }
                Ok(Ok(false)) => {
                    if let Some(wanted) = exists_checks.iter().find(|c| c.target == own && c.wanted)
                    {
                        return Err(Box::new(Acted::precondition_failed_finding_nothing(
                            wanted.name,
                        )));
                    }
                    return Err(Box::new(Acted::failed(
                        ErrorCode::NotFound,
                        format!("{own} does not exist"),
                    )));
                }
                Ok(Err((code, why))) => return Err(Box::new(Acted::failed(code, why))),
                Err(error) => return Err(Box::new(self.stopped(&error))),
            }
        }
        self.check_other_exists(&exists_checks, Some(own)).await?;
        if let Some(quiet) = &quiet_check {
            self.check_thread_quiet(quiet, None).await?;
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
        let own = react.on.as_str();
        let exists_checks = self.exists_checks(own)?;
        let quiet_check = self.thread_quiet_check(Some(own))?;
        if exists_checks.iter().any(|c| c.target == own) {
            match target_exists(&mut self.reader, own).await {
                Ok(Ok(true)) => {
                    if let Some(unwanted) =
                        exists_checks.iter().find(|c| c.target == own && !c.wanted)
                    {
                        return Err(Box::new(Acted::precondition_failed(
                            unwanted.name,
                            json!(true),
                        )));
                    }
                }
                Ok(Ok(false)) => {
                    if let Some(wanted) = exists_checks.iter().find(|c| c.target == own && c.wanted)
                    {
                        return Err(Box::new(Acted::precondition_failed_finding_nothing(
                            wanted.name,
                        )));
                    }
                    return Err(Box::new(Acted::failed(
                        ErrorCode::NotFound,
                        format!("{own} does not exist"),
                    )));
                }
                Ok(Err((code, why))) => return Err(Box::new(Acted::failed(code, why))),
                Err(error) => return Err(Box::new(self.stopped(&error))),
            }
        }
        self.check_other_exists(&exists_checks, Some(own)).await?;
        if let Some(quiet) = &quiet_check {
            self.check_thread_quiet(quiet, None).await?;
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

    #[test]
    fn slack_precondition_param_parsers_validate_shapes() {
        let msg = "slack:msg:C0PAY00001:1797328800.000100";
        assert_eq!(
            parse_slack_exists_value(&json!({"target": msg, "exists": true}), None),
            Ok((msg.to_owned(), true))
        );
        assert_eq!(
            parse_slack_exists_value(&json!({"target": msg}), None),
            Ok((msg.to_owned(), true))
        );
        assert_eq!(
            parse_slack_exists_value(&json!({"target": msg, "exists": false}), None),
            Ok((msg.to_owned(), false))
        );
        assert_eq!(
            parse_slack_exists_value(&json!(true), Some(msg)),
            Ok((msg.to_owned(), true))
        );
        assert!(parse_slack_exists_value(&json!(true), None).is_err());
        assert!(parse_slack_exists_value(&json!({"target": msg, "exists": "yes"}), None).is_err());
        assert!(parse_slack_exists_value(&json!({"target": "jira:issue:PAY-1"}), None).is_err());

        let since = "2026-12-15T07:45:00Z";
        let expected_ts = Timestamp::parse(since).unwrap();
        assert_eq!(
            parse_thread_since_value(&json!({"thread": msg, "since": since}), None, false),
            Ok((msg.to_owned(), expected_ts))
        );
        assert_eq!(
            parse_thread_since_value(&json!(since), Some(msg), true),
            Ok((msg.to_owned(), expected_ts))
        );
        assert!(parse_thread_since_value(&json!(since), Some(msg), false).is_err());
        assert!(parse_thread_since_value(&json!({"since": since}), None, false).is_err());
        assert!(
            parse_thread_since_value(&json!({"thread": msg, "since": "nope"}), None, false)
                .is_err()
        );
    }
}
