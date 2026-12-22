//! Requests (SPEC §13.4): a whole thread, and a message search. Each one only reads.
//!
//! A search hit gets the kind a scan gives it, or the daemon sees an edit. So the bridge
//! reads the thread of each channel reply it finds, to know if the user took part.

use std::collections::HashSet;

use armageddon_bridge::sdk::Answered;
use armageddon_proto::ErrorCode;
use armageddon_proto::error::Problem;
use armageddon_proto::limits::MAX_MESSAGE_CHARS;
use armageddon_proto::requests::{RefParams, RequestCall, SearchParams, StandardParams};
use serde_json::{Map, Value, json};

use crate::bridge::{CHANNEL_PREFIX, DMS, MENTIONS, Session};
use crate::claude::{self, Call, MAX_CALLS, Reply, one_line};
use crate::events::{self, Around, Found, Origin, Place, View, dm_label, is_dm, workspace_of};
use crate::messages::{self, Message, is_ts};
use crate::settings::is_channel_id;
use crate::slack::{self, is_conversation_id};

const MAX_QUERY_CHARS: usize = 200;
const MAX_SEARCH: u32 = 50;
const DEFAULT_SEARCH: u32 = 20;
const SEARCH_PAGE: u32 = 20;
const MAX_SEARCH_PAGES: usize = 3;
const THREAD_LIMIT: u32 = 1000;

/// A word that starts with one of these is a Slack search filter, not a keyword.
const MODIFIERS: [&str; 11] = [
    "in:", "from:", "with:", "creator:", "has:", "hasmy:", "is:", "before:", "after:", "on:",
    "during:",
];

/// The channel and ts of `slack:msg:<channel>:<ts>`.
pub fn message_ref(text: &str) -> Option<(&str, &str)> {
    let (channel, ts) = text.strip_prefix("slack:msg:")?.split_once(':')?;
    (is_conversation_id(channel) && is_ts(ts)).then_some((channel, ts))
}

/// Problems with a request's params that its schema can't see (SPEC §9.6).
pub fn check(call: &RequestCall, session: Option<&Session>) -> Vec<Problem> {
    let Some(Ok(params)) = call.standard_params() else {
        return Vec::new();
    };
    match params {
        StandardParams::Thread(params) => check_thread(&params),
        StandardParams::Search(params) => check_search(&params, session),
        _ => Vec::new(),
    }
}

fn check_thread(params: &RefParams) -> Vec<Problem> {
    match message_ref(params.r#ref.as_str()) {
        Some(_) => Vec::new(),
        None => vec![Problem::new("ref", "not a Slack message ref")],
    }
}

fn check_search(params: &SearchParams, session: Option<&Session>) -> Vec<Problem> {
    let mut problems = Vec::new();
    let query = params.query.trim();
    if query.is_empty() {
        problems.push(Problem::new("query", "the query is empty"));
    } else if query.chars().count() > MAX_QUERY_CHARS {
        let message = format!("the query is over {MAX_QUERY_CHARS} characters");
        problems.push(Problem::new("query", message));
    }
    if let Some(limit) = params.limit
        && !(1..=MAX_SEARCH).contains(&limit)
    {
        let message = format!("the limit is 1 to {MAX_SEARCH}");
        problems.push(Problem::new("limit", message));
    }
    if let Some(scope) = &params.scope
        && !known_scope(scope.as_str(), session)
    {
        problems.push(Problem::new("scope", "not a scope of this bridge"));
    }
    problems
}

fn known_scope(scope: &str, session: Option<&Session>) -> bool {
    match scope {
        DMS | MENTIONS => true,
        other => other
            .strip_prefix(CHANNEL_PREFIX)
            .is_some_and(|id| match session {
                Some(session) => session.channels.iter().any(|c| c.id == id),
                None => is_channel_id(id),
            }),
    }
}

/// What a request read, before it is an answer: the bridge logs the rest.
#[derive(Debug)]
pub struct Reading {
    pub kind: &'static str,
    /// The events, or why the request failed.
    pub outcome: Result<Found, (ErrorCode, String)>,
    /// Claude Code failed in a way that needs the bridge to configure again.
    pub needs_setup: bool,
    /// The workspace's base URL, if a permalink showed it.
    pub workspace: Option<String>,
}

impl Reading {
    pub fn into_answered(self) -> Answered {
        match self.outcome {
            Ok(found) => Answered::events(found.events),
            Err((code, why)) => Answered::failed(code, short(&why)),
        }
    }
}

/// Reads what a request of a kind the bridge declared asks for. The SDK answers `scan`
/// and `test.ping`.
pub async fn read(session: &Session, call: &RequestCall) -> Reading {
    let mut reader = Reader::new(session);
    let origin = Origin::Request(call.request_id.as_str());
    let (kind, read) = match call.standard_params() {
        Some(Ok(StandardParams::Thread(params))) => {
            ("thread", reader.thread(&params, origin).await)
        }
        Some(Ok(StandardParams::Search(params))) => {
            ("search", reader.search(&params, origin).await)
        }
        Some(Err(e)) => (
            "request",
            Ok(Err((ErrorCode::InvalidParams, e.to_string()))),
        ),
        _ => (
            "request",
            Ok(Err((
                ErrorCode::UnknownKind,
                "not a kind of this bridge".into(),
            ))),
        ),
    };
    let (outcome, needs_setup) = match read {
        Ok(outcome) => (outcome, false),
        Err(error) => {
            let code = match error {
                claude::Error::NotLoggedIn => ErrorCode::Unauthorized,
                _ => ErrorCode::UpstreamError,
            };
            (Err((code, error.to_string())), error.needs_setup())
        }
    };
    Reading {
        kind,
        outcome,
        needs_setup,
        workspace: reader.workspace,
    }
}

/// The events, or why the request failed.
type Outcome = Result<Found, (ErrorCode, String)>;

pub(crate) struct Reader<'a> {
    session: &'a Session,
    /// The workspace's base URL, if a permalink showed it.
    pub workspace: Option<String>,
}

/// A message's whole thread, found from the message itself.
pub(crate) struct Located {
    /// The thread's root: its first message.
    pub root: String,
    pub messages: Vec<Message>,
    /// The search hit of the message, which names its channel's people in a DM.
    pub hit: Option<Message>,
    /// False when the thread has more replies than one read gives.
    pub complete: bool,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(session: &'a Session) -> Self {
        Self {
            session,
            workspace: None,
        }
    }

    /// Makes the calls, a few per run. Each one gives the tool's text or why it has none.
    pub(crate) async fn read(
        &mut self,
        calls: &[Call],
    ) -> Result<Vec<Result<String, String>>, claude::Error> {
        let mut answers = Vec::new();
        for chunk in calls.chunks(MAX_CALLS) {
            let ran = self.session.claude.run(chunk).await?;
            answers.extend(ran.replies.into_iter().map(|reply| match reply {
                Ok(Reply::Ok(text)) => Ok(text),
                Ok(Reply::Failed(text)) => Err(format!("Slack refused: {}", one_line(&text))),
                Err(missing) => Err(missing.why),
            }));
        }
        Ok(answers)
    }

    pub(crate) async fn read_one(
        &mut self,
        call: Call,
    ) -> Result<Result<String, String>, claude::Error> {
        let mut answers = self.read(&[call]).await?;
        Ok(answers.pop().unwrap_or_else(|| Err("no answer".to_owned())))
    }

    fn view<'v>(&'v self, origin: Origin<'v>, known: Option<&'v str>) -> View<'v> {
        View {
            me: &self.session.me,
            workspace: self.workspace.as_deref().or(known),
            origin,
        }
    }

    fn learn(&mut self, message: &Message) {
        if self.workspace.is_none() {
            self.workspace = workspace_of(message);
        }
    }

    /// The whole conversation of a message.
    async fn thread(
        &mut self,
        params: &RefParams,
        origin: Origin<'_>,
    ) -> Result<Outcome, claude::Error> {
        let Some((channel, ts)) = message_ref(params.r#ref.as_str()) else {
            return Ok(Err((
                ErrorCode::InvalidParams,
                "not a Slack message ref".into(),
            )));
        };
        let located = match self.locate(channel, ts).await? {
            Ok(located) => located,
            Err(failed) => return Ok(Err(failed)),
        };
        let label = located
            .messages
            .first()
            .and_then(|m| m.channel_label.clone());
        let mut place = self.place(channel, label.as_deref());
        if let Some(hit) = located.hit.as_ref().filter(|_| place.dm) {
            place.label = dm_label(hit, &self.session.me.id);
        }
        let known = self.session.workspace();
        let view = self.view(origin, known.as_deref());
        let mut found = Found::default();
        let mut done = HashSet::new();
        view.thread_events(&place, &located.messages, |_| true, &mut done, &mut found);
        if !located.complete {
            found.problems.push(format!(
                "thread {} has more than {THREAD_LIMIT} replies",
                located.root
            ));
        }
        Ok(Ok(found))
    }

    /// The whole thread of a message. Read by a reply's ts, Slack gives the reply alone, so
    /// the bridge also finds the message in the search, whose permalink names its root.
    pub(crate) async fn locate(
        &mut self,
        channel: &str,
        ts: &str,
    ) -> Result<Result<Located, (ErrorCode, String)>, claude::Error> {
        let mut answers = self
            .read(&[read_thread(channel, ts), find_message(channel, ts)])
            .await?
            .into_iter();
        let asked = answers.next().unwrap_or_else(|| Err("no answer".into()));
        let hit = answers
            .next()
            .and_then(|a| a.ok())
            .and_then(|text| messages::parse_search(&text).ok())
            .and_then(|page| {
                page.messages
                    .into_iter()
                    .find(|m| m.channel == channel && m.ts == ts)
            });
        if let Some(hit) = &hit {
            self.learn(hit);
        }
        let root = hit
            .as_ref()
            .and_then(|h| h.thread_ts.clone())
            .filter(|root| root != ts);
        let answer = match &root {
            Some(root) => self.read_one(read_thread(channel, root)).await?,
            None => asked,
        };
        let page = match answer.and_then(|text| messages::parse_thread(&text, channel, ts)) {
            Ok(page) => page,
            Err(why) => return Ok(Err(refused(&why))),
        };
        if hit.is_none() && page.messages.len() == 1 {
            let why = format!("can't tell the thread of {ts}: the search does not show it yet");
            return Ok(Err((ErrorCode::Unavailable, why)));
        }
        let root = root.unwrap_or_else(|| ts.to_owned());
        Ok(Ok(Located {
            root,
            complete: page.cursor.is_none(),
            messages: page.messages,
            hit,
        }))
    }

    /// Messages that match the query, as Slack's search finds them.
    async fn search(
        &mut self,
        params: &SearchParams,
        origin: Origin<'_>,
    ) -> Result<Outcome, claude::Error> {
        let scope = params.scope.as_ref().map(|s| s.as_str());
        let Some(base) = search_base(params.query.trim(), scope, &self.session.me.id) else {
            return Ok(Err((
                ErrorCode::InvalidParams,
                "not a scope of this bridge".into(),
            )));
        };
        let limit = params.limit.unwrap_or(DEFAULT_SEARCH).clamp(1, MAX_SEARCH);
        let mut hits: Vec<Message> = Vec::new();
        let mut seen_hits: HashSet<(String, String)> = HashSet::new();
        let mut problems = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_SEARCH_PAGES {
            let mut input = base.clone();
            input.insert("limit".into(), json!(limit.min(SEARCH_PAGE)));
            if let Some(cursor) = &cursor {
                input.insert("cursor".into(), json!(cursor));
            }
            let answer = self
                .read_one(Call::new(slack::SEARCH, Value::Object(input)))
                .await?;
            let page = match answer.and_then(|text| messages::parse_search(&text)) {
                Ok(page) => page,
                Err(why) if hits.is_empty() => return Ok(Err(refused(&why))),
                Err(why) => {
                    problems.push(format!("the next search page: {why}"));
                    break;
                }
            };
            for hit in page.messages {
                self.learn(&hit);
                if seen_hits.insert((hit.channel.clone(), hit.ts.clone())) {
                    hits.push(hit);
                }
            }
            cursor = page.cursor;
            if hits.len() >= limit as usize || cursor.is_none() {
                break;
            }
        }
        hits.truncate(limit as usize);

        let known = self.session.workspace();
        let me = self.session.me.clone();
        let check = View {
            me: &me,
            workspace: None,
            origin,
        };
        if scope == Some(MENTIONS) {
            // The search matches words, so a hit can lack the mention itself.
            hits.retain(|h| check.mentions_me(h));
        }
        let mut roots: Vec<(String, String)> = Vec::new();
        let mut seen_roots: HashSet<(String, String)> = HashSet::new();
        for hit in &hits {
            if let Some(root) = thread_to_read(&check, hit)
                && seen_roots.insert(root.clone())
            {
                roots.push(root);
            }
        }
        let calls: Vec<Call> = roots.iter().map(|(c, ts)| read_thread(c, ts)).collect();
        let answers = self.read(&calls).await?;
        let threads: Vec<Result<Vec<Message>, String>> = roots
            .iter()
            .zip(answers)
            .map(|((channel, root), answer)| {
                answer
                    .and_then(|text| messages::parse_thread(&text, channel, root))
                    .map(|page| page.messages)
            })
            .collect();

        let view = self.view(origin, known.as_deref());
        let mut found = Found {
            events: Vec::new(),
            problems,
        };
        for hit in &hits {
            let mut place = self.place(&hit.channel, hit.channel_label.as_deref());
            if place.dm {
                place.label = dm_label(hit, &me.id);
            }
            let Some(root) = thread_to_read(&check, hit) else {
                let kind = if place.dm {
                    events::DM
                } else {
                    view.channel_kind(hit, false)
                };
                let around = Around {
                    kind,
                    root: (!hit.is_reply()).then_some(hit),
                    context: &[],
                };
                view.event(&place, hit, around, &mut found);
                continue;
            };
            let at = roots.iter().position(|r| *r == root);
            match at.and_then(|i| threads.get(i)) {
                Some(Ok(thread)) if thread.iter().any(|m| m.ts == hit.ts) => {
                    let mut done = HashSet::new();
                    let keep = |m: &Message| m.ts == hit.ts;
                    view.thread_events(&place, thread, keep, &mut done, &mut found);
                }
                Some(Err(why)) => found.problems.push(format!("thread {}: {why}", root.1)),
                _ => found
                    .problems
                    .push(format!("thread {} does not hold {}", root.1, hit.ts)),
            }
        }
        Ok(Ok(found))
    }

    /// The label a scan gives the channel: its configured name if it is watched.
    fn place(&self, channel: &str, label: Option<&str>) -> Place {
        let watched = self.session.channels.iter().find(|c| c.id == channel);
        match watched {
            Some(c) => Place {
                channel: channel.to_owned(),
                label: format!("#{}", c.name),
                dm: false,
            },
            None => Place::named(channel, label),
        }
    }
}

/// The thread to read for a hit: a channel reply that does not mention the user. Its kind
/// depends on whether the user took part in the thread.
fn thread_to_read(view: &View<'_>, hit: &Message) -> Option<(String, String)> {
    if is_dm(&hit.channel, hit.channel_label.as_deref()) || view.mentions_me(hit) {
        return None;
    }
    let root = hit.thread_ts.as_ref().filter(|_| hit.is_reply())?;
    Some((hit.channel.clone(), root.clone()))
}

pub(crate) fn read_thread(channel: &str, ts: &str) -> Call {
    Call::new(
        slack::READ_THREAD,
        json!({"channel_id": channel, "message_ts": ts, "limit": THREAD_LIMIT}),
    )
}

/// A search for the one second of the message, in its channel or DM.
fn find_message(channel: &str, ts: &str) -> Call {
    let second: u64 = ts
        .split('.')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default();
    let mut input = json!({
        "after": second.saturating_sub(1).to_string(),
        "before": (second + 1).to_string(),
        "sort": "timestamp",
        "include_context": false,
        "include_bots": true,
        "limit": SEARCH_PAGE,
        "natural_language_query": "",
    });
    if let Some(map) = input.as_object_mut() {
        if channel.starts_with('D') {
            map.insert("channel_types".into(), json!("im,mpim"));
        } else {
            map.insert("filters".into(), json!(format!("in:<#{channel}>")));
        }
    }
    Call::new(slack::SEARCH, input)
}

/// The search input for a query in Slack's own syntax, narrowed to a scope.
fn search_base(query: &str, scope: Option<&str>, me: &str) -> Option<Map<String, Value>> {
    let (mut keywords, mut filters) = split_query(query);
    let mut input = Map::new();
    match scope {
        None => {}
        Some(DMS) => {
            input.insert("channel_types".into(), json!("im,mpim"));
        }
        Some(MENTIONS) => {
            keywords.push(format!("<@{me}>"));
            input.insert(
                "channel_types".into(),
                json!("public_channel,private_channel"),
            );
        }
        Some(other) => {
            let id = other
                .strip_prefix(CHANNEL_PREFIX)
                .filter(|id| is_channel_id(id))?;
            filters.push(format!("in:<#{id}>"));
        }
    }
    if !keywords.is_empty() {
        input.insert("keywords".into(), json!(keywords));
    }
    if !filters.is_empty() {
        input.insert("filters".into(), json!(filters.join(" ")));
    }
    input.insert("include_context".into(), json!(false));
    input.insert("include_bots".into(), json!(true));
    input.insert("natural_language_query".into(), json!(""));
    Some(input)
}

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

pub(crate) fn refused(why: &str) -> (ErrorCode, String) {
    let code = if why.contains("not_found") {
        ErrorCode::NotFound
    } else {
        ErrorCode::UpstreamError
    };
    (code, why.to_owned())
}

fn short(text: &str) -> String {
    events::cut(text, MAX_MESSAGE_CHARS).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_refs_name_a_channel_and_a_ts() {
        assert_eq!(
            message_ref("slack:msg:C0PAY00001:1797328800.000100"),
            Some(("C0PAY00001", "1797328800.000100"))
        );
        assert_eq!(
            message_ref("slack:msg:D0DANA0001:1797328800.000100"),
            Some(("D0DANA0001", "1797328800.000100"))
        );
        for bad in [
            "slack:msg:C0PAY00001:1797328800",
            "slack:msg:c0pay00001:1797328800.000100",
            "slack:msg:U0DANA0001:1797328800.000100",
            "slack:channel:C0PAY00001",
            "slack:msg:C0PAY00001",
            "gitlab:mr:pay/api!1",
        ] {
            assert_eq!(message_ref(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_query_splits_into_keywords_and_filters() {
        let (keywords, filters) = split_query(
            r#"deploy "release train"  from:<@U0SAM00001> In:#pay -flaky after:2026-12-01"#,
        );
        assert_eq!(keywords, ["deploy", "\"release train\"", "-flaky"]);
        assert_eq!(
            filters,
            ["from:<@U0SAM00001>", "In:#pay", "after:2026-12-01"]
        );
    }

    #[test]
    fn a_scope_narrows_the_search() {
        let me = "U07ZZZ0WARD";
        let all = search_base("deploy", None, me).unwrap();
        assert_eq!(all["keywords"], json!(["deploy"]));
        assert_eq!(all.get("channel_types"), None);
        let dms = search_base("deploy", Some(DMS), me).unwrap();
        assert_eq!(dms["channel_types"], "im,mpim");
        let mentions = search_base("deploy", Some(MENTIONS), me).unwrap();
        assert_eq!(mentions["keywords"], json!(["deploy", "<@U07ZZZ0WARD>"]));
        let channel = search_base("is:thread", Some("channel:C0PAY00001"), me).unwrap();
        assert_eq!(channel["filters"], "is:thread in:<#C0PAY00001>");
        assert_eq!(channel.get("keywords"), None);
        assert_eq!(search_base("deploy", Some("channel:nope"), me), None);
    }

    #[test]
    fn find_message_uses_channel_types_for_dms_and_filters_for_channels() {
        let dm = find_message("D01234567", "1797328750.000300");
        assert_eq!(dm.tool, slack::SEARCH);
        assert_eq!(dm.input["channel_types"], "im,mpim");
        assert_eq!(dm.input.get("filters"), None);
        assert_eq!(dm.input["after"], "1797328749");
        assert_eq!(dm.input["before"], "1797328751");

        let public = find_message("C0PAY00001", "1797328750.000300");
        assert_eq!(public.input["filters"], "in:<#C0PAY00001>");
        assert_eq!(public.input.get("channel_types"), None);

        let private = find_message("G0PRIV0001", "1797328750.000300");
        assert_eq!(private.input["filters"], "in:<#G0PRIV0001>");
        assert_eq!(private.input.get("channel_types"), None);
    }
}
