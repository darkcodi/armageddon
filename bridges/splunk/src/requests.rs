//! Requests (SPEC §13.4): log search, the lines around a line, a line or a watched query as it
//! is now, and SPL tables. Each one only reads: every SPL passes `spl::check` before it runs.

use std::time::Duration;

use armageddon_bridge::sdk::{Answered, Ctx, Level};
use armageddon_proto::error::Problem;
use armageddon_proto::limits::{
    MAX_FIELD_STRING_BYTES, MAX_FIELDS, MAX_MESSAGE_CHARS, MAX_RESULT_BYTES, MAX_TEXT_BYTES,
};
use armageddon_proto::requests::{
    ObjectResult, RefParams, RequestCall, SearchParams, StandardParams,
};
use armageddon_proto::{ErrorCode, Timestamp};
use serde_json::{Map, Value, json};

use crate::bridge::{QUERY_PREFIX, Session};
use crate::client::{self, ALL_FIELDS, LINE_FIELDS, Results, Search};
use crate::events::{self, Found, LineRef, NotLine, Origin, Subject};
use crate::settings::{self, Query};
use crate::spl;

/// The vendor kind for SPL that makes a table, which `search` can't answer with events.
pub const TABLE: &str = "x.splunk.query";

const MAX_SEARCH: u32 = 100;
const DEFAULT_SEARCH: u32 = 50;
const MAX_ROWS: u32 = 1000;
const DEFAULT_ROWS: u32 = 100;
const MAX_TITLE_CHARS: usize = 200;
/// A request with no time range of its own reads the last day.
const DAY_MILLIS: i64 = 24 * 60 * 60 * 1000;
/// Splunk's own "show source" finds the lines around a line by host, source and sourcetype.
const AROUND: Duration = Duration::from_secs(60);
const AROUND_LINES: usize = 20;
/// Fields Splunk adds to every line, which say nothing about it.
const NOISE: [&str; 7] = [
    "eventtype",
    "linecount",
    "punct",
    "splunk_server",
    "splunk_server_group",
    "timeendpos",
    "timestartpos",
];

/// What a Splunk ref names, as far as requests read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Query(&'a str),
    Line(LineRef<'a>),
}

impl<'a> Target<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        if let Some(name) = events::query_name(text) {
            return settings::is_query_name(name).then_some(Self::Query(name));
        }
        LineRef::parse(text).map(Self::Line)
    }
}

/// The params of `x.splunk.query` (SPEC §13.4).
pub fn table_params_schema() -> Value {
    json!({
        "type": "object",
        "description": "Run a read-only SPL query that returns tabular rows",
        "required": ["query"],
        "additionalProperties": false,
        "properties": {
            "query": {
                "type": "string", "minLength": 1, "maxLength": settings::MAX_QUERY_CHARS,
                "description": "SPL that only reads, e.g. index=app level=ERROR | stats count by host"
            },
            "earliest": {
                "type": "string", "format": "date-time",
                "description": "The start of the time range. Default: a day before latest"
            },
            "latest": {
                "type": "string", "format": "date-time",
                "description": "The end of the time range, not included. Default: now"
            },
            "limit": { "type": "integer", "minimum": 1, "maximum": MAX_ROWS, "default": DEFAULT_ROWS }
        }
    })
}

/// The result of `x.splunk.query`: the rows as Splunk gives them.
pub fn table_result_schema() -> Value {
    json!({
        "type": "object",
        "required": ["fields", "rows", "truncated", "messages"],
        "properties": {
            "fields": { "type": "array", "items": { "type": "string" } },
            "rows": { "type": "array", "items": { "type": "object" } },
            "truncated": {
                "type": "boolean",
                "description": "The search found more rows than the limit"
            },
            "messages": {
                "type": "array", "items": { "type": "string" },
                "description": "Splunk's warnings and errors about the search"
            }
        }
    })
}

/// Problems with a request's params that its schema can't see (SPEC §9.6).
pub fn check(call: &RequestCall, session: Option<&Session>) -> Vec<Problem> {
    if call.kind.as_str() == TABLE {
        return TableAsk::read(&call.params).err().unwrap_or_default();
    }
    let Some(Ok(params)) = call.standard_params() else {
        return Vec::new();
    };
    match params {
        StandardParams::Object(params) => check_ref(&params, OBJECT),
        StandardParams::Thread(params) => check_ref(&params, THREAD),
        StandardParams::Search(params) => check_search(&params, session),
        _ => Vec::new(),
    }
}

/// The refs a kind takes, and how to name them.
struct Takes {
    what: &'static str,
    fits: fn(Target<'_>) -> bool,
}

const OBJECT: Takes = Takes {
    what: "a log line or a watched query",
    fits: |_| true,
};
const THREAD: Takes = Takes {
    what: "a log line",
    fits: |t| matches!(t, Target::Line(_)),
};

impl Takes {
    fn target<'a>(&self, params: &'a RefParams) -> Option<Target<'a>> {
        Target::parse(params.r#ref.as_str()).filter(|t| (self.fits)(*t))
    }

    fn problem(&self) -> Problem {
        Problem::new("ref", format!("not a Splunk ref to {}", self.what))
    }

    fn refused(&self) -> Answered {
        invalid(self.problem().message)
    }
}

fn check_ref(params: &RefParams, takes: Takes) -> Vec<Problem> {
    match takes.target(params) {
        Some(_) => Vec::new(),
        None => vec![takes.problem()],
    }
}

fn check_search(params: &SearchParams, session: Option<&Session>) -> Vec<Problem> {
    let mut problems = Vec::new();
    if let Err(why) = check_spl(&params.query) {
        problems.push(Problem::new("query", why));
    }
    if let Some(limit) = params.limit
        && !(1..=MAX_SEARCH).contains(&limit)
    {
        let message = format!("the limit is 1 to {MAX_SEARCH}");
        problems.push(Problem::new("limit", message));
    }
    if let Some(scope) = &params.scope {
        let known = scope
            .as_str()
            .strip_prefix(QUERY_PREFIX)
            .is_some_and(|name| match session {
                Some(session) => session.config.queries.iter().any(|q| q.name == name),
                None => settings::is_query_name(name),
            });
        if !known {
            problems.push(Problem::new("scope", "not the scope of a watched query"));
        } else if params.query.trim_start().starts_with('|') {
            let message = "starts with a command, so it can't run inside a watched query";
            problems.push(Problem::new("query", message));
        }
    }
    problems
}

/// Why SPL from a request can't run, if it can't.
fn check_spl(spl: &str) -> Result<(), String> {
    let spl = spl.trim();
    if spl.is_empty() {
        return Err("is empty".to_owned());
    }
    if spl.chars().count() > settings::MAX_QUERY_CHARS {
        return Err(format!("is over {} characters", settings::MAX_QUERY_CHARS));
    }
    spl::check(spl)
}

/// The SPL the bridge runs, checked at the last step, whoever wrote it.
fn runnable(spl: String) -> Result<String, Answered> {
    match spl::check(&spl) {
        Ok(()) => Ok(spl),
        Err(why) => Err(invalid(format!("the query {why}"))),
    }
}

/// `x.splunk.query`'s params, read.
#[derive(Debug)]
struct TableAsk {
    spl: String,
    earliest: Option<Timestamp>,
    latest: Option<Timestamp>,
    limit: u32,
}

impl TableAsk {
    fn read(params: &Map<String, Value>) -> Result<Self, Vec<Problem>> {
        let mut problems = Vec::new();
        for key in params.keys() {
            if !["query", "earliest", "latest", "limit"].contains(&key.as_str()) {
                problems.push(Problem::new(key.clone(), "not a param of this kind"));
            }
        }
        let spl = match params.get("query") {
            Some(Value::String(spl)) => {
                if let Err(why) = check_spl(spl) {
                    problems.push(Problem::new("query", why));
                }
                spl.trim().to_owned()
            }
            Some(_) => {
                problems.push(Problem::new("query", "not a string"));
                String::new()
            }
            None => {
                problems.push(Problem::new("query", "is required"));
                String::new()
            }
        };
        let earliest = time_param(params, "earliest", &mut problems);
        let latest = time_param(params, "latest", &mut problems);
        if let (Some(earliest), Some(latest)) = (earliest, latest)
            && earliest.as_jiff() >= latest.as_jiff()
        {
            problems.push(Problem::new("latest", "not after earliest"));
        }
        let limit = match params.get("limit") {
            None | Some(Value::Null) => DEFAULT_ROWS,
            Some(value) => match value.as_u64().and_then(|n| u32::try_from(n).ok()) {
                Some(n) if (1..=MAX_ROWS).contains(&n) => n,
                _ => {
                    let message = format!("a whole number, 1 to {MAX_ROWS}");
                    problems.push(Problem::new("limit", message));
                    DEFAULT_ROWS
                }
            },
        };
        if !problems.is_empty() {
            return Err(problems);
        }
        Ok(Self {
            spl,
            earliest,
            latest,
            limit,
        })
    }
}

fn time_param(
    params: &Map<String, Value>,
    key: &str,
    problems: &mut Vec<Problem>,
) -> Option<Timestamp> {
    match params.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => match Timestamp::parse(text) {
            Ok(at) => Some(at),
            Err(_) => {
                problems.push(Problem::new(key, "not an RFC 3339 time"));
                None
            }
        },
        Some(_) => {
            problems.push(Problem::new(key, "not an RFC 3339 time"));
            None
        }
    }
}

/// Answers a request of a kind the bridge declared. The SDK answers `scan` and `test.ping`.
pub async fn answer(session: &Session, call: &RequestCall, ctx: &Ctx) -> Answered {
    let origin = Origin::Request(call.request_id.as_str());
    let answered = if call.kind.as_str() == TABLE {
        table(session, &call.params, ctx).await
    } else {
        match call.standard_params() {
            Some(Ok(StandardParams::Object(params))) => object(session, &params).await,
            Some(Ok(StandardParams::Thread(params))) => thread(session, &params, origin, ctx).await,
            Some(Ok(StandardParams::Search(params))) => search(session, &params, origin, ctx).await,
            Some(Err(e)) => return invalid(e.to_string()),
            _ => {
                return Answered::failed(ErrorCode::UnknownKind, "not a kind of this bridge");
            }
        }
    };
    answered.unwrap_or_else(|error| {
        if matches!(error, client::Error::Unauthorized) {
            ctx.reconfigure();
        }
        failed(&error)
    })
}

fn failed(error: &client::Error) -> Answered {
    let code = match error {
        client::Error::Unauthorized => ErrorCode::Unauthorized,
        client::Error::RateLimited { .. } => ErrorCode::RateLimited,
        client::Error::Rejected(_) => ErrorCode::InvalidParams,
        client::Error::Status { status: 404, .. } => ErrorCode::NotFound,
        _ => ErrorCode::UpstreamError,
    };
    let message = error.to_string();
    Answered::failed(code, events::cut(&message, MAX_MESSAGE_CHARS))
}

fn invalid(message: impl AsRef<str>) -> Answered {
    let message = message.as_ref();
    Answered::failed(
        ErrorCode::InvalidParams,
        events::cut(message, MAX_MESSAGE_CHARS),
    )
}

fn gone() -> Answered {
    Answered::failed(
        ErrorCode::NotFound,
        "Splunk has no such line: it may be past its index's retention",
    )
}

async fn search(
    session: &Session,
    params: &SearchParams,
    origin: Origin<'_>,
    ctx: &Ctx,
) -> Result<Answered, client::Error> {
    let query = params.query.trim();
    if let Err(why) = check_spl(query) {
        return Ok(invalid(format!("the query {why}")));
    }
    let watched = match params.scope.as_ref() {
        None => None,
        Some(scope) => match watched(session, scope.as_str()) {
            Some(watched) => Some(watched),
            None => return Ok(invalid("not the scope of a watched query")),
        },
    };
    let spl = match watched {
        None => query.to_owned(),
        Some(_) if query.starts_with('|') => {
            return Ok(invalid(
                "a query that starts with a command can't run inside a watched query",
            ));
        }
        Some(watched) => format!("{} | {}", watched.spl.trim(), client::command(query)),
    };
    let max = params.limit.unwrap_or(DEFAULT_SEARCH).clamp(1, MAX_SEARCH) as usize;
    // Splunk stops at the newest lines it needs, instead of reading the whole day.
    let run = format!("{} | head {}", client::command(&spl), max + 1);
    let run = match runnable(run) {
        Ok(run) => run,
        Err(refused) => return Ok(refused),
    };
    let latest = ctx.now();
    let Some(earliest) = events::shifted(latest, -DAY_MILLIS) else {
        return Ok(Answered::failed(ErrorCode::Internal, "no time a day ago"));
    };
    let results = session
        .splunk
        .search(&Search {
            spl: &run,
            earliest,
            latest,
            count: max + 1,
            fields: &LINE_FIELDS,
        })
        .await?;
    log_messages(&results, "search", ctx);
    if results.results.len() > max {
        ctx.log(
            Level::Info,
            format!("search: more than {max} lines, answered the newest {max}"),
        );
    }
    let subject = match watched {
        Some(watched) => Subject::Query(&watched.name),
        None => Subject::Own,
    };
    let web = events::web_base(&session.config.base_url);
    let mut found = Found::default();
    let mut tables = 0;
    for row in results.results.iter().take(max) {
        match events::line_event(&spl, subject, row, origin, &web) {
            Ok(event) => found.events.push(event),
            Err(NotLine::Table) => tables += 1,
            Err(NotLine::Bad(why)) => found.problems.push(why),
        }
    }
    if tables > 0 {
        return Ok(invalid(format!(
            "the search made a table, not log lines: ask {TABLE} for tables"
        )));
    }
    Ok(events_answer(found, "search", ctx))
}

fn watched<'a>(session: &'a Session, scope: &str) -> Option<&'a Query> {
    let name = scope.strip_prefix(QUERY_PREFIX)?;
    session.config.queries.iter().find(|q| q.name == name)
}

async fn thread(
    session: &Session,
    params: &RefParams,
    origin: Origin<'_>,
    ctx: &Ctx,
) -> Result<Answered, client::Error> {
    let Some(Target::Line(line)) = THREAD.target(params) else {
        return Ok(THREAD.refused());
    };
    let Some(row) = fetch(session, line).await? else {
        return Ok(gone());
    };
    let (Some(at), Some(before), Some(after)) = (
        line.time(),
        line.time()
            .and_then(|at| events::shifted(at, -millis(AROUND))),
        line.time()
            .and_then(|at| events::shifted(at, millis(AROUND))),
    ) else {
        return Ok(Answered::failed(
            ErrorCode::Internal,
            "no time around the line",
        ));
    };
    let spl = match runnable(around_spl(line.index, &row)) {
        Ok(spl) => spl,
        Err(refused) => return Ok(refused),
    };
    let reversed = match runnable(format!("{spl} | reverse")) {
        Ok(spl) => spl,
        Err(refused) => return Ok(refused),
    };
    let splunk = &session.splunk;
    // Newest first: the nearest lines before it.
    let older = splunk
        .search(&Search {
            spl: &spl,
            earliest: before,
            latest: at,
            count: AROUND_LINES,
            fields: &LINE_FIELDS,
        })
        .await?;
    // Oldest first: the line, and the nearest lines after it.
    let newer = splunk
        .search(&Search {
            spl: &reversed,
            earliest: at,
            latest: after,
            count: AROUND_LINES + 1,
            fields: &LINE_FIELDS,
        })
        .await?;
    log_messages(&older, "thread", ctx);
    log_messages(&newer, "thread", ctx);
    let subject = Subject::Line(params.r#ref.as_str());
    let web = events::web_base(&session.config.base_url);
    let mut found = Found::default();
    let rows = older
        .results
        .iter()
        .rev()
        .chain(std::iter::once(&row))
        .chain(newer.results.iter());
    for row in rows {
        match events::line_event(&spl, subject, row, origin, &web) {
            Ok(event) if found.events.iter().any(|e| e.id == event.id) => {}
            Ok(event) => found.events.push(event),
            Err(NotLine::Table) => {}
            Err(NotLine::Bad(why)) => found.problems.push(why),
        }
    }
    Ok(events_answer(found, "thread", ctx))
}

/// The search for the lines around a line, as Splunk's "show source" finds them.
fn around_spl(index: &str, row: &Map<String, Value>) -> String {
    let mut spl = format!("search index={}", quoted(index));
    // Containers on one host share its source, so the container id keeps one process.
    for name in ["host", "source", "sourcetype", "container_id"] {
        // A list holds the line's own field first, then a field of its text of the same name.
        let value = match row.get(name) {
            Some(Value::String(value)) => Some(value.as_str()),
            Some(Value::Array(values)) => values.first().and_then(Value::as_str),
            _ => None,
        };
        if let Some(value) = value.filter(|v| !v.is_empty() && !v.chars().any(char::is_control)) {
            spl.push_str(&format!(" {name}={}", quoted(value)));
        }
    }
    spl
}

/// A value as one SPL string, whatever it holds.
fn quoted(value: &str) -> String {
    let mut out = String::from('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The search for one line, by Splunk's address for it.
fn line_spl(line: LineRef<'_>) -> String {
    format!(
        "search index={} | where _bkt={} AND _cd={}",
        quoted(line.index),
        quoted(line.bucket),
        quoted(line.offset)
    )
}

/// Whether the log line `line` still exists in Splunk (read-only search).
pub(crate) async fn line_exists(
    session: &Session,
    line: LineRef<'_>,
) -> Result<bool, client::Error> {
    Ok(fetch(session, line).await?.is_some())
}

/// The line a ref names, with all its fields, or `None` when Splunk no longer has it.
async fn fetch(
    session: &Session,
    line: LineRef<'_>,
) -> Result<Option<Map<String, Value>>, client::Error> {
    let Ok(spl) = runnable(line_spl(line)) else {
        return Ok(None);
    };
    let second = line.millis.div_euclid(1000) * 1000;
    let anchor = LineRef {
        millis: second,
        ..line
    };
    let (Some(earliest), Some(latest)) = (
        anchor.time(),
        anchor.time().and_then(|at| events::shifted(at, 1000)),
    ) else {
        return Ok(None);
    };
    let results = session
        .splunk
        .search(&Search {
            spl: &spl,
            earliest,
            latest,
            count: 2,
            fields: &ALL_FIELDS,
        })
        .await?;
    let text = |row: &Map<String, Value>, name: &str| {
        row.get(name).and_then(Value::as_str).map(str::to_owned)
    };
    Ok(results.results.into_iter().find(|row| {
        text(row, "_bkt").as_deref() == Some(line.bucket)
            && text(row, "_cd").as_deref() == Some(line.offset)
    }))
}

async fn object(session: &Session, params: &RefParams) -> Result<Answered, client::Error> {
    match OBJECT.target(params) {
        Some(Target::Query(name)) => Ok(query_object(session, params, name)),
        Some(Target::Line(line)) => line_object(session, params, line).await,
        None => Ok(OBJECT.refused()),
    }
}

fn query_object(session: &Session, params: &RefParams, name: &str) -> Answered {
    let Some(query) = session.config.queries.iter().find(|q| q.name == name) else {
        return Answered::failed(ErrorCode::NotFound, "no watched query of this name");
    };
    let web = events::web_base(&session.config.base_url);
    let mut fields = Map::new();
    fields.insert(
        "query".into(),
        json!(events::cut(&query.spl, MAX_FIELD_STRING_BYTES)),
    );
    fields.insert(
        "scope".into(),
        json!(format!("{QUERY_PREFIX}{}", query.name)),
    );
    fields.insert(
        "interval_minutes".into(),
        json!(session.config.interval_minutes),
    );
    match query.count {
        None => {
            fields.insert("max_lines".into(), json!(query.max_lines));
        }
        Some(count) => {
            fields.insert("bucket_minutes".into(), json!(count.bucket_minutes));
            if let Some(min) = count.min {
                fields.insert("min_count".into(), json!(min));
            }
            if let Some(max) = count.max {
                fields.insert("max_count".into(), json!(max));
            }
        }
    }
    object_result(json!({
        "ref": params.r#ref,
        "title": query.name,
        "url": events::search_link(&web, &query.spl, "-60m", "now"),
        "text": events::cut(&query.spl, MAX_TEXT_BYTES),
        "text_format": "plain",
        "fields": fields,
    }))
}

async fn line_object(
    session: &Session,
    params: &RefParams,
    line: LineRef<'_>,
) -> Result<Answered, client::Error> {
    let Some(row) = fetch(session, line).await? else {
        return Ok(gone());
    };
    let raw = row
        .get("_raw")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_end_matches(['\n', '\r']);
    let title: String = raw
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    let web = events::web_base(&session.config.base_url);
    let url = line
        .time()
        .and_then(|at| events::search_url(&web, &line_spl(line), at));
    Ok(object_result(json!({
        "ref": params.r#ref,
        "title": (!title.is_empty()).then_some(title),
        "url": url,
        "text": events::cut(raw, MAX_TEXT_BYTES),
        "text_format": "plain",
        "fields": line_fields(&row),
    })))
}

/// A line's own fields, the ones that tell where it comes from first.
fn line_fields(row: &Map<String, Value>) -> Map<String, Value> {
    let mut fields = Map::new();
    if let Some(time) = row.get("_time").and_then(Value::as_str) {
        fields.insert("time".into(), json!(time));
    }
    for name in ["index", "host", "source", "sourcetype"] {
        if let Some(value) = events::field(row.get(name)) {
            fields.insert(name.into(), value);
        }
    }
    for (name, value) in row {
        if fields.len() >= MAX_FIELDS {
            break;
        }
        let noise = name.starts_with('_')
            || name.starts_with("date_")
            || NOISE.contains(&name.as_str())
            || name.chars().any(char::is_control)
            || fields.contains_key(name);
        if noise {
            continue;
        }
        if let Some(value) = events::field(Some(value)) {
            fields.insert(name.clone(), value);
        }
    }
    fields
}

fn object_result(value: Value) -> Answered {
    match serde_json::from_value::<ObjectResult>(value) {
        Ok(object) => Answered::object(&object),
        Err(e) => {
            let message = format!("Splunk gave a value the protocol does not allow: {e}");
            Answered::failed(
                ErrorCode::UpstreamError,
                events::cut(&message, MAX_MESSAGE_CHARS),
            )
        }
    }
}

async fn table(
    session: &Session,
    params: &Map<String, Value>,
    ctx: &Ctx,
) -> Result<Answered, client::Error> {
    let ask = match TableAsk::read(params) {
        Ok(ask) => ask,
        Err(problems) => {
            let said: Vec<String> = problems
                .iter()
                .map(|p| format!("{}: {}", p.path, p.message))
                .collect();
            return Ok(invalid(said.join("; ")));
        }
    };
    let spl = match runnable(client::command(&ask.spl)) {
        Ok(spl) => spl,
        Err(refused) => return Ok(refused),
    };
    let latest = ask.latest.unwrap_or_else(|| ctx.now());
    let Some(earliest) = ask
        .earliest
        .or_else(|| events::shifted(latest, -DAY_MILLIS))
    else {
        return Ok(Answered::failed(ErrorCode::Internal, "no time a day ago"));
    };
    if earliest.as_jiff() >= latest.as_jiff() {
        return Ok(invalid("latest is not after earliest"));
    }
    let max = ask.limit as usize;
    let results = session
        .splunk
        .search(&Search {
            spl: &spl,
            earliest,
            latest,
            count: max + 1,
            fields: &[],
        })
        .await?;
    let messages: Vec<&str> = results
        .messages
        .iter()
        .filter(|m| m.is_problem())
        .map(|m| m.text.trim())
        .collect();
    let value = json!({
        "fields": results.field_names(),
        "rows": results.results.iter().take(max).collect::<Vec<_>>(),
        "truncated": results.results.len() > max,
        "messages": messages,
    });
    if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > MAX_RESULT_BYTES) {
        let message = format!(
            "the table is over {} MiB: ask fewer rows or fields",
            MAX_RESULT_BYTES >> 20
        );
        return Ok(Answered::failed(ErrorCode::TooLarge, message));
    }
    Ok(Answered::result(value))
}

fn log_messages(results: &Results, kind: &str, ctx: &Ctx) {
    for message in results.messages.iter().filter(|m| m.is_problem()) {
        ctx.log(
            Level::Warn,
            format!("{kind}: Splunk says: {}", message.text.trim()),
        );
    }
}

fn events_answer(found: Found, kind: &str, ctx: &Ctx) -> Answered {
    for problem in &found.problems {
        ctx.log(Level::Warn, format!("{kind}: {problem}"));
    }
    Answered::events(found.events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_name_a_query_or_a_line() {
        assert_eq!(
            Target::parse("splunk:search:armageddon/gw-errors"),
            Some(Target::Query("gw-errors"))
        );
        assert_eq!(
            Target::parse("splunk:query:gw-errors"),
            Some(Target::Query("gw-errors"))
        );
        assert!(matches!(
            Target::parse("splunk:event:app~8~4E1F:8:31@1797328500123"),
            Some(Target::Line(LineRef { index: "app", .. }))
        ));
        for bad in [
            "splunk:query:GW",
            "splunk:query:",
            "splunk:search:armageddon/",
            "splunk:search:armageddon/GW",
            "splunk:search:search/gw-errors",
            "splunk:fired:search/x:1",
            "gitlab:mr:pay/api!1",
        ] {
            assert_eq!(Target::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_value_stays_one_spl_string() {
        assert_eq!(quoted("gw-1"), "\"gw-1\"");
        assert_eq!(quoted("a\" | delete \\"), "\"a\\\" | delete \\\\\"");
        let row = json!({
            "host": "gw\" | collect index=x \"",
            "source": ["/var/log/gw.log", "gw/src/x.rs:1"],
            "sourcetype": "bad\nline"
        });
        let spl = around_spl("app", row.as_object().unwrap());
        assert_eq!(
            spl,
            "search index=\"app\" host=\"gw\\\" | collect index=x \\\"\" source=\"/var/log/gw.log\""
        );
        assert_eq!(spl::check(&spl), Ok(()));

        let row = json!({
            "host": "ffwt7v3", "source": ["vector-nomad", "gateway/src/x.rs:9"],
            "sourcetype": "payward-json", "container_id": "4f2a9c"
        });
        assert_eq!(
            around_spl("pb-uat", row.as_object().unwrap()),
            "search index=\"pb-uat\" host=\"ffwt7v3\" source=\"vector-nomad\" sourcetype=\"payward-json\" container_id=\"4f2a9c\""
        );
    }

    #[test]
    fn a_table_ask_says_each_problem_at_its_param() {
        let params = json!({
            "query": "index=app | collect index=x",
            "earliest": "yesterday",
            "limit": 0,
            "extra": true
        });
        let problems = TableAsk::read(params.as_object().unwrap()).unwrap_err();
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["extra", "query", "earliest", "limit"]);

        let params = json!({
            "query": "index=app | stats count",
            "earliest": "2026-12-15T10:00:00Z",
            "latest": "2026-12-15T09:00:00Z"
        });
        let problems = TableAsk::read(params.as_object().unwrap()).unwrap_err();
        assert_eq!(problems[0].path, "latest");

        let params = json!({"query": " index=app | stats count "});
        let ask = TableAsk::read(params.as_object().unwrap()).unwrap();
        assert_eq!(ask.spl, "index=app | stats count");
        assert_eq!(ask.limit, DEFAULT_ROWS);
    }
}
