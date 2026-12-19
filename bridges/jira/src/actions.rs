//! Actions (SPEC §12, §15.2): a comment on an issue, a move to another status, and an
//! assignment. Each one is the person's approved write, done exactly as sent, once, after its
//! preconditions hold.

use armageddon_bridge::sdk::{Acted, Ctx};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::error::Problem;
use armageddon_proto::payloads::{
    Assignee, StandardPayload, TextFormat, TicketAssign, TicketComment, TicketTransition,
};
use armageddon_proto::{ErrorCode, ErrorDetail, Link, OpaqueId, Ref};

use crate::adf;
use crate::bridge::Session;
use crate::client;
use crate::model::{Issue, Transition};
use crate::requests::Target;

const EXISTS: &str = "exists";
const STATUS: &str = "ticket_status";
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
    match Target::parse(ticket.as_str()) {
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

/// The issue, once every precondition of the action holds (SPEC §12.4).
async fn checked_issue(
    session: &Session,
    action: &ActionRequest,
    ticket: &Ref,
) -> Result<Issue, Stop> {
    let Some(key) = issue_key(ticket) else {
        return Err(stop(rejected(
            ErrorCode::InvalidPayload,
            "not a Jira issue ref",
        )));
    };
    let preconditions = &action.preconditions;
    let exists = match preconditions.exists() {
        Some(Ok(v)) => Some(v),
        Some(Err(e)) => {
            let mut detail = e.to_detail();
            detail.code = ErrorCode::InvalidPayload;
            return Err(stop(Acted::Rejected(detail)));
        }
        None => None,
    };
    let issue = match session.jira.issue(key, "status").await {
        Ok(issue) => {
            if exists == Some(false) {
                return Err(stop(Acted::precondition_failed(
                    EXISTS,
                    serde_json::json!(true),
                )));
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
        match issue.fields.status.as_ref().map(|s| s.name.as_str()) {
            Some(status) if status == wanted.as_str() => {}
            Some(status) => return Err(stop(Acted::precondition_failed(STATUS, status))),
            None => return Err(stop(Acted::precondition_failed_finding_nothing(STATUS))),
        }
    }
    Ok(issue)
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
}
