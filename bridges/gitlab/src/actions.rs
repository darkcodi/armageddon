//! Actions (SPEC §12, §15.2): a comment on an MR, and an approval. Each one is the person's
//! approved write, done exactly as sent, once, after its preconditions hold.

use armageddon_bridge::sdk::{Acted, Ctx};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::error::Problem;
use armageddon_proto::payloads::{ChangeApprove, ChangeComment, Side, StandardPayload};
use armageddon_proto::{ErrorCode, ErrorDetail, Link, OpaqueId, Ref};
use serde_json::{Map, Value, json};

use crate::bridge::Session;
use crate::client::{self, Project};
use crate::model::{FileDiff, MergeRequest, Note, VersionDetail};
use crate::requests::Target;

const EXISTS: &str = "exists";
const HEAD_SHA: &str = "change_head_sha";

/// Problems with a payload that its schema can't see: each at its path below `payload`.
pub fn check(action: &ActionRequest) -> Vec<Problem> {
    let Some(Ok(payload)) = action.standard_payload() else {
        return Vec::new();
    };
    match payload {
        StandardPayload::ChangeComment(comment) => check_comment(&comment),
        StandardPayload::ChangeApprove(approve) => match mr_target(&approve.change) {
            Some(_) => Vec::new(),
            None => vec![not_an_mr()],
        },
        _ => Vec::new(),
    }
}

fn check_comment(comment: &ChangeComment) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mr = mr_target(&comment.change);
    if mr.is_none() {
        problems.push(not_an_mr());
    }
    if comment.text.as_str().trim().is_empty() {
        problems.push(Problem::new("text", "GitLab takes no empty comment"));
    }
    if let Some(reply_to) = &comment.in_reply_to {
        match (Target::parse(reply_to.as_str()), mr) {
            (Some(Target::Note { path, iid, .. }), Some((mr_path, mr_iid)))
                if path == mr_path && iid == mr_iid => {}
            (Some(Target::Note { .. }), _) => {
                problems.push(Problem::new("in_reply_to", "a comment of another MR"));
            }
            _ => problems.push(Problem::new("in_reply_to", "not a GitLab comment ref")),
        }
        if comment.position.is_some() {
            let message = "a reply goes on the line of its thread, so it takes no position";
            problems.push(Problem::new("position", message));
        }
    }
    problems
}

fn mr_target(change: &Ref) -> Option<(&str, u64)> {
    match Target::parse(change.as_str()) {
        Some(Target::Mr { path, iid }) => Some((path, iid)),
        _ => None,
    }
}

fn not_an_mr() -> Problem {
    Problem::new("change", "not a GitLab MR ref")
}

/// Performs one action. The SDK performs `test.echo`, and checked the kind and the payload.
pub async fn act(session: &Session, action: &ActionRequest, ctx: &Ctx) -> Acted {
    let payload = match action.standard_payload() {
        Some(Ok(payload)) => payload,
        Some(Err(e)) => return rejected(ErrorCode::InvalidPayload, e.to_string()),
        None => return rejected(ErrorCode::UnknownKind, "not a kind of this bridge"),
    };
    let done = match payload {
        StandardPayload::ChangeComment(comment) => self::comment(session, action, &comment).await,
        StandardPayload::ChangeApprove(approve) => self::approve(session, action, &approve).await,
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
    let failed = |code, message: String, retryable| {
        stop(Acted::Failed(
            ErrorDetail::new(code, message).with_retryable(retryable),
        ))
    };
    match error {
        client::Error::NoAnswer(why) => stop(Acted::unknown(format!(
            "GitLab did not answer, so the write may have happened: {why}"
        ))),
        client::Error::Status { status, .. } if status >= 500 => stop(Acted::unknown(format!(
            "GitLab answered HTTP {status}, so the write may have happened"
        ))),
        client::Error::Status { status: 403, .. } => failed(
            ErrorCode::UpstreamError,
            "GitLab refused the write (HTTP 403): the token needs the api scope, \
             or the account may not do this"
                .to_owned(),
            false,
        ),
        client::Error::Status { status, .. } => failed(
            ErrorCode::UpstreamError,
            format!("GitLab refused the write (HTTP {status})"),
            false,
        ),
        // The write went through, and only its answer can't be read: done.
        client::Error::Decode { .. } => stop(Acted::succeeded(Receipt::default())),
        other => read_failed(other),
    }
}

/// The MR, once every precondition of the action holds (SPEC §12.4).
async fn checked_mr(
    session: &Session,
    action: &ActionRequest,
    path: &str,
    iid: u64,
) -> Result<MergeRequest, Stop> {
    let preconditions = &action.preconditions;
    let exists = match preconditions.exists() {
        Some(Ok(v)) => Some(v),
        Some(Err(e)) => return Err(stop(rejected(ErrorCode::InvalidPayload, e.to_string()))),
        None => None,
    };
    let mr = match session.gitlab.merge_request(Project::Path(path), iid).await {
        Ok(mr) => mr,
        Err(client::Error::Status { status: 404, .. }) if exists == Some(true) => {
            return Err(stop(Acted::precondition_failed_finding_nothing(EXISTS)));
        }
        Err(e) => return Err(read_failed(e)),
    };
    if exists == Some(false) {
        return Err(stop(Acted::precondition_failed(EXISTS, json!(true))));
    }
    if let Some(wanted) = preconditions.change_head_sha() {
        let wanted =
            wanted.map_err(|e| stop(rejected(ErrorCode::InvalidPayload, e.to_string())))?;
        match mr.sha.as_deref() {
            Some(sha) if sha.eq_ignore_ascii_case(wanted.as_str()) => {}
            Some(sha) => return Err(stop(Acted::precondition_failed(HEAD_SHA, sha))),
            None => return Err(stop(Acted::precondition_failed_finding_nothing(HEAD_SHA))),
        }
    }
    Ok(mr)
}

async fn comment(
    session: &Session,
    action: &ActionRequest,
    comment: &ChangeComment,
) -> Result<Acted, Stop> {
    let Some((path, iid)) = mr_target(&comment.change) else {
        return Err(stop(rejected(
            ErrorCode::InvalidPayload,
            "not a GitLab MR ref",
        )));
    };
    let mr = checked_mr(session, action, path, iid).await?;
    let gitlab = &session.gitlab;
    let text = comment.text.as_str();
    let note = if let Some(reply_to) = &comment.in_reply_to {
        let Some(Target::Note { id, .. }) = Target::parse(reply_to.as_str()) else {
            return Err(stop(rejected(
                ErrorCode::InvalidPayload,
                "not a GitLab comment ref",
            )));
        };
        let discussion = thread_of(session, &mr, id).await?;
        gitlab.reply(mr.project_id, iid, &discussion, text).await
    } else if let Some(position) = &comment.position {
        let line = position.line.get();
        let thread = inline_thread(
            session,
            &mr,
            text,
            position.path.as_str(),
            position.side,
            line,
        )
        .await?;
        gitlab
            .start_thread(mr.project_id, iid, &thread)
            .await
            .and_then(|discussion| {
                discussion
                    .notes
                    .into_iter()
                    .next()
                    .ok_or(client::Error::Decode {
                        path: "discussions".to_owned(),
                        why: "the new thread has no note".to_owned(),
                    })
            })
    } else {
        gitlab.add_note(mr.project_id, iid, text).await
    };
    let note = note.map_err(write_failed)?;
    Ok(Acted::succeeded(note_receipt(&mr, path, &note)))
}

/// GitLab's id of the thread that holds the note.
async fn thread_of(session: &Session, mr: &MergeRequest, note: u64) -> Result<String, Stop> {
    let discussions = session
        .gitlab
        .discussions(mr.project_id, mr.iid)
        .await
        .map_err(read_failed)?;
    let found = discussions
        .items
        .into_iter()
        .find(|d| d.notes.iter().any(|n| n.id == note));
    match found {
        // The id goes into an API path: GitLab's ids are hex.
        Some(d) if !d.id.is_empty() && d.id.bytes().all(|b| b.is_ascii_alphanumeric()) => Ok(d.id),
        Some(_) => Err(stop(Acted::failed(
            ErrorCode::UpstreamError,
            "GitLab gave the thread an id the bridge can't use",
        ))),
        None => Err(stop(Acted::failed(
            ErrorCode::NotFound,
            "the comment to reply to is gone",
        ))),
    }
}

/// The body of a new thread on one line of the newest diff.
async fn inline_thread(
    session: &Session,
    mr: &MergeRequest,
    text: &str,
    path: &str,
    side: Side,
    line: u32,
) -> Result<Value, Stop> {
    let gitlab = &session.gitlab;
    let versions = gitlab
        .versions(mr.project_id, mr.iid)
        .await
        .map_err(read_failed)?;
    let Some(newest) = versions.items.iter().map(|v| v.id).max() else {
        return Err(stop(Acted::failed(
            ErrorCode::NotFound,
            "the MR has no diff yet",
        )));
    };
    let version = gitlab
        .version(mr.project_id, mr.iid, newest)
        .await
        .map_err(read_failed)?;
    if mr.sha.as_deref() != Some(version.head_commit_sha.as_str()) {
        let message = "GitLab has not made the diff of the newest push yet";
        return Err(stop(Acted::Failed(
            ErrorDetail::new(ErrorCode::Unavailable, message).with_retryable(true),
        )));
    }
    let Some(file) = file_on(&version, path, side) else {
        return Err(stop(Acted::Rejected(
            ErrorDetail::new(
                ErrorCode::InvalidPayload,
                format!("{path} is not in the MR's diff"),
            )
            .with_field("payload.position.path"),
        )));
    };
    Ok(position_body(
        &version,
        file,
        text,
        diff_lines(&file.diff, side, line),
    ))
}

fn file_on<'a>(version: &'a VersionDetail, path: &str, side: Side) -> Option<&'a FileDiff> {
    version.diffs.iter().find(|f| match side {
        Side::New => f.new_path == path && !f.deleted_file,
        Side::Old => f.old_path == path && !f.new_file,
    })
}

fn position_body(
    version: &VersionDetail,
    file: &FileDiff,
    text: &str,
    (old_line, new_line): (Option<u32>, Option<u32>),
) -> Value {
    let mut position = Map::new();
    position.insert("position_type".into(), json!("text"));
    position.insert("base_sha".into(), json!(version.base_commit_sha));
    position.insert("start_sha".into(), json!(version.start_commit_sha));
    position.insert("head_sha".into(), json!(version.head_commit_sha));
    position.insert("old_path".into(), json!(file.old_path));
    position.insert("new_path".into(), json!(file.new_path));
    if let Some(old) = old_line {
        position.insert("old_line".into(), json!(old));
    }
    if let Some(new) = new_line {
        position.insert("new_line".into(), json!(new));
    }
    json!({ "body": text, "position": position })
}

/// GitLab's `(old_line, new_line)` for a line of a file's diff. A line that is the same on
/// both sides needs both numbers, or GitLab refuses the position.
fn diff_lines(diff: &str, side: Side, line: u32) -> (Option<u32>, Option<u32>) {
    let at = i64::from(line);
    // The numbers the next line has on each side.
    let (mut old, mut new) = (1_i64, 1_i64);
    let mut in_hunk = false;
    let both = |old: i64, new: i64| {
        let number = |n: i64| u32::try_from(n).ok().filter(|n| *n > 0);
        (number(old), number(new))
    };
    // A line outside every hunk: the same on both sides, moved by the lines added so far.
    let outside = |old: i64, new: i64| match side {
        Side::New => both(at - (new - old), at),
        Side::Old => both(at, at + (new - old)),
    };
    for text in diff.lines() {
        if let Some(header) = text.strip_prefix("@@ ") {
            let Some((old_start, new_start)) = hunk_starts(header) else {
                continue;
            };
            let next = match side {
                Side::New => new_start,
                Side::Old => old_start,
            };
            if at < next {
                return outside(old, new);
            }
            (old, new) = (old_start, new_start);
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        match text.as_bytes().first() {
            Some(b'+') => {
                if side == Side::New && new == at {
                    return both(0, at);
                }
                new += 1;
            }
            Some(b'-') => {
                if side == Side::Old && old == at {
                    return both(at, 0);
                }
                old += 1;
            }
            Some(b'\\') => {}
            _ => {
                let here = match side {
                    Side::New => new,
                    Side::Old => old,
                };
                if here == at {
                    return both(old, new);
                }
                old += 1;
                new += 1;
            }
        }
    }
    outside(old, new)
}

/// The first line of each side in `-a,b +c,d @@`. A side with no lines starts after `a`.
fn hunk_starts(header: &str) -> Option<(i64, i64)> {
    let mut parts = header.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let start = |range: &str| -> Option<i64> {
        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
        let start: i64 = start.parse().ok()?;
        let count: i64 = count.parse().ok()?;
        Some(if count == 0 { start + 1 } else { start })
    };
    Some((start(old)?, start(new)?))
}

fn note_receipt(mr: &MergeRequest, path: &str, note: &Note) -> Receipt {
    let full = mr
        .references
        .full
        .as_deref()
        .and_then(|f| f.rsplit_once('!'))
        .map_or(path, |(p, _)| p);
    Receipt {
        external_id: OpaqueId::try_from(note.id.to_string()).ok(),
        r#ref: Ref::try_from(format!("gitlab:note:{full}!{}:{}", mr.iid, note.id)).ok(),
        url: Link::try_from(format!("{}#note_{}", mr.web_url, note.id)).ok(),
    }
}

async fn approve(
    session: &Session,
    action: &ActionRequest,
    approve: &ChangeApprove,
) -> Result<Acted, Stop> {
    let Some((path, iid)) = mr_target(&approve.change) else {
        return Err(stop(rejected(
            ErrorCode::InvalidPayload,
            "not a GitLab MR ref",
        )));
    };
    let mr = checked_mr(session, action, path, iid).await?;
    let gitlab = &session.gitlab;
    // GitLab answers 401 to a second approval, which reads as a refused token.
    match gitlab.approvals(mr.project_id, iid).await {
        Ok(approvals)
            if approvals
                .approved_by
                .iter()
                .any(|a| a.user.id == session.me.id) =>
        {
            return Err(stop(Acted::Failed(
                ErrorDetail::new(ErrorCode::Conflict, "you already approved this MR")
                    .with_retryable(false),
            )));
        }
        Ok(_) | Err(client::Error::Status { .. } | client::Error::Decode { .. }) => {}
        Err(e) => return Err(read_failed(e)),
    }
    let Some(sha) = mr.sha.as_deref() else {
        return Err(stop(Acted::failed(
            ErrorCode::UpstreamError,
            "GitLab gave no head commit for the MR",
        )));
    };
    match gitlab.approve(mr.project_id, iid, sha).await {
        Ok(()) | Err(client::Error::Decode { .. }) => {}
        Err(client::Error::Status { status: 409, .. }) => {
            return Err(head_moved(session, action, path, iid).await);
        }
        Err(client::Error::Unauthorized) => {
            return Err(stop(Acted::Failed(
                ErrorDetail::new(
                    ErrorCode::UpstreamError,
                    "GitLab refused the approval: the account may not approve this MR",
                )
                .with_retryable(false),
            )));
        }
        Err(e) => return Err(write_failed(e)),
    }
    Ok(Acted::succeeded(Receipt {
        external_id: None,
        r#ref: Ref::try_from(format!("gitlab:mr:{path}!{iid}")).ok(),
        url: Link::try_from(mr.web_url.clone()).ok(),
    }))
}

/// A push came between the read and the approval, and GitLab approved nothing.
async fn head_moved(session: &Session, action: &ActionRequest, path: &str, iid: u64) -> Stop {
    let now = session.gitlab.merge_request(Project::Path(path), iid).await;
    match (action.preconditions.change_head_sha(), now) {
        (Some(_), Ok(mr)) => match mr.sha {
            Some(sha) => stop(Acted::precondition_failed(HEAD_SHA, sha)),
            None => stop(Acted::precondition_failed_finding_nothing(HEAD_SHA)),
        },
        _ => stop(Acted::Failed(
            ErrorDetail::new(
                ErrorCode::Conflict,
                "the MR got a new push: nothing was approved",
            )
            .with_retryable(true),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "--- a/src/x.rs\n+++ b/src/x.rs\n\
        @@ -3,4 +3,5 @@ fn main() {\n a\n-b\n+B\n+C\n c\n d\n\
        @@ -20,2 +20,0 @@\n-y\n-z\n";

    #[test]
    fn diff_lines_give_both_numbers_where_a_line_is_on_both_sides() {
        let new = |line| diff_lines(DIFF, Side::New, line);
        let old = |line| diff_lines(DIFF, Side::Old, line);
        assert_eq!(new(1), (Some(1), Some(1)));
        assert_eq!(new(3), (Some(3), Some(3)));
        assert_eq!(new(4), (None, Some(4)));
        assert_eq!(new(5), (None, Some(5)));
        assert_eq!(new(6), (Some(5), Some(6)));
        assert_eq!(new(10), (Some(9), Some(10)));
        assert_eq!(old(4), (Some(4), None));
        assert_eq!(old(5), (Some(5), Some(6)));
        assert_eq!(old(20), (Some(20), None));
        assert_eq!(old(21), (Some(21), None));
        assert_eq!(old(25), (Some(25), Some(24)));
        assert_eq!(new(30), (Some(31), Some(30)));
    }

    #[test]
    fn a_new_file_and_an_empty_diff() {
        let added = "@@ -0,0 +1,2 @@\n+a\n+b\n";
        assert_eq!(diff_lines(added, Side::New, 2), (None, Some(2)));
        assert_eq!(diff_lines("", Side::New, 7), (Some(7), Some(7)));
    }
}
