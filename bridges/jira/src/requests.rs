//! Requests (SPEC §13.4): an issue as it is now, an issue's whole history, and issue search.
//! Each one only reads.

use armageddon_bridge::sdk::{Answered, Ctx, Level};
use armageddon_proto::ErrorCode;
use armageddon_proto::error::Problem;
use armageddon_proto::limits::{MAX_MESSAGE_CHARS, MAX_TEXT_BYTES};
use armageddon_proto::requests::{
    ObjectResult, RefParams, RequestCall, SearchParams, StandardParams,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::bridge::{ASSIGNED, PROJECT_PREFIX, Session, WATCHING};
use crate::client;
use crate::events::{self, Found, IssueView, Origin};
use crate::model;
use crate::scan::{self, FIELDS};

const MAX_QUERY_CHARS: usize = 200;
const MAX_SEARCH: u32 = 100;
const DEFAULT_SEARCH: u32 = 50;

/// What a Jira ref names, as far as requests read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Issue {
        key: &'a str,
    },
    /// A comment on an issue. Its conversation is the issue's.
    Comment {
        key: &'a str,
        id: u64,
    },
}

impl<'a> Target<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        let (kind, rest) = text.strip_prefix("jira:")?.split_once(':')?;
        let target = match kind {
            "issue" => Self::Issue { key: rest },
            "comment" => {
                let (key, id) = rest.split_once(':')?;
                Self::Comment {
                    key,
                    id: number(id)?,
                }
            }
            _ => return None,
        };
        model::is_issue_key(target.key()).then_some(target)
    }

    pub fn key(self) -> &'a str {
        match self {
            Self::Issue { key } | Self::Comment { key, .. } => key,
        }
    }
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The words of a search, for a JQL text clause: anything else could change the query.
pub fn search_words(query: &str) -> String {
    let kept: String = query
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '_' | '.' | ',' | '\'' | '@' | '#') {
                c
            } else {
                ' '
            }
        })
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Problems with a request's params that its schema can't see (SPEC §9.6).
pub fn check(call: &RequestCall, session: Option<&Session>) -> Vec<Problem> {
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
    what: "an issue",
    fits: |t| matches!(t, Target::Issue { .. }),
};
const THREAD: Takes = Takes {
    what: "an issue or a comment",
    fits: |_| true,
};

impl Takes {
    fn target<'a>(&self, params: &'a RefParams) -> Option<Target<'a>> {
        Target::parse(params.r#ref.as_str()).filter(|t| (self.fits)(*t))
    }

    fn problem(&self) -> Problem {
        Problem::new("ref", format!("not a Jira ref to {}", self.what))
    }

    fn refused(&self) -> Answered {
        let problem = self.problem();
        Answered::failed(ErrorCode::InvalidParams, problem.message)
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
    let query = params.query.trim();
    if query.chars().count() > MAX_QUERY_CHARS {
        let message = format!("the query is over {MAX_QUERY_CHARS} characters");
        problems.push(Problem::new("query", message));
    } else if search_words(query).is_empty() {
        problems.push(Problem::new(
            "query",
            "the query has no words to search for",
        ));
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
    match (scope, session) {
        (ASSIGNED | WATCHING, _) => true,
        (other, Some(session)) => other
            .strip_prefix(PROJECT_PREFIX)
            .is_some_and(|key| session.config.projects.iter().any(|p| p == key)),
        (other, None) => scan::scope_jql(other).is_some(),
    }
}

/// Answers a request of a kind the bridge declared. The SDK answers `scan` and `test.ping`.
pub async fn answer(session: &Session, call: &RequestCall, ctx: &Ctx) -> Answered {
    let params = match call.standard_params() {
        Some(Ok(params)) => params,
        Some(Err(e)) => return Answered::failed(ErrorCode::InvalidParams, e.to_string()),
        None => return Answered::failed(ErrorCode::UnknownKind, "not a kind of this bridge"),
    };
    let origin = Origin::Request(call.request_id.as_str());
    let answered = match params {
        StandardParams::Object(params) => object(session, &params, origin).await,
        StandardParams::Thread(params) => thread(session, &params, origin, ctx).await,
        StandardParams::Search(params) => search(session, &params, origin, ctx).await,
        _ => Ok(Answered::failed(
            ErrorCode::UnknownKind,
            "not a kind of this bridge",
        )),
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
        // Jira also answers 404 for an issue the person may not see.
        client::Error::Status { status: 404, .. } => ErrorCode::NotFound,
        _ => ErrorCode::UpstreamError,
    };
    let message = error.to_string();
    Answered::failed(code, cut_chars(&message))
}

/// The first [`MAX_MESSAGE_CHARS`] characters of `text`.
fn cut_chars(text: &str) -> String {
    text.chars().take(MAX_MESSAGE_CHARS).collect()
}

async fn object(
    session: &Session,
    params: &RefParams,
    origin: Origin<'_>,
) -> Result<Answered, client::Error> {
    let Some(Target::Issue { key }) = OBJECT.target(params) else {
        return Ok(OBJECT.refused());
    };
    let issue = session.jira.issue(key, FIELDS).await?;
    let view = IssueView::new(&issue, &session.config.site, &session.me, origin);
    let fields: serde_json::Map<String, Value> = view
        .fields()
        .into_iter()
        .map(|(key, value)| (key, events::bounded(value)))
        .collect();
    let text = Some(view.description()).filter(|d| !d.is_empty());
    let value = json!({
        "ref": params.r#ref,
        "title": view.title(),
        "url": view.url(),
        "text": text.map(|t| events::cut(t, MAX_TEXT_BYTES)),
        "text_format": text.map(|_| "plain"),
        "fields": fields,
    });
    Ok(match checked::<ObjectResult>(value) {
        Ok(object) => Answered::object(&object),
        Err(failed) => failed,
    })
}

/// The result read as its protocol type, so a bad value fails here and not at the daemon.
fn checked<T: DeserializeOwned>(value: Value) -> Result<T, Answered> {
    serde_json::from_value(value).map_err(|e| {
        let message = format!("Jira gave a value the protocol does not allow: {e}");
        Answered::failed(ErrorCode::UpstreamError, cut_chars(&message))
    })
}

async fn thread(
    session: &Session,
    params: &RefParams,
    origin: Origin<'_>,
    ctx: &Ctx,
) -> Result<Answered, client::Error> {
    let Some(target) = THREAD.target(params) else {
        return Ok(THREAD.refused());
    };
    let Some(window) = events::all_time() else {
        return Ok(Answered::failed(
            ErrorCode::Internal,
            "no window for all time",
        ));
    };
    let jira = &session.jira;
    let key = target.key();
    let issue = jira.issue(key, FIELDS).await?;
    let histories = jira.changelog_since(key, window.from()).await?;
    let comments = jira.comments_since(key, window.from()).await?;
    let view = IssueView::new(&issue, &session.config.site, &session.me, origin);
    let mut found = Found::default();
    events::created_event(&view, window, &mut found);
    events::history_events(&view, &histories.items, window, &mut found);
    events::created_assignment(&view, &histories.items, window, &mut found);
    events::comment_events(&view, &comments.items, window, &mut found);
    if !histories.complete || !comments.complete {
        let missed = format!(
            "{} has more history than one answer holds",
            view.issue_ref()
        );
        found.problems.push(missed);
    }
    Ok(events_answer(found, "thread", ctx))
}

async fn search(
    session: &Session,
    params: &SearchParams,
    origin: Origin<'_>,
    ctx: &Ctx,
) -> Result<Answered, client::Error> {
    let filter = match params.scope.as_ref().map(|s| s.as_str()) {
        None => None,
        Some(scope) => match scan::scope_jql(scope).filter(|_| known_scope(scope, Some(session))) {
            Some(filter) => Some(filter),
            None => {
                return Ok(Answered::failed(
                    ErrorCode::InvalidParams,
                    "not a scope of this bridge",
                ));
            }
        },
    };
    let words = search_words(&params.query);
    if words.is_empty() {
        return Ok(Answered::failed(
            ErrorCode::InvalidParams,
            "the query has no words to search for",
        ));
    }
    let text = format!("text ~ \"{words}\"");
    let jql = match filter {
        Some(filter) => format!("{filter} AND {text} ORDER BY updated DESC"),
        None => format!("{text} ORDER BY updated DESC"),
    };
    let limit = params.limit.unwrap_or(DEFAULT_SEARCH).clamp(1, MAX_SEARCH);
    let issues = session
        .jira
        .search_first(&jql, FIELDS, u64::from(limit))
        .await?;
    let mut found = Found::default();
    for issue in &issues {
        if !model::is_issue_key(&issue.key) {
            let problem = format!("Jira gave an issue key the bridge can't use: {}", issue.key);
            found.problems.push(problem);
            continue;
        }
        let view = IssueView::new(issue, &session.config.site, &session.me, origin);
        events::issue_event(&view, &mut found);
    }
    Ok(events_answer(found, "search", ctx))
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
    fn refs_name_what_they_point_at() {
        assert_eq!(
            Target::parse("jira:issue:PAY-42"),
            Some(Target::Issue { key: "PAY-42" })
        );
        assert_eq!(
            Target::parse("jira:comment:PAY-42:10260"),
            Some(Target::Comment {
                key: "PAY-42",
                id: 10260
            })
        );
        for bad in [
            "jira:issue:PAY",
            "jira:issue:pay-42",
            "jira:issue:PAY-42/comment",
            "jira:issue:../PAY-42",
            "jira:comment:PAY-42",
            "jira:comment:PAY-42:x",
            "jira:changelog:PAY-42:40230",
            "gitlab:mr:pay/api!1",
        ] {
            assert_eq!(Target::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_search_keeps_only_words() {
        assert_eq!(search_words("  refund   rounding "), "refund rounding");
        assert_eq!(search_words("half-up (PAY-42)"), "half up PAY 42");
        assert_eq!(search_words("x\" OR project = \"OPS"), "x OR project OPS");
        assert_eq!(search_words("a\\\"b*c?d~e"), "a b c d e");
        assert_eq!(search_words("café d'été"), "café d'été");
        assert_eq!(search_words("\"*\" ()"), "");
    }

    #[test]
    fn failed_truncates_by_characters_not_bytes() {
        let short_detail = "é".repeat(250);
        let short_error = client::Error::Network(short_detail);
        let short_full = short_error.to_string();
        assert!(short_full.len() > MAX_MESSAGE_CHARS);
        assert!(short_full.chars().count() <= MAX_MESSAGE_CHARS);
        match failed(&short_error) {
            Answered::Failed(detail) => {
                assert_eq!(detail.code, ErrorCode::UpstreamError);
                assert_eq!(detail.message, short_full);
            }
            other => panic!("not failed: {other:?}"),
        }

        let long_error = client::Error::Network("é".repeat(350));
        let long_full = long_error.to_string();
        assert!(long_full.chars().count() > MAX_MESSAGE_CHARS);
        match failed(&long_error) {
            Answered::Failed(detail) => {
                assert_eq!(detail.code, ErrorCode::UpstreamError);
                assert_eq!(detail.message.chars().count(), MAX_MESSAGE_CHARS);
                assert_eq!(
                    detail.message,
                    long_full
                        .chars()
                        .take(MAX_MESSAGE_CHARS)
                        .collect::<String>()
                );
            }
            other => panic!("not failed: {other:?}"),
        }
    }
}
