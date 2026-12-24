//! One scan of one scope over one window (SPEC §11).
//!
//! A channel's history holds only its top-level messages. The replies are found by a
//! search of the channel's threads, then read from the threads themselves. The DMs and
//! the mentions are searches. The SDK's windows overlap by minutes, and that covers the
//! search index's lag.

use std::collections::{HashSet, VecDeque};

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Window};
use serde_json::{Value, json};

use crate::bridge::{CHANNEL_PREFIX, DMS, MENTIONS, Session};
use crate::claude::{self, Call, MAX_CALLS, Reply, one_line};
use crate::events::{
    self, Around, Found, Origin, Place, View, bound, channel_label, dm_label, ts_time,
};
use crate::messages::{self, Message, Page};
use crate::settings::is_channel_id;
use crate::slack;

/// Each run starts Claude Code anew, in a few seconds. A window that needs more is partial.
const MAX_RUNS: usize = 6;
const HISTORY_PAGE: u32 = 100;
const SEARCH_PAGE: u32 = 20;
const THREAD_LIMIT: u32 = 1000;
const MAX_MESSAGE: usize = 200;

mod past;

pub use past::{Limits, PastResult, history};

/// What a scan found, what it could not read, and the error that stopped it, if one did.
#[derive(Debug)]
pub struct ScanResult {
    pub found: Found,
    pub missed: Vec<String>,
    pub stopped: Option<claude::Error>,
    /// The workspace's base URL, if a permalink showed it.
    pub workspace: Option<String>,
}

impl ScanResult {
    /// The truth about the window (SPEC §11.2).
    pub fn into_scanned(self) -> Scanned {
        let ScanResult {
            found,
            mut missed,
            stopped,
            ..
        } = self;
        missed.extend(found.problems);
        let events = found.events;
        if let Some(error) = stopped {
            let code = match error {
                claude::Error::NotLoggedIn => ErrorCode::Unauthorized,
                _ => ErrorCode::UpstreamError,
            };
            let message = short(error.to_string());
            return if events.is_empty() {
                Scanned::failed(code, message)
            } else {
                Scanned::partial(events, code, message)
            };
        }
        match missed.as_slice() {
            [] => Scanned::complete(events),
            [only] => Scanned::partial(events, ErrorCode::UpstreamError, short(only.clone())),
            [first, rest @ ..] => Scanned::partial(
                events,
                ErrorCode::UpstreamError,
                short(format!("{first} (and {} more)", rest.len())),
            ),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Watch<'a> {
    Channel(&'a str),
    Dms,
    Mentions,
}

impl<'a> Watch<'a> {
    fn of(scope: &'a str) -> Option<Self> {
        match scope {
            DMS => Some(Self::Dms),
            MENTIONS => Some(Self::Mentions),
            other => other
                .strip_prefix(CHANNEL_PREFIX)
                .filter(|id| is_channel_id(id))
                .map(Self::Channel),
        }
    }
}

/// One call to make, and what its answer is for. `part` is the time it reads: the window, or a
/// piece of it that has pages of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Job {
    History {
        part: Window,
        cursor: Option<String>,
    },
    /// The search for the replies in the channel's threads.
    Replies {
        part: Window,
        cursor: Option<String>,
    },
    Thread {
        root: String,
        cursor: Option<String>,
    },
    /// The search of the DMs or of the mentions.
    Search {
        part: Window,
        cursor: Option<String>,
    },
    /// The latest messages from before the window, to see whether Slack shows any.
    Older,
}

impl Job {
    fn what(&self) -> String {
        match self {
            Job::History { .. } => "the channel history".to_owned(),
            Job::Replies { .. } => "the search for thread replies".to_owned(),
            Job::Thread { root, .. } => format!("thread {root}"),
            Job::Search { .. } => "the search".to_owned(),
            Job::Older => "the look for older messages".to_owned(),
        }
    }
}

pub async fn scan(session: &Session, scope: &str, window: Window) -> ScanResult {
    let _live = session.begin_live();
    let Some(watch) = Watch::of(scope) else {
        return unknown(scope);
    };
    let mut run = Run::new(session, scope, watch, window);
    let stopped = run.read().await.err();
    run.result(stopped)
}

fn unknown(scope: &str) -> ScanResult {
    ScanResult {
        found: Found::default(),
        missed: vec![format!("{scope} is not a scope of this bridge")],
        stopped: None,
        workspace: None,
    }
}

struct Run<'a> {
    session: &'a Session,
    scope: &'a str,
    watch: Watch<'a>,
    window: Window,
    queue: VecDeque<Job>,
    history: Vec<Message>,
    /// The roots of the threads with replies in the window, already queued.
    roots: HashSet<String>,
    /// Each thread read: its root, then its replies.
    threads: Vec<Vec<Message>>,
    hits: Vec<Message>,
    /// `(channel, ts)` keys already added to `hits`.
    seen_hits: HashSet<(String, String)>,
    missed: Vec<String>,
    workspace: Option<String>,
    /// For an import: it follows long threads, and takes nothing for whole that looks cut off.
    past: bool,
    /// Slack says that its plan hides older messages.
    hidden: bool,
    /// Whether Slack shows anything from before the window, once that was asked.
    older: Option<bool>,
}

impl<'a> Run<'a> {
    fn new(session: &'a Session, scope: &'a str, watch: Watch<'a>, window: Window) -> Self {
        Self {
            session,
            scope,
            watch,
            window,
            queue: VecDeque::new(),
            history: Vec::new(),
            roots: HashSet::new(),
            threads: Vec::new(),
            hits: Vec::new(),
            seen_hits: HashSet::new(),
            missed: Vec::new(),
            workspace: None,
            past: false,
            hidden: false,
            older: None,
        }
    }

    fn result(self, stopped: Option<claude::Error>) -> ScanResult {
        ScanResult {
            found: self.events(),
            missed: self.missed,
            stopped,
            workspace: self.workspace,
        }
    }

    async fn read(&mut self) -> Result<(), claude::Error> {
        let (part, cursor) = (self.window, None);
        match self.watch {
            Watch::Channel(_) => {
                self.queue.push_back(Job::History {
                    part,
                    cursor: cursor.clone(),
                });
                self.queue.push_back(Job::Replies { part, cursor });
            }
            Watch::Dms | Watch::Mentions => self.queue.push_back(Job::Search { part, cursor }),
        }
        for _ in 0..MAX_RUNS {
            if self.queue.is_empty() {
                return Ok(());
            }
            let take = self.queue.len().min(MAX_CALLS);
            let jobs: Vec<Job> = self.queue.drain(..take).collect();
            let calls: Vec<Call> = jobs.iter().map(|job| self.call(job)).collect();
            let ran = self.session.claude.run(&calls).await?;
            for (job, reply) in jobs.into_iter().zip(ran.replies) {
                let what = job.what();
                match reply {
                    Ok(Reply::Ok(text)) => self.answer(job, &text),
                    Ok(Reply::Failed(text)) => {
                        self.missed.push(format!("{what}: {}", one_line(&text)));
                    }
                    Err(missing) => self.missed.push(format!("{what}: {missing}")),
                }
            }
        }
        if !self.queue.is_empty() {
            self.missed.push(format!(
                "{} calls left after {MAX_RUNS} runs",
                self.queue.len()
            ));
        }
        Ok(())
    }

    fn call(&self, job: &Job) -> Call {
        let (part, cursor) = match job {
            Job::History { part, cursor }
            | Job::Replies { part, cursor }
            | Job::Search { part, cursor } => (*part, cursor.as_ref()),
            Job::Thread { cursor, .. } => (self.window, cursor.as_ref()),
            Job::Older => (self.window, None),
        };
        let (after, before) = match job {
            Job::Older => (None, bound(part.from(), 1)),
            _ => (Some(bound(part.from(), -1)), bound(part.to(), 1)),
        };
        let (tool, mut input) = match (job, self.watch) {
            (Job::Older, Watch::Channel(id)) => (
                slack::READ_CHANNEL,
                json!({"channel_id": id, "latest": before, "limit": SEARCH_PAGE}),
            ),
            (Job::History { .. }, Watch::Channel(id)) => (
                slack::READ_CHANNEL,
                json!({"channel_id": id, "oldest": after, "latest": before, "limit": HISTORY_PAGE}),
            ),
            (Job::Thread { root, .. }, Watch::Channel(id)) => (
                slack::READ_THREAD,
                json!({"channel_id": id, "message_ts": root, "limit": THREAD_LIMIT}),
            ),
            (Job::Replies { .. }, Watch::Channel(id)) => (
                slack::SEARCH,
                search_input(
                    json!({"filters": format!("in:<#{id}> is:thread")}),
                    after,
                    &before,
                ),
            ),
            (_, Watch::Mentions) => (
                slack::SEARCH,
                search_input(
                    json!({
                        "keywords": [format!("<@{}>", self.session.me.id)],
                        "channel_types": "public_channel,private_channel",
                    }),
                    after,
                    &before,
                ),
            ),
            (_, _) => (
                slack::SEARCH,
                search_input(json!({"channel_types": "im,mpim"}), after, &before),
            ),
        };
        if let (Some(cursor), Some(map)) = (cursor, input.as_object_mut()) {
            map.insert("cursor".into(), json!(cursor));
        }
        Call::new(tool, input)
    }

    fn answer(&mut self, job: Job, text: &str) {
        let what = job.what();
        if let Err(why) = self.take(job, text) {
            self.missed.push(format!("{what}: {why}"));
        }
    }

    fn take(&mut self, job: Job, text: &str) -> Result<(), String> {
        match (job, self.watch) {
            (Job::Older, watch) => {
                let page = match watch {
                    Watch::Channel(id) => messages::parse_history(text, id)?,
                    Watch::Dms | Watch::Mentions => messages::parse_search(text)?,
                };
                self.hidden |= page.hidden;
                let from = self.window.from();
                let mut times = page.messages.iter().filter_map(|m| ts_time(&m.ts));
                self.older = Some(times.any(|at| at < from));
                Ok(())
            }
            (Job::History { part, .. }, Watch::Channel(id)) => {
                let page = messages::parse_history(text, id)?;
                let whole = self.whole(&page, HISTORY_PAGE);
                let messages = page.messages.into_iter();
                let in_window: Vec<Message> = messages.filter(|m| self.contains(m)).collect();
                self.history.extend(in_window);
                if let Some(cursor) = page.cursor {
                    self.queue.push_front(Job::History {
                        part,
                        cursor: Some(cursor),
                    });
                }
                whole
            }
            (Job::Replies { part, .. }, Watch::Channel(id)) => {
                let page = messages::parse_search(text)?;
                let whole = self.whole(&page, SEARCH_PAGE);
                for hit in &page.messages {
                    self.learn(hit);
                    let root = hit.thread_ts.as_ref().filter(|_| hit.is_reply());
                    if let Some(root) = root
                        && hit.channel == id
                        && self.contains(hit)
                        && self.roots.insert(root.clone())
                    {
                        self.queue.push_back(Job::Thread {
                            root: root.clone(),
                            cursor: None,
                        });
                    }
                }
                if let Some(cursor) = page.cursor {
                    self.queue.push_front(Job::Replies {
                        part,
                        cursor: Some(cursor),
                    });
                }
                whole
            }
            (Job::Thread { root, cursor }, Watch::Channel(id)) => {
                let first = cursor.is_none();
                let page = if first {
                    messages::parse_thread(text, id, &root)?
                } else {
                    messages::parse_more_replies(text, id, &root)?
                };
                let whole = self.whole(&page, THREAD_LIMIT);
                if first {
                    self.threads.push(page.messages);
                } else {
                    let mut threads = self.threads.iter_mut();
                    let thread = threads.find(|t| t.first().is_some_and(|m| m.ts == root));
                    let thread = thread.ok_or("its later replies belong to another thread")?;
                    thread.extend(page.messages);
                }
                if page.cursor.is_some() && self.past {
                    self.queue.push_front(Job::Thread {
                        root,
                        cursor: page.cursor,
                    });
                } else if page.cursor.is_some() {
                    self.missed.push(format!(
                        "thread {root} has more than {THREAD_LIMIT} replies"
                    ));
                }
                whole
            }
            (Job::Search { part, .. }, _) => {
                let page = messages::parse_search(text)?;
                let whole = self.whole(&page, SEARCH_PAGE);
                for hit in page.messages {
                    self.learn(&hit);
                    if self.contains(&hit)
                        && self.seen_hits.insert((hit.channel.clone(), hit.ts.clone()))
                    {
                        self.hits.push(hit);
                    }
                }
                if let Some(cursor) = page.cursor {
                    self.queue.push_front(Job::Search {
                        part,
                        cursor: Some(cursor),
                    });
                }
                whole
            }
            (job, _) => Err(format!("{} does not belong in this scope", job.what())),
        }
    }

    /// Whether an import can take a page of at most `limit` messages for all there is.
    fn whole(&mut self, page: &Page, limit: u32) -> Result<(), String> {
        self.hidden |= page.hidden;
        if self.past && page.looks_cut(limit) {
            return Err("Slack doesn't say whether there is more".to_owned());
        }
        Ok(())
    }

    fn contains(&self, message: &Message) -> bool {
        ts_time(&message.ts).is_some_and(|at| self.window.contains(at))
    }

    fn learn(&mut self, message: &Message) {
        if self.workspace.is_none() {
            self.workspace = events::workspace_of(message);
        }
    }

    fn events(&self) -> Found {
        let known = self.session.workspace();
        let view = View {
            me: &self.session.me,
            workspace: self.workspace.as_deref().or(known.as_deref()),
            origin: Origin::Scope(self.scope),
        };
        let mut found = Found::default();
        match self.watch {
            Watch::Channel(id) => self.channel_events(&view, id, &mut found),
            Watch::Dms => {
                for hit in &self.hits {
                    let place = Place {
                        channel: hit.channel.clone(),
                        label: dm_label(hit, &self.session.me.id),
                        dm: true,
                    };
                    let root = (!hit.is_reply()).then_some(hit);
                    let around = Around {
                        kind: events::DM,
                        root,
                        context: &[],
                    };
                    view.event(&place, hit, around, &mut found);
                }
            }
            Watch::Mentions => {
                // The search matches words, so a hit can lack the mention itself.
                for hit in self.hits.iter().filter(|h| view.mentions_me(h)) {
                    let place = Place {
                        channel: hit.channel.clone(),
                        label: channel_label(hit.channel_label.as_deref(), &hit.channel),
                        dm: false,
                    };
                    let root = (!hit.is_reply()).then_some(hit);
                    let around = Around {
                        kind: events::MENTION,
                        root,
                        context: &[],
                    };
                    view.event(&place, hit, around, &mut found);
                }
            }
        }
        found
    }

    fn channel_events(&self, view: &View<'_>, id: &str, found: &mut Found) {
        let named = self
            .session
            .channels
            .iter()
            .find(|c| c.id == id)
            .map(|c| format!("#{}", c.name));
        let seen_label = self
            .history
            .iter()
            .chain(self.threads.iter().flatten())
            .find_map(|m| m.channel_label.clone());
        let place = Place {
            channel: id.to_owned(),
            label: named.unwrap_or_else(|| channel_label(seen_label.as_deref(), id)),
            dm: false,
        };
        let mut done: HashSet<String> = HashSet::new();
        for thread in &self.threads {
            view.thread_events(&place, thread, |m| self.contains(m), &mut done, found);
        }
        // A reply sent to the channel too is in the history: its thread already gave it.
        for message in &self.history {
            if !done.insert(message.ts.clone()) {
                continue;
            }
            let around = Around {
                kind: view.channel_kind(message, false),
                root: Some(message),
                context: &[],
            };
            view.event(&place, message, around, found);
        }
    }
}

/// The input of every search: newest first, no surrounding messages, bots included.
fn search_input(base: Value, after: Option<String>, before: &str) -> Value {
    let mut input = base;
    if let Some(map) = input.as_object_mut() {
        if let Some(after) = after {
            map.insert("after".into(), json!(after));
        }
        map.insert("before".into(), json!(before));
        map.insert("sort".into(), json!("timestamp"));
        map.insert("include_context".into(), json!(false));
        map.insert("include_bots".into(), json!(true));
        map.insert("limit".into(), json!(SEARCH_PAGE));
        map.insert("natural_language_query".into(), json!(""));
    }
    input
}

fn short(text: String) -> String {
    if text.chars().count() <= MAX_MESSAGE {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_MESSAGE - 1).collect();
    cut.push('…');
    cut
}
