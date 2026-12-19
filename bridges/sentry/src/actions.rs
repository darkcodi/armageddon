//! Actions (SPEC §12, §15.2): a comment on an issue, a new status, and an assignment. Each one
//! is the person's approved write, done exactly as sent, once, after its preconditions hold.

use std::collections::HashMap;

use armageddon_bridge::sdk::{Acted, CheckOutcome, Ctx};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::check::CheckRequest;
use armageddon_proto::error::Problem;
use armageddon_proto::payloads::{
    Assignee, StandardPayload, TicketAssign, TicketComment, TicketTransition,
};
use armageddon_proto::{ErrorCode, ErrorDetail, Link, Name, OpaqueId, PreconditionName, Ref};
use serde_json::{Value, json};

use crate::bridge::Session;
use crate::client;
use crate::events::issue_ref;
use crate::model::Issue;
use crate::requests::Target;

const EXISTS: &str = "exists";
const SENTRY_EXISTS: &str = "sentry.exists";
const STATUS: &str = "ticket_status";
const SENTRY_STATUS: &str = "sentry.ticket_status";
const MAX_ACTOR_ID: usize = 20;
const STATUSES: &str = "resolved, resolved_in_next_release, unresolved or archived";

/// A status the bridge can set, as the person names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Resolved,
    ResolvedInNextRelease,
    Unresolved,
    Archived,
}

impl Status {
    fn parse(name: &str) -> Option<Self> {
        match plain(name).as_str() {
            "resolved" => Some(Self::Resolved),
            "resolvedinnextrelease" => Some(Self::ResolvedInNextRelease),
            "unresolved" => Some(Self::Unresolved),
            "archived" | "ignored" => Some(Self::Archived),
            _ => None,
        }
    }

    /// The issue's `status` once Sentry has set it.
    fn result(self) -> &'static str {
        match self {
            Self::Resolved | Self::ResolvedInNextRelease => "resolved",
            Self::Unresolved => "unresolved",
            Self::Archived => "ignored",
        }
    }

    fn changes(self) -> Value {
        match self {
            Self::Resolved => json!({ "status": "resolved" }),
            Self::ResolvedInNextRelease => json!({ "status": "resolvedInNextRelease" }),
            Self::Unresolved => json!({ "status": "unresolved" }),
            // As Sentry's own Archive button does it.
            Self::Archived => json!({
                "status": "ignored",
                "substatus": "archived_until_escalating",
                "statusDetails": {},
            }),
        }
    }
}

/// A status name in lower case, with no spaces, `_` or `-`.
fn plain(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Sentry's UI shows the status `ignored` as archived.
fn same_status(status: &str, wanted: &str) -> bool {
    let alias = |name: &str| match plain(name).as_str() {
        "archived" => "ignored".to_owned(),
        other => other.to_owned(),
    };
    alias(status) == alias(wanted)
}

/// Problems with a payload that its schema can't see: each at its path below `payload`.
pub fn check(action: &ActionRequest) -> Vec<Problem> {
    let Some(Ok(payload)) = action.standard_payload() else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    match payload {
        StandardPayload::TicketComment(comment) => {
            check_ticket(&comment.ticket, &mut problems);
            check_text("text", comment.text.as_str(), &mut problems);
        }
        StandardPayload::TicketTransition(transition) => {
            check_ticket(&transition.ticket, &mut problems);
            if Status::parse(transition.to_status.as_str()).is_none() {
                let message = format!("the bridge sets only {STATUSES}");
                problems.push(Problem::new("to_status", message));
            }
            if let Some(comment) = &transition.comment {
                check_text("comment", comment.as_str(), &mut problems);
            }
        }
        StandardPayload::TicketAssign(assign) => {
            check_ticket(&assign.ticket, &mut problems);
            if let Assignee::User(user) = &assign.assignee
                && actor(user).is_none()
            {
                problems.push(Problem::new("assignee", "not a Sentry user or team ref"));
            }
        }
        _ => {}
    }
    problems
}

fn check_ticket(ticket: &Ref, problems: &mut Vec<Problem>) {
    if issue_id(ticket).is_none() {
        problems.push(Problem::new("ticket", "not a Sentry issue ref"));
    }
}

fn check_text(path: &str, text: &str, problems: &mut Vec<Problem>) {
    if text.trim().is_empty() {
        problems.push(Problem::new(path, "Sentry takes no empty comment"));
    }
}

fn issue_id(ticket: &Ref) -> Option<&str> {
    issue_id_str(ticket.as_str())
}

fn issue_id_str(ticket: &str) -> Option<&str> {
    match Target::parse(ticket) {
        Some(Target::Issue(id)) => Some(id),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedPrecondition {
    Exists { issue_id: String, expected: bool },
    TicketStatus { issue_id: String, expected: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreconditionError {
    Unsupported,
    Invalid(String),
}

fn parse_ticket_field(
    obj: &serde_json::Map<String, Value>,
    default_ticket: Option<&str>,
    name: &str,
) -> Result<String, PreconditionError> {
    match obj.get("ticket").or_else(|| obj.get("ref")) {
        Some(Value::String(text)) => issue_id_str(text)
            .map(str::to_owned)
            .ok_or_else(|| PreconditionError::Invalid("not a Sentry issue ref".to_owned())),
        Some(_) => Err(PreconditionError::Invalid(format!(
            "{name}.ticket must be a Sentry issue ref string"
        ))),
        None => default_ticket.map(str::to_owned).ok_or_else(|| {
            PreconditionError::Invalid(format!("{name} requires a \"ticket\" issue ref"))
        }),
    }
}

fn parse_status_str(text: &str, name: &str) -> Result<String, PreconditionError> {
    Name::try_from(text).map_err(|e| PreconditionError::Invalid(format!("{name}: {e}")))?;
    if text.trim().is_empty() {
        return Err(PreconditionError::Invalid(format!(
            "{name} status must not be empty"
        )));
    }
    Ok(text.to_owned())
}

fn parse_precondition(
    name: &str,
    value: &Value,
    default_ticket: Option<&str>,
) -> Result<ParsedPrecondition, PreconditionError> {
    match name {
        EXISTS | SENTRY_EXISTS => match value {
            Value::Bool(expected) => {
                let issue_id = default_ticket.map(str::to_owned).ok_or_else(|| {
                    PreconditionError::Invalid(format!("{name} requires an object with \"ticket\""))
                })?;
                Ok(ParsedPrecondition::Exists {
                    issue_id,
                    expected: *expected,
                })
            }
            Value::Object(obj) => {
                let issue_id = parse_ticket_field(obj, default_ticket, name)?;
                let expected = match obj.get("exists") {
                    None => true,
                    Some(Value::Bool(v)) => *v,
                    Some(_) => {
                        return Err(PreconditionError::Invalid(format!(
                            "{name}.exists must be a boolean"
                        )));
                    }
                };
                Ok(ParsedPrecondition::Exists { issue_id, expected })
            }
            _ => Err(PreconditionError::Invalid(format!(
                "{name} must be a boolean or an object"
            ))),
        },
        STATUS | SENTRY_STATUS => match value {
            Value::String(status) => {
                let expected = parse_status_str(status, name)?;
                let issue_id = default_ticket.map(str::to_owned).ok_or_else(|| {
                    PreconditionError::Invalid(format!(
                        "{name} requires an object with \"ticket\" and \"status\""
                    ))
                })?;
                Ok(ParsedPrecondition::TicketStatus { issue_id, expected })
            }
            Value::Object(obj) => {
                let issue_id = parse_ticket_field(obj, default_ticket, name)?;
                let expected = match obj.get("status") {
                    Some(Value::String(status)) => parse_status_str(status, name)?,
                    _ => {
                        return Err(PreconditionError::Invalid(format!(
                            "{name} requires a non-empty \"status\" string"
                        )));
                    }
                };
                Ok(ParsedPrecondition::TicketStatus { issue_id, expected })
            }
            _ => Err(PreconditionError::Invalid(format!(
                "{name} must be a string or an object"
            ))),
        },
        _ => Err(PreconditionError::Unsupported),
    }
}

/// Fetches an issue once per id, treating 404 as `None`.
async fn fetch_cached<'a>(
    session: &Session,
    cache: &'a mut HashMap<String, Option<Issue>>,
    issue_id: &str,
) -> Result<Option<&'a Issue>, client::Error> {
    if !cache.contains_key(issue_id) {
        let org = session.organization.slug.as_str();
        let fetched = match session.sentry.issue(org, issue_id).await {
            Ok(issue) => Some(issue),
            Err(client::Error::Status { status: 404, .. }) => None,
            Err(e) => return Err(e),
        };
        cache.insert(issue_id.to_owned(), fetched);
    }
    Ok(cache.get(issue_id).and_then(Option::as_ref))
}

fn check_read_failed(error: client::Error, ctx: &Ctx) -> CheckOutcome {
    match &error {
        client::Error::Unauthorized => {
            ctx.reconfigure();
            CheckOutcome::error(ErrorCode::UpstreamError, error.to_string(), None)
        }
        client::Error::RateLimited { retry_after } => CheckOutcome::error(
            ErrorCode::RateLimited,
            error.to_string(),
            retry_after.map(|d| d.as_secs()),
        ),
        client::Error::Network(_) | client::Error::NoAnswer(_) => {
            CheckOutcome::error(ErrorCode::Unavailable, error.to_string(), None)
        }
        _ => CheckOutcome::error(ErrorCode::UpstreamError, error.to_string(), None),
    }
}

/// Read-only precondition evaluation (`POST /v1/check`, SPEC §9.7, §12.4).
pub async fn check_preconditions(
    session: Option<&Session>,
    req: &CheckRequest,
    ctx: &Ctx,
) -> CheckOutcome {
    if req.preconditions.is_empty() {
        return CheckOutcome::ok();
    }
    let mut exists_checks = Vec::new();
    let mut status_checks = Vec::new();
    for (name, value) in req.preconditions.as_map() {
        let Ok(precondition) = PreconditionName::try_from(name.as_str()) else {
            return CheckOutcome::error(
                ErrorCode::InvalidPayload,
                format!("invalid precondition name {name}"),
                None,
            );
        };
        match parse_precondition(name, value, None) {
            Ok(ParsedPrecondition::Exists { issue_id, expected }) => {
                exists_checks.push((precondition, issue_id, expected));
            }
            Ok(ParsedPrecondition::TicketStatus { issue_id, expected }) => {
                status_checks.push((precondition, issue_id, expected));
            }
            Err(PreconditionError::Unsupported) => {
                return CheckOutcome::unsupported(
                    precondition,
                    format!("Sentry bridge does not evaluate precondition {name}"),
                );
            }
            Err(PreconditionError::Invalid(why)) => {
                return CheckOutcome::error(ErrorCode::InvalidPayload, why, None);
            }
        }
    }
    let Some(session) = session else {
        return CheckOutcome::error(ErrorCode::Unavailable, "the bridge is not configured", None);
    };
    let mut cache: HashMap<String, Option<Issue>> = HashMap::new();
    for (precondition, issue_id, expected) in exists_checks {
        let found = match fetch_cached(session, &mut cache, &issue_id).await {
            Ok(found) => found,
            Err(e) => return check_read_failed(e, ctx),
        };
        match (expected, found) {
            (true, None) => {
                return CheckOutcome::failed(
                    precondition,
                    "absent",
                    Some(format!("{} does not exist", issue_ref(&issue_id))),
                );
            }
            (false, Some(_)) => {
                return CheckOutcome::failed(
                    precondition,
                    "true",
                    Some(format!("{} still exists", issue_ref(&issue_id))),
                );
            }
            _ => {}
        }
    }
    for (precondition, issue_id, expected) in status_checks {
        let found = match fetch_cached(session, &mut cache, &issue_id).await {
            Ok(found) => found,
            Err(e) => return check_read_failed(e, ctx),
        };
        let Some(issue) = found else {
            return CheckOutcome::failed(
                precondition,
                "absent",
                Some(format!("{} does not exist", issue_ref(&issue_id))),
            );
        };
        if !same_status(&issue.status, &expected) {
            return CheckOutcome::failed(
                precondition,
                &issue.status,
                Some(format!(
                    "{} is {} (expected {expected})",
                    issue.short_id, issue.status
                )),
            );
        }
    }
    CheckOutcome::ok()
}

/// The `assignedTo` value for `sentry:user:<id>` or `sentry:team:<id>`.
fn actor(assignee: &Ref) -> Option<String> {
    let (kind, id) = assignee.as_str().strip_prefix("sentry:")?.split_once(':')?;
    if !matches!(kind, "user" | "team") || !is_actor_id(id) {
        return None;
    }
    Some(format!("{kind}:{id}"))
}

fn is_actor_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ACTOR_ID && id.bytes().all(|b| b.is_ascii_digit())
}

/// Performs one action. The SDK performs `test.echo`, and checked the kind and the payload.
pub async fn act(session: &Session, action: &ActionRequest, ctx: &Ctx) -> Acted {
    let payload = match action.standard_payload() {
        Some(Ok(payload)) => payload,
        Some(Err(e)) => return rejected(ErrorCode::InvalidPayload, e.to_string()),
        None => return rejected(ErrorCode::UnknownKind, "not a kind of this bridge"),
    };
    let done = match payload {
        StandardPayload::TicketComment(c) => self::comment(session, action, &c).await,
        StandardPayload::TicketTransition(t) => self::transition(session, action, &t).await,
        StandardPayload::TicketAssign(a) => self::assign(session, action, &a).await,
        _ => Err(stop(rejected(
            ErrorCode::UnknownKind,
            "not a kind of this bridge",
        ))),
    };
    done.unwrap_or_else(|stopped| {
        let (acted, reconfigure) = *stopped;
        if reconfigure {
            ctx.reconfigure();
        }
        acted
    })
}

/// An outcome other than success, and whether the token needs a new configure.
type Stop = Box<(Acted, bool)>;

fn rejected(code: ErrorCode, message: impl Into<String>) -> Acted {
    Acted::Rejected(ErrorDetail::new(code, message))
}

fn stop(acted: Acted) -> Stop {
    Box::new((acted, false))
}

fn final_failure(code: ErrorCode, message: impl Into<String>) -> Stop {
    stop(Acted::Failed(
        ErrorDetail::new(code, message).with_retryable(false),
    ))
}

/// A read before the write failed: nothing was written.
fn read_failed(error: client::Error) -> Stop {
    let code = match &error {
        client::Error::Unauthorized => ErrorCode::Unauthorized,
        client::Error::RateLimited { .. } => ErrorCode::RateLimited,
        client::Error::Status { status: 404, .. } => ErrorCode::NotFound,
        client::Error::Network(_) | client::Error::NoAnswer(_) => ErrorCode::Unavailable,
        _ => ErrorCode::UpstreamError,
    };
    let reconfigure = matches!(error, client::Error::Unauthorized);
    Box::new((Acted::failed(code, error.to_string()), reconfigure))
}

/// The write itself failed. Only a write that got no clear answer may have happened.
fn write_failed(error: client::Error) -> Stop {
    match error {
        client::Error::NoAnswer(why) => stop(Acted::unknown(format!(
            "Sentry did not answer, so the write may have happened: {why}"
        ))),
        client::Error::Status { status, .. } if status >= 500 => stop(Acted::unknown(format!(
            "Sentry answered HTTP {status}, so the write may have happened"
        ))),
        // The read before it took the same token, so the token lacks a scope.
        client::Error::Unauthorized | client::Error::Status { status: 403, .. } => final_failure(
            ErrorCode::UpstreamError,
            "Sentry refused the write: the token needs event:write, \
             or you may not change this issue",
        ),
        client::Error::Status { status: 404, .. } => {
            final_failure(ErrorCode::NotFound, "the issue is gone")
        }
        client::Error::Status { status, .. } => final_failure(
            ErrorCode::UpstreamError,
            format!("Sentry refused the write (HTTP {status})"),
        ),
        client::Error::Refused { why } => final_failure(
            ErrorCode::UpstreamError,
            format!("Sentry refused the write: {why}"),
        ),
        // The write went through, and only its answer can't be read: done.
        client::Error::Decode { .. } => stop(Acted::succeeded(Receipt::default())),
        other => read_failed(other),
    }
}

/// The issue, once every precondition of the action holds (SPEC §12.4).
async fn checked_issue(
    session: &Session,
    action: &ActionRequest,
    ticket: &Ref,
) -> Result<Issue, Stop> {
    let Some(id) = issue_id(ticket) else {
        return Err(stop(rejected(
            ErrorCode::InvalidPayload,
            "not a Sentry issue ref",
        )));
    };
    let mut exists_checks = Vec::new();
    let mut status_checks = Vec::new();
    for (name, value) in action.preconditions.as_map() {
        match parse_precondition(name, value, Some(id)) {
            Ok(ParsedPrecondition::Exists { issue_id, expected }) => {
                exists_checks.push((name.as_str(), issue_id, expected));
            }
            Ok(ParsedPrecondition::TicketStatus { issue_id, expected }) => {
                status_checks.push((name.as_str(), issue_id, expected));
            }
            Err(PreconditionError::Unsupported) => {
                return Err(stop(rejected(
                    ErrorCode::UnsupportedPrecondition,
                    format!("this bridge doesn't check {name}"),
                )));
            }
            Err(PreconditionError::Invalid(why)) => {
                return Err(stop(rejected(ErrorCode::InvalidPayload, why)));
            }
        }
    }

    let mut cache: HashMap<String, Option<Issue>> = HashMap::new();
    for (name, target_id, expected) in exists_checks {
        let found = fetch_cached(session, &mut cache, &target_id)
            .await
            .map_err(read_failed)?;
        match (expected, found) {
            (true, None) => {
                return Err(stop(Acted::precondition_failed_finding_nothing(name)));
            }
            (false, Some(_)) => {
                return Err(stop(Acted::precondition_failed(name, json!(true))));
            }
            _ => {}
        }
    }
    for (name, target_id, expected) in status_checks {
        let found = fetch_cached(session, &mut cache, &target_id)
            .await
            .map_err(read_failed)?;
        let Some(issue) = found else {
            if target_id == id {
                return Err(read_failed(client::Error::Status {
                    status: 404,
                    path: format!("organizations/{}/issues/{id}/", session.organization.slug),
                }));
            }
            return Err(stop(Acted::precondition_failed_finding_nothing(name)));
        };
        if !same_status(&issue.status, &expected) {
            return Err(stop(Acted::precondition_failed(name, &issue.status)));
        }
    }
    fetch_cached(session, &mut cache, id)
        .await
        .map_err(read_failed)?;
    match cache.remove(id).flatten() {
        Some(issue) => Ok(issue),
        None => Err(read_failed(client::Error::Status {
            status: 404,
            path: format!("organizations/{}/issues/{id}/", session.organization.slug),
        })),
    }
}

fn issue_receipt(issue: &Issue) -> Receipt {
    Receipt {
        external_id: None,
        r#ref: Ref::try_from(issue_ref(&issue.id)).ok(),
        url: Link::try_from(issue.permalink.clone()).ok(),
    }
}

async fn comment(
    session: &Session,
    action: &ActionRequest,
    comment: &TicketComment,
) -> Result<Acted, Stop> {
    let issue = checked_issue(session, action, &comment.ticket).await?;
    let written = session
        .sentry
        .add_comment(&session.organization.slug, &issue.id, comment.text.as_str())
        .await
        .map_err(write_failed)?;
    Ok(Acted::succeeded(comment_receipt(&issue, &written.id)))
}

fn comment_receipt(issue: &Issue, id: &str) -> Receipt {
    let url = format!("{}/activity/", issue.permalink.trim_end_matches('/'));
    Receipt {
        external_id: OpaqueId::try_from(id.to_owned()).ok(),
        r#ref: Ref::try_from(format!("sentry:comment:{}:{id}", issue.id)).ok(),
        url: Link::try_from(url).ok(),
    }
}

async fn transition(
    session: &Session,
    action: &ActionRequest,
    transition: &TicketTransition,
) -> Result<Acted, Stop> {
    let Some(status) = Status::parse(transition.to_status.as_str()) else {
        return Err(stop(Acted::Rejected(
            ErrorDetail::new(
                ErrorCode::InvalidPayload,
                format!("the bridge sets only {STATUSES}"),
            )
            .with_field("payload.to_status"),
        )));
    };
    let issue = checked_issue(session, action, &transition.ticket).await?;
    if issue.status == status.result() {
        return Err(final_failure(
            ErrorCode::Conflict,
            format!("{} is already {}", issue.short_id, issue.status),
        ));
    }
    let org = session.organization.slug.as_str();
    session
        .sentry
        .update_issue(org, &issue.id, &status.changes())
        .await
        .map_err(write_failed)?;
    let Some(comment) = &transition.comment else {
        return Ok(Acted::succeeded(issue_receipt(&issue)));
    };
    // Sentry has no way to set a status and add a comment in one write.
    match session
        .sentry
        .add_comment(org, &issue.id, comment.as_str())
        .await
    {
        Ok(_) => Ok(Acted::succeeded(issue_receipt(&issue))),
        Err(e) => Err(stop(Acted::unknown(format!(
            "Sentry set {} to {}, but the comment failed: {e}",
            issue.short_id,
            status.result()
        )))),
    }
}

async fn assign(
    session: &Session,
    action: &ActionRequest,
    assign: &TicketAssign,
) -> Result<Acted, Stop> {
    let actor = match &assign.assignee {
        Assignee::Me if is_actor_id(&session.me.id) => format!("user:{}", session.me.id),
        Assignee::Me => {
            return Err(stop(rejected(
                ErrorCode::InvalidPayload,
                "Sentry gave the token's user an id the bridge can't use",
            )));
        }
        Assignee::User(user) => actor(user).ok_or_else(|| {
            stop(Acted::Rejected(
                ErrorDetail::new(ErrorCode::InvalidPayload, "not a Sentry user or team ref")
                    .with_field("payload.assignee"),
            ))
        })?,
    };
    let issue = checked_issue(session, action, &assign.ticket).await?;
    session
        .sentry
        .update_issue(
            &session.organization.slug,
            &issue.id,
            &json!({ "assignedTo": actor }),
        )
        .await
        .map_err(write_failed)?;
    Ok(Acted::succeeded(issue_receipt(&issue)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_take_any_spelling() {
        assert_eq!(Status::parse("Resolved"), Some(Status::Resolved));
        assert_eq!(
            Status::parse("resolvedInNextRelease"),
            Some(Status::ResolvedInNextRelease)
        );
        assert_eq!(
            Status::parse("resolved_in_next_release"),
            Some(Status::ResolvedInNextRelease)
        );
        assert_eq!(Status::parse("ignored"), Some(Status::Archived));
        assert_eq!(Status::parse("done"), None);
        assert!(same_status("ignored", "Archived"));
        assert!(!same_status("resolved", "unresolved"));
    }

    #[test]
    fn assignees_are_users_or_teams() {
        let actor = |text: &str| actor(&Ref::try_from(text.to_owned()).unwrap());
        assert_eq!(actor("sentry:user:42").as_deref(), Some("user:42"));
        assert_eq!(actor("sentry:team:7").as_deref(), Some("team:7"));
        for bad in [
            "sentry:user:zed",
            "sentry:project:7",
            "sentry:user:1:2",
            "gitlab:user:42",
        ] {
            assert_eq!(actor(bad), None, "{bad}");
        }
    }

    #[test]
    fn parse_precondition_supports_scalar_and_object_forms() {
        assert_eq!(
            parse_precondition("exists", &json!(true), Some("4002")),
            Ok(ParsedPrecondition::Exists {
                issue_id: "4002".into(),
                expected: true,
            })
        );
        assert_eq!(
            parse_precondition(
                "sentry.exists",
                &json!({"ticket": "sentry:issue:4002", "exists": false}),
                None
            ),
            Ok(ParsedPrecondition::Exists {
                issue_id: "4002".into(),
                expected: false,
            })
        );
        assert_eq!(
            parse_precondition(
                "sentry.exists",
                &json!({"ticket": "sentry:issue:4002"}),
                None
            ),
            Ok(ParsedPrecondition::Exists {
                issue_id: "4002".into(),
                expected: true,
            })
        );
        assert_eq!(
            parse_precondition("ticket_status", &json!("unresolved"), Some("4002")),
            Ok(ParsedPrecondition::TicketStatus {
                issue_id: "4002".into(),
                expected: "unresolved".into(),
            })
        );
        assert_eq!(
            parse_precondition(
                "sentry.ticket_status",
                &json!({"ticket": "sentry:issue:4002", "status": "resolved"}),
                None
            ),
            Ok(ParsedPrecondition::TicketStatus {
                issue_id: "4002".into(),
                expected: "resolved".into(),
            })
        );
        assert_eq!(
            parse_precondition("sentry.ticket_status", &json!("resolved"), Some("4002")),
            Ok(ParsedPrecondition::TicketStatus {
                issue_id: "4002".into(),
                expected: "resolved".into(),
            })
        );

        assert!(matches!(
            parse_precondition("sentry.exists", &json!(true), None),
            Err(PreconditionError::Invalid(_))
        ));
        assert!(matches!(
            parse_precondition("exists", &json!("yes"), Some("4002")),
            Err(PreconditionError::Invalid(_))
        ));
        assert!(matches!(
            parse_precondition(
                "sentry.ticket_status",
                &json!({"ticket": "sentry:issue:4002"}),
                None
            ),
            Err(PreconditionError::Invalid(_))
        ));
        assert!(matches!(
            parse_precondition(
                "sentry.ticket_status",
                &json!({"ticket": "jira:issue:PAY-1", "status": "resolved"}),
                None
            ),
            Err(PreconditionError::Invalid(_))
        ));
        assert_eq!(
            parse_precondition("gitlab.head_sha", &json!("abc"), None),
            Err(PreconditionError::Unsupported)
        );
    }
}
