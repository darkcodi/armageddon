//! Actions (SPEC §12, §15.2): a comment on an issue, a new status, and an assignment. Each one
//! is the person's approved write, done exactly as sent, once, after its preconditions hold.

use armageddon_bridge::sdk::{Acted, Ctx};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::error::Problem;
use armageddon_proto::payloads::{
    Assignee, StandardPayload, TicketAssign, TicketComment, TicketTransition,
};
use armageddon_proto::{ErrorCode, ErrorDetail, Link, OpaqueId, Ref};
use serde_json::{Value, json};

use crate::bridge::Session;
use crate::client;
use crate::events::issue_ref;
use crate::model::Issue;
use crate::requests::Target;

const EXISTS: &str = "exists";
const STATUS: &str = "ticket_status";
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
    match Target::parse(ticket.as_str()) {
        Some(Target::Issue(id)) => Some(id),
        _ => None,
    }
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
    let preconditions = &action.preconditions;
    let exists = match preconditions.exists() {
        Some(Ok(v)) => Some(v),
        Some(Err(e)) => return Err(stop(rejected(ErrorCode::InvalidPayload, e.to_string()))),
        None => None,
    };
    let org = session.organization.slug.as_str();
    let issue = match session.sentry.issue(org, id).await {
        Ok(issue) => {
            if exists == Some(false) {
                return Err(stop(Acted::precondition_failed(EXISTS, json!(true))));
            }
            issue
        }
        Err(client::Error::Status { status: 404, .. }) if exists == Some(true) => {
            return Err(stop(Acted::precondition_failed_finding_nothing(EXISTS)));
        }
        Err(e) => return Err(read_failed(e)),
    };
    if let Some(wanted) = preconditions.ticket_status() {
        let wanted =
            wanted.map_err(|e| stop(rejected(ErrorCode::InvalidPayload, e.to_string())))?;
        if !same_status(&issue.status, wanted.as_str()) {
            return Err(stop(Acted::precondition_failed(STATUS, &issue.status)));
        }
    }
    Ok(issue)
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
}
