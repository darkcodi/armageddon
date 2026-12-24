//! Requests (SPEC §13.4): an issue as it is now with its stack trace, an issue's activity, and
//! issue search. Each one only reads.

use armageddon_bridge::sdk::{Answered, Ctx, Level};
use armageddon_proto::ErrorCode;
use armageddon_proto::error::Problem;
use armageddon_proto::limits::{MAX_MESSAGE_CHARS, MAX_TEXT_BYTES};
use armageddon_proto::requests::{
    ObjectResult, RefParams, RequestCall, SearchParams, StandardParams,
};
use serde_json::{Map, Value, json};

use crate::bridge::{ASSIGNED, PROJECT_PREFIX, Session};
use crate::client::{self, ACTIVITY_LIMIT, IssueSearch};
use crate::events::{self, Found, IssueView, Origin};
use crate::scan::{ASSIGNED_QUERY, OWN_PROJECTS, RETENTION};
use crate::{settings, trace};

const MAX_QUERY_CHARS: usize = 200;
const MAX_SEARCH: u32 = 100;
const DEFAULT_SEARCH: u32 = 50;
const MAX_ISSUE_ID: usize = 20;
const EVERY_PROJECT: &str = "-1";

/// What a Sentry ref names, as far as requests read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Issue(&'a str),
    /// A comment on an issue. Its conversation is the issue's.
    Comment {
        issue: &'a str,
        id: &'a str,
    },
    /// Any other activity of an issue.
    Activity {
        issue: &'a str,
        id: &'a str,
    },
}

impl<'a> Target<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        let (kind, rest) = text.strip_prefix("sentry:")?.split_once(':')?;
        let target = match kind {
            "issue" => Self::Issue(rest),
            "comment" | "activity" => {
                let (issue, id) = rest.split_once(':')?;
                if !is_id(id) {
                    return None;
                }
                if kind == "comment" {
                    Self::Comment { issue, id }
                } else {
                    Self::Activity { issue, id }
                }
            }
            _ => return None,
        };
        is_id(target.issue()).then_some(target)
    }

    pub fn issue(self) -> &'a str {
        match self {
            Self::Issue(issue) | Self::Comment { issue, .. } | Self::Activity { issue, .. } => {
                issue
            }
        }
    }
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_ISSUE_ID && text.bytes().all(|b| b.is_ascii_digit())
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
    fits: |t| matches!(t, Target::Issue(_)),
};
const THREAD: Takes = Takes {
    what: "an issue, or a comment or activity of one",
    fits: |_| true,
};

impl Takes {
    fn target<'a>(&self, params: &'a RefParams) -> Option<Target<'a>> {
        Target::parse(params.r#ref.as_str()).filter(|t| (self.fits)(*t))
    }

    fn problem(&self) -> Problem {
        Problem::new("ref", format!("not a Sentry ref to {}", self.what))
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
    if scope == ASSIGNED {
        return true;
    }
    scope
        .strip_prefix(PROJECT_PREFIX)
        .is_some_and(|slug| match session {
            Some(session) => session.projects.iter().any(|p| p.slug == slug),
            None => settings::is_project_slug(slug),
        })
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

fn cut_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn failed(error: &client::Error) -> Answered {
    let code = match error {
        client::Error::Unauthorized => ErrorCode::Unauthorized,
        client::Error::RateLimited { .. } => ErrorCode::RateLimited,
        client::Error::Status { status: 404, .. } => ErrorCode::NotFound,
        _ => ErrorCode::UpstreamError,
    };
    let message = error.to_string();
    Answered::failed(code, cut_chars(&message, MAX_MESSAGE_CHARS))
}

async fn object(
    session: &Session,
    params: &RefParams,
    origin: Origin<'_>,
) -> Result<Answered, client::Error> {
    let Some(Target::Issue(id)) = OBJECT.target(params) else {
        return Ok(OBJECT.refused());
    };
    let sentry = &session.sentry;
    let org = session.organization.slug.as_str();
    let issue = sentry.issue(org, id).await?;
    let view = IssueView::new(&issue, &session.me, origin);
    let mut fields = view.fields();
    for (key, release) in [
        ("first_release", &issue.first_release),
        ("last_release", &issue.last_release),
    ] {
        if let Some(release) = release {
            fields.insert(key.into(), json!(release.version));
        }
    }
    // An issue whose events are gone is still worth reading.
    let event = match sentry.latest_event(org, &issue.id).await {
        Ok(event) => Some(event),
        Err(client::Error::Status { status: 404, .. } | client::Error::Decode { .. }) => None,
        Err(e) => return Err(e),
    };
    let text = event.as_ref().and_then(trace::render);
    if let Some(event) = &event {
        if let Some(id) = &event.event_id {
            fields.insert("latest_event_id".into(), json!(id));
        }
        if let Some(at) = event.date_created.as_deref().and_then(events::time) {
            fields.insert("latest_event_at".into(), json!(at));
        }
        for key in ["environment", "release"] {
            if let Some(value) = event.tag(key) {
                fields.insert(key.into(), json!(value));
            }
        }
    }
    Ok(object_result(json!({
        "ref": params.r#ref,
        "title": issue.title,
        "url": issue.permalink,
        "text": text.as_deref().map(|t| events::cut(t, MAX_TEXT_BYTES)),
        "text_format": text.as_ref().map(|_| "markdown"),
        "fields": bounded(fields),
    })))
}

fn bounded(fields: Map<String, Value>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key, events::bounded(value)))
            .collect(),
    )
}

/// The result read as its protocol type, so a bad value fails here and not at the daemon.
fn object_result(value: Value) -> Answered {
    match serde_json::from_value::<ObjectResult>(value) {
        Ok(object) => Answered::object(&object),
        Err(e) => {
            let message = format!("Sentry gave a value the protocol does not allow: {e}");
            Answered::failed(
                ErrorCode::UpstreamError,
                cut_chars(&message, MAX_MESSAGE_CHARS),
            )
        }
    }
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
    let sentry = &session.sentry;
    let org = session.organization.slug.as_str();
    let issue = sentry.issue(org, target.issue()).await?;
    let activities = sentry.activities(org, &issue.id).await?;
    let view = IssueView::new(&issue, &session.me, origin);
    let mut found = Found::default();
    events::first_seen_event(&view, Some(window), &mut found);
    events::activity_events(&view, &activities, window, &mut found);
    if activities.len() >= ACTIVITY_LIMIT {
        let missed = format!("{} has more activity than Sentry gives", view.issue_ref());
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
    let every = [EVERY_PROJECT.to_owned()];
    let (prefix, projects, environments) = match params.scope.as_ref().map(|s| s.as_str()) {
        None => ("", every.to_vec(), &[][..]),
        Some(ASSIGNED) => (ASSIGNED_QUERY, OWN_PROJECTS.to_vec(), &[][..]),
        Some(other) => {
            let project = other
                .strip_prefix(PROJECT_PREFIX)
                .and_then(|slug| session.projects.iter().find(|p| p.slug == slug));
            let Some(project) = project else {
                return Ok(Answered::failed(
                    ErrorCode::InvalidParams,
                    "not a scope of this bridge",
                ));
            };
            let environments = session.config.environments.as_slice();
            ("", vec![project.id.clone()], environments)
        }
    };
    let limit = params.limit.unwrap_or(DEFAULT_SEARCH).clamp(1, MAX_SEARCH);
    let query = format!("{prefix} {}", params.query.trim());
    let search = IssueSearch {
        query: query.trim().to_owned(),
        sort: "date",
        stats_period: RETENTION,
        projects: &projects,
        environments,
        per_page: usize::try_from(limit).unwrap_or(1),
        max_pages: 1,
        until: None,
    };
    let org = session.organization.slug.as_str();
    let issues = session.sentry.issues(org, &search).await?;
    let mut found = Found::default();
    for issue in &issues.items {
        let view = IssueView::new(issue, &session.me, origin);
        events::first_seen_event(&view, None, &mut found);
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
            Target::parse("sentry:issue:4002"),
            Some(Target::Issue("4002"))
        );
        assert_eq!(
            Target::parse("sentry:comment:4002:9005"),
            Some(Target::Comment {
                issue: "4002",
                id: "9005"
            })
        );
        assert_eq!(
            Target::parse("sentry:activity:4002:9004"),
            Some(Target::Activity {
                issue: "4002",
                id: "9004"
            })
        );
        for bad in [
            "sentry:issue:",
            "sentry:issue:PAYMENTS-API-1A",
            "sentry:issue:4002/../x",
            "sentry:comment:4002",
            "sentry:comment:4002:x",
            "sentry:project:payments-api",
            "jira:issue:PAY-1",
        ] {
            assert_eq!(Target::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn failed_messages_truncate_by_char_count() {
        let prefix_chars = "Sentry can't be reached: ".chars().count();
        let short_error = client::Error::Network("é".repeat(250 - prefix_chars));
        let expected_short = short_error.to_string();
        assert_eq!(expected_short.chars().count(), 250);
        assert!(expected_short.len() > MAX_MESSAGE_CHARS);
        let Answered::Failed(short_detail) = failed(&short_error) else {
            panic!("expected Answered::Failed");
        };
        assert_eq!(short_detail.message, expected_short);

        let long_error = client::Error::Network("é".repeat(350 - prefix_chars));
        let full_long = long_error.to_string();
        assert_eq!(full_long.chars().count(), 350);
        let Answered::Failed(long_detail) = failed(&long_error) else {
            panic!("expected Answered::Failed");
        };
        assert!(long_detail.message.chars().count() <= MAX_MESSAGE_CHARS);
        assert_eq!(long_detail.message.chars().count(), MAX_MESSAGE_CHARS);
        assert_eq!(
            long_detail.message,
            full_long
                .chars()
                .take(MAX_MESSAGE_CHARS)
                .collect::<String>()
        );
    }
}
