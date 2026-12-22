//! Actions (SPEC §12, §15.2): a comment on an issue, a move to another status, and an
//! assignment. Each one is the person's approved write, done exactly as sent, once, after its
//! preconditions hold.

use std::collections::HashMap;

use armageddon_bridge::sdk::{Acted, CheckOutcome, Ctx};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::check::CheckRequest;
use armageddon_proto::error::Problem;
use armageddon_proto::limits::MAX_LABEL_CHARS;
use armageddon_proto::payloads::{
    Assignee, StandardPayload, TextFormat, TicketAssign, TicketComment, TicketTransition,
};
use armageddon_proto::text::cleaned;
use armageddon_proto::{ErrorCode, ErrorDetail, Link, Name, OpaqueId, PreconditionName, Ref};
use serde_json::Value;

use crate::adf;
use crate::bridge::Session;
use crate::client;
use crate::model::{Issue, Transition};
use crate::requests::Target;

const EXISTS: &str = "exists";
const JIRA_EXISTS: &str = "jira.exists";
const STATUS: &str = "ticket_status";
const JIRA_STATUS: &str = "jira.ticket_status";
const MAX_CHECK_RETRY_AFTER_SECS: u64 = 3600;
/// What Jira Cloud takes in one comment.
const MAX_COMMENT_CHARS: usize = 32_767;
const MAX_ACCOUNT_ID: usize = 128;

/// Problems with a payload that its schema can't see: each at its path below `payload`.
pub fn check(action: &ActionRequest) -> Vec<Problem> {
    let Some(Ok(payload)) = action.standard_payload() else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    match payload {
        StandardPayload::TicketComment(comment) => {
            check_ticket(&comment.ticket, &mut problems);
            if comment.text_format == Some(TextFormat::Markdown) {
                let message = "the bridge writes plain text only: Jira would show the markdown";
                problems.push(Problem::new("text_format", message));
            }
            check_text("text", comment.text.as_str(), &mut problems);
        }
        StandardPayload::TicketTransition(transition) => {
            check_ticket(&transition.ticket, &mut problems);
            if transition.to_status.as_str().trim().is_empty() {
                problems.push(Problem::new("to_status", "the status is empty"));
            }
            if let Some(comment) = &transition.comment {
                check_text("comment", comment.as_str(), &mut problems);
            }
        }
        StandardPayload::TicketAssign(assign) => {
            check_ticket(&assign.ticket, &mut problems);
            if let Assignee::User(user) = &assign.assignee
                && account_id(user).is_none()
            {
                problems.push(Problem::new("assignee", "not a Jira user ref"));
            }
        }
        _ => {}
    }
    problems
}

fn check_ticket(ticket: &Ref, problems: &mut Vec<Problem>) {
    if issue_key(ticket).is_none() {
        problems.push(Problem::new("ticket", "not a Jira issue ref"));
    }
}

fn check_text(path: &str, text: &str, problems: &mut Vec<Problem>) {
    if text.trim().is_empty() {
        problems.push(Problem::new(path, "Jira takes no empty comment"));
    } else if text.chars().count() > MAX_COMMENT_CHARS {
        let message = "Jira takes at most 32,767 characters in a comment";
        problems.push(Problem::new(path, message));
    }
}

fn issue_key(ticket: &Ref) -> Option<&str> {
    issue_key_str(ticket.as_str())
}

fn issue_key_str(ticket: &str) -> Option<&str> {
    match Target::parse(ticket) {
        Some(Target::Issue { key }) => Some(key),
        _ => None,
    }
}

/// The account id in `jira:user:<id>`. It goes into a request body only.
fn account_id(user: &Ref) -> Option<&str> {
    let id = user.as_str().strip_prefix("jira:user:")?;
    let good = !id.is_empty()
        && id.len() <= MAX_ACCOUNT_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_'));
    good.then_some(id)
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
            "Jira did not answer, so the write may have happened: {why}"
        ))),
        client::Error::Status { status, .. } if status >= 500 => stop(Acted::unknown(format!(
            "Jira answered HTTP {status}, so the write may have happened"
        ))),
        // The read before it took the same token, so the token lacks a scope.
        client::Error::Unauthorized => final_failure(
            ErrorCode::UpstreamError,
            "Jira refused the write (HTTP 401): a token with scopes needs write:jira-work",
        ),
        client::Error::Status { status: 403, .. } => final_failure(
            ErrorCode::UpstreamError,
            "Jira refused the write (HTTP 403): the account may not do this",
        ),
        client::Error::Status { status: 404, .. } => {
            final_failure(ErrorCode::NotFound, "the issue is gone")
        }
        client::Error::Status { status, .. } => final_failure(
            ErrorCode::UpstreamError,
            format!("Jira refused the write (HTTP {status})"),
        ),
        client::Error::Refused { why } => final_failure(
            ErrorCode::UpstreamError,
            format!("Jira refused the write: {why}"),
        ),
        // The write went through, and only its answer can't be read: done.
        client::Error::Decode { .. } => stop(Acted::succeeded(Receipt::default())),
        other => read_failed(other),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedPrecondition<'a> {
    Exists {
        ticket: Option<&'a str>,
        expected: bool,
    },
    TicketStatus {
        ticket: Option<&'a str>,
        status: &'a str,
    },
}

/// Parses one precondition value accepted by the Jira bridge (`exists` / `jira.exists` and
/// `ticket_status` / `jira.ticket_status`, in scalar or object form). Returns `Ok(None)` for
/// names this bridge does not evaluate.
fn parse_precondition<'a>(
    name: &str,
    value: &'a Value,
) -> Result<Option<ParsedPrecondition<'a>>, String> {
    match name {
        EXISTS | JIRA_EXISTS => match value {
            Value::Bool(expected) => Ok(Some(ParsedPrecondition::Exists {
                ticket: None,
                expected: *expected,
            })),
            Value::Object(map) => {
                let ticket = parse_object_ticket(map)?;
                let expected = match map.get("exists") {
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| "exists must be a boolean".to_owned())?,
                    None => true,
                };
                Ok(Some(ParsedPrecondition::Exists { ticket, expected }))
            }
            _ => Err("expected a boolean or {\"ticket\": ..., \"exists\": bool}".to_owned()),
        },
        STATUS | JIRA_STATUS => match value {
            Value::String(status) => {
                let status = parse_status_name(status)?;
                Ok(Some(ParsedPrecondition::TicketStatus {
                    ticket: None,
                    status,
                }))
            }
            Value::Object(map) => {
                let ticket = parse_object_ticket(map)?;
                let status = map
                    .get("status")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "status must be a non-empty status name".to_owned())?;
                let status = parse_status_name(status)?;
                Ok(Some(ParsedPrecondition::TicketStatus { ticket, status }))
            }
            _ => Err("expected a status name or {\"ticket\": ..., \"status\": ...}".to_owned()),
        },
        _ => Ok(None),
    }
}

fn parse_object_ticket(map: &serde_json::Map<String, Value>) -> Result<Option<&str>, String> {
    let raw = match map.get("ticket").or_else(|| map.get("ref")) {
        Some(raw) => raw,
        None => return Ok(None),
    };
    let text = raw
        .as_str()
        .ok_or_else(|| "ticket must be a Jira issue ref".to_owned())?;
    issue_key_str(text)
        .map(Some)
        .ok_or_else(|| "ticket must be a Jira issue ref".to_owned())
}

fn parse_status_name(status: &str) -> Result<&str, String> {
    if status.trim().is_empty() {
        return Err("status must be a non-empty status name".to_owned());
    }
    Name::try_from(status).map_err(|e| e.to_string())?;
    Ok(status)
}

enum Fetched {
    Found(Box<Issue>),
    Missing,
}

async fn fetch_issue<'a, 'b>(
    session: &Session,
    key: &'a str,
    cache: &'b mut HashMap<&'a str, Fetched>,
) -> Result<&'b Fetched, client::Error> {
    if !cache.contains_key(key) {
        let fetched = match session.jira.issue(key, "status").await {
            Ok(issue) => Fetched::Found(Box::new(issue)),
            Err(client::Error::Status { status: 404, .. }) => Fetched::Missing,
            Err(e) => return Err(e),
        };
        cache.insert(key, fetched);
    }
    cache
        .get(key)
        .ok_or_else(|| client::Error::Network(format!("issue {key} missing from cache")))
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
    let mut exists_checks: Vec<(PreconditionName, &str, bool)> = Vec::new();
    let mut status_checks: Vec<(PreconditionName, &str, &str)> = Vec::new();
    for (name, value) in req.preconditions.as_map() {
        let Ok(precondition) = PreconditionName::try_from(name.as_str()) else {
            return CheckOutcome::error(
                ErrorCode::InvalidPayload,
                format!("invalid precondition name {name}"),
                None,
            );
        };
        match parse_precondition(name, value) {
            Ok(None) => {
                return CheckOutcome::unsupported(
                    precondition,
                    format!("Jira bridge does not support precondition {name}"),
                );
            }
            Err(why) => {
                return CheckOutcome::error(
                    ErrorCode::InvalidPayload,
                    format!("preconditions.{name}: {why}"),
                    None,
                );
            }
            Ok(Some(ParsedPrecondition::Exists { ticket, expected })) => {
                let Some(key) = ticket else {
                    return CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("preconditions.{name}: ticket is required"),
                        None,
                    );
                };
                exists_checks.push((precondition, key, expected));
            }
            Ok(Some(ParsedPrecondition::TicketStatus { ticket, status })) => {
                let Some(key) = ticket else {
                    return CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("preconditions.{name}: ticket is required"),
                        None,
                    );
                };
                status_checks.push((precondition, key, status));
            }
        }
    }
    let Some(session) = session else {
        return CheckOutcome::error(ErrorCode::Unavailable, "the bridge is not configured", None);
    };
    let mut cache: HashMap<&str, Fetched> = HashMap::new();
    for (precondition, key, expected) in exists_checks {
        let fetched = match fetch_issue(session, key, &mut cache).await {
            Ok(fetched) => fetched,
            Err(e) => return check_read_error(e, ctx),
        };
        match fetched {
            Fetched::Found(_) if !expected => {
                return CheckOutcome::failed(
                    precondition,
                    "true",
                    Some(format!("jira:issue:{key} still exists")),
                );
            }
            Fetched::Missing if expected => {
                return CheckOutcome::failed(
                    precondition,
                    "absent",
                    Some(format!("jira:issue:{key} does not exist")),
                );
            }
            Fetched::Found(_) | Fetched::Missing => {}
        }
    }
    for (precondition, key, wanted) in status_checks {
        let fetched = match fetch_issue(session, key, &mut cache).await {
            Ok(fetched) => fetched,
            Err(e) => return check_read_error(e, ctx),
        };
        match fetched {
            Fetched::Found(issue) => match issue.fields.status.as_ref().map(|s| s.name.as_str()) {
                Some(status) if status == wanted => {}
                Some(status) => {
                    let found = cleaned(status, MAX_LABEL_CHARS);
                    return CheckOutcome::failed(
                        precondition,
                        found.clone(),
                        Some(format!(
                            "jira:issue:{key} is in status {found}, expected {wanted}"
                        )),
                    );
                }
                None => {
                    return CheckOutcome::failed(
                        precondition,
                        "none",
                        Some(format!("jira:issue:{key} has no status, expected {wanted}")),
                    );
                }
            },
            Fetched::Missing => {
                return CheckOutcome::failed(
                    precondition,
                    "absent",
                    Some(format!("jira:issue:{key} does not exist")),
                );
            }
        }
    }
    CheckOutcome::ok()
}

fn check_read_error(error: client::Error, ctx: &Ctx) -> CheckOutcome {
    match &error {
        client::Error::Unauthorized => {
            ctx.reconfigure();
            CheckOutcome::error(ErrorCode::Unauthorized, error.to_string(), None)
        }
        client::Error::RateLimited { retry_after } => CheckOutcome::error(
            ErrorCode::RateLimited,
            error.to_string(),
            retry_after.map(|d| d.as_secs().min(MAX_CHECK_RETRY_AFTER_SECS)),
        ),
        client::Error::Network(_) | client::Error::NoAnswer(_) => {
            CheckOutcome::error(ErrorCode::Unavailable, error.to_string(), None)
        }
        _ => CheckOutcome::error(ErrorCode::UpstreamError, error.to_string(), None),
    }
}

/// The issue, once every precondition of the action holds (SPEC §12.4).
async fn checked_issue(
    session: &Session,
    action: &ActionRequest,
    ticket: &Ref,
) -> Result<Issue, Stop> {
    let Some(action_key) = issue_key(ticket) else {
        return Err(stop(rejected(
            ErrorCode::InvalidPayload,
            "not a Jira issue ref",
        )));
    };
    let mut exists_checks: Vec<(&str, &str, bool)> = Vec::new();
    let mut status_checks: Vec<(&str, &str, &str)> = Vec::new();
    for (name, value) in action.preconditions.as_map() {
        match parse_precondition(name, value) {
            Ok(Some(ParsedPrecondition::Exists { ticket, expected })) => {
                exists_checks.push((name.as_str(), ticket.unwrap_or(action_key), expected));
            }
            Ok(Some(ParsedPrecondition::TicketStatus { ticket, status })) => {
                status_checks.push((name.as_str(), ticket.unwrap_or(action_key), status));
            }
            Ok(None) => {
                return Err(stop(Acted::Rejected(
                    ErrorDetail::new(
                        ErrorCode::UnsupportedPrecondition,
                        format!("this bridge doesn't check {name}"),
                    )
                    .with_field(format!("preconditions.{name}")),
                )));
            }
            Err(why) => {
                return Err(stop(Acted::Rejected(
                    ErrorDetail::new(ErrorCode::InvalidPayload, why)
                        .with_field(format!("preconditions.{name}")),
                )));
            }
        }
    }
    let mut cache: HashMap<&str, Fetched> = HashMap::new();
    for (name, key, expected) in exists_checks {
        match fetch_issue(session, key, &mut cache)
            .await
            .map_err(read_failed)?
        {
            Fetched::Found(_) if !expected => {
                return Err(stop(Acted::precondition_failed(
                    name,
                    serde_json::json!(true),
                )));
            }
            Fetched::Missing if expected => {
                return Err(stop(Acted::precondition_failed_finding_nothing(name)));
            }
            Fetched::Found(_) | Fetched::Missing => {}
        }
    }
    for (name, key, wanted) in status_checks {
        match fetch_issue(session, key, &mut cache)
            .await
            .map_err(read_failed)?
        {
            Fetched::Found(issue) => match issue.fields.status.as_ref().map(|s| s.name.as_str()) {
                Some(status) if status == wanted => {}
                Some(status) => return Err(stop(Acted::precondition_failed(name, status))),
                None => return Err(stop(Acted::precondition_failed_finding_nothing(name))),
            },
            Fetched::Missing => {
                return Err(read_failed(client::Error::Status {
                    status: 404,
                    path: format!("issue/{key}"),
                }));
            }
        }
    }
    fetch_issue(session, action_key, &mut cache)
        .await
        .map_err(read_failed)?;
    match cache.remove(action_key) {
        Some(Fetched::Found(issue)) => Ok(*issue),
        _ => Err(read_failed(client::Error::Status {
            status: 404,
            path: format!("issue/{action_key}"),
        })),
    }
}

fn issue_receipt(session: &Session, issue: &Issue) -> Receipt {
    Receipt {
        external_id: None,
        r#ref: Ref::try_from(format!("jira:issue:{}", issue.key)).ok(),
        url: Link::try_from(format!("{}browse/{}", session.config.site, issue.key)).ok(),
    }
}

async fn comment(
    session: &Session,
    action: &ActionRequest,
    comment: &TicketComment,
) -> Result<Acted, Stop> {
    if comment.text_format == Some(TextFormat::Markdown) {
        return Err(stop(rejected(
            ErrorCode::InvalidPayload,
            "the bridge writes plain text only",
        )));
    }
    let issue = checked_issue(session, action, &comment.ticket).await?;
    let body = adf::doc(comment.text.as_str());
    let written = session
        .jira
        .add_comment(&issue.key, &body)
        .await
        .map_err(write_failed)?;
    let id = &written.id;
    let url = format!(
        "{}browse/{}?focusedCommentId={id}",
        session.config.site, issue.key
    );
    Ok(Acted::succeeded(Receipt {
        external_id: OpaqueId::try_from(id.clone()).ok(),
        r#ref: Ref::try_from(format!("jira:comment:{}:{id}", issue.key)).ok(),
        url: Link::try_from(url).ok(),
    }))
}

async fn transition(
    session: &Session,
    action: &ActionRequest,
    transition: &TicketTransition,
) -> Result<Acted, Stop> {
    let issue = checked_issue(session, action, &transition.ticket).await?;
    let wanted = transition.to_status.as_str();
    let moves = session
        .jira
        .transitions(&issue.key)
        .await
        .map_err(read_failed)?;
    let chosen = the_move(&issue, &moves, wanted)?;
    let comment = transition.comment.as_ref().map(|c| adf::doc(c.as_str()));
    // Jira drops a comment on a move with no screen for it, and still answers 204.
    if comment.is_some() && !chosen.has_screen && !chosen.fields.contains_key("comment") {
        return Err(stop(Acted::Rejected(
            ErrorDetail::new(
                ErrorCode::InvalidPayload,
                format!(
                    "Jira would drop the comment: the move to {} has no screen for one",
                    chosen.to.name
                ),
            )
            .with_field("payload.comment"),
        )));
    }
    session
        .jira
        .transition(&issue.key, &chosen.id, comment.as_ref())
        .await
        .map_err(write_failed)?;
    Ok(Acted::succeeded(issue_receipt(session, &issue)))
}

/// The one move that leads to the status. Jira's status names are unique, in any case.
fn the_move<'a>(
    issue: &Issue,
    moves: &'a [Transition],
    wanted: &str,
) -> Result<&'a Transition, Stop> {
    let leading: Vec<&Transition> = moves
        .iter()
        .filter(|t| t.to.name.eq_ignore_ascii_case(wanted))
        .collect();
    match leading.as_slice() {
        [only] => Ok(only),
        [] => {
            let now = issue.fields.status.as_ref().map(|s| s.name.as_str());
            if now.is_some_and(|s| s.eq_ignore_ascii_case(wanted)) {
                return Err(final_failure(
                    ErrorCode::Conflict,
                    format!("{} is already in {wanted}", issue.key),
                ));
            }
            let mut to: Vec<&str> = Vec::new();
            for name in moves.iter().map(|t| t.to.name.as_str()) {
                if !to.contains(&name) {
                    to.push(name);
                }
            }
            Err(final_failure(
                ErrorCode::Conflict,
                format!(
                    "Jira has no move to {wanted} for {} now. It can move to: {}",
                    issue.key,
                    if to.is_empty() {
                        "nothing".to_owned()
                    } else {
                        to.join(", ")
                    }
                ),
            ))
        }
        several => match several.iter().find(|t| t.name.eq_ignore_ascii_case(wanted)) {
            Some(named) => Ok(named),
            None => {
                let names: Vec<&str> = several.iter().map(|t| t.name.as_str()).collect();
                Err(final_failure(
                    ErrorCode::Conflict,
                    format!(
                        "several moves lead to {wanted}: {}. Make it in Jira",
                        names.join(", ")
                    ),
                ))
            }
        },
    }
}

async fn assign(
    session: &Session,
    action: &ActionRequest,
    assign: &TicketAssign,
) -> Result<Acted, Stop> {
    let account = match &assign.assignee {
        Assignee::Me => session.me.account_id.as_str(),
        Assignee::User(user) => account_id(user).ok_or_else(|| {
            stop(Acted::Rejected(
                ErrorDetail::new(ErrorCode::InvalidPayload, "not a Jira user ref")
                    .with_field("payload.assignee"),
            ))
        })?,
    };
    let issue = checked_issue(session, action, &assign.ticket).await?;
    session
        .jira
        .assign(&issue.key, account)
        .await
        .map_err(write_failed)?;
    Ok(Acted::succeeded(issue_receipt(session, &issue)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_refs_name_an_account() {
        let user = |text: &str| Ref::try_from(text.to_owned()).unwrap();
        assert_eq!(
            account_id(&user("jira:user:557058:6a1b2c3d-4e5f")),
            Some("557058:6a1b2c3d-4e5f")
        );
        assert_eq!(
            account_id(&user("jira:user:5b10ac8d82e05b22cc7d4ef5")),
            Some("5b10ac8d82e05b22cc7d4ef5")
        );
        for bad in [
            "jira:user:a.b",
            "jira:user:a/b",
            "jira:issue:PAY-1",
            "gitlab:user:42",
        ] {
            assert_eq!(account_id(&user(bad)), None, "{bad}");
        }
    }

    #[test]
    fn parse_precondition_accepts_standard_and_prefixed_shapes() {
        use serde_json::json;

        assert_eq!(
            parse_precondition("exists", &json!(true)),
            Ok(Some(ParsedPrecondition::Exists {
                ticket: None,
                expected: true,
            }))
        );
        assert_eq!(
            parse_precondition("jira.exists", &json!(false)),
            Ok(Some(ParsedPrecondition::Exists {
                ticket: None,
                expected: false,
            }))
        );
        assert_eq!(
            parse_precondition(
                "jira.exists",
                &json!({"ticket": "jira:issue:PAY-42", "exists": true})
            ),
            Ok(Some(ParsedPrecondition::Exists {
                ticket: Some("PAY-42"),
                expected: true,
            }))
        );
        assert_eq!(
            parse_precondition("jira.exists", &json!({"ticket": "jira:issue:PAY-42"})),
            Ok(Some(ParsedPrecondition::Exists {
                ticket: Some("PAY-42"),
                expected: true,
            }))
        );
        assert!(parse_precondition("exists", &json!("yes")).is_err());
        assert!(
            parse_precondition(
                "jira.exists",
                &json!({"ticket": "jira:issue:PAY-42", "exists": "yes"})
            )
            .is_err()
        );
        assert!(
            parse_precondition("jira.exists", &json!({"ticket": "gitlab:mr:pay/api!1"})).is_err()
        );

        assert_eq!(
            parse_precondition("ticket_status", &json!("In Progress")),
            Ok(Some(ParsedPrecondition::TicketStatus {
                ticket: None,
                status: "In Progress",
            }))
        );
        assert_eq!(
            parse_precondition(
                "jira.ticket_status",
                &json!({"ticket": "jira:issue:PAY-42", "status": "In Progress"})
            ),
            Ok(Some(ParsedPrecondition::TicketStatus {
                ticket: Some("PAY-42"),
                status: "In Progress",
            }))
        );
        assert!(parse_precondition("ticket_status", &json!("   ")).is_err());
        assert!(
            parse_precondition(
                "jira.ticket_status",
                &json!({"ticket": "jira:issue:PAY-42"})
            )
            .is_err()
        );
        assert_eq!(parse_precondition("other.unknown", &json!(true)), Ok(None));
    }
}
