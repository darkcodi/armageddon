//! Actions (SPEC §12, §15.2, §15.4): a comment on an MR, an approval, and a thread to resolve or
//! reopen. Each one is the person's approved write, done exactly as sent, once, after its
//! preconditions hold.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use armageddon_bridge::sdk::{Acted, CheckOutcome, Ctx};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::check::CheckRequest;
use armageddon_proto::error::Problem;
use armageddon_proto::ids::CommitSha;
use armageddon_proto::payloads::{ChangeApprove, ChangeComment, Side, StandardPayload};
use armageddon_proto::{ErrorCode, ErrorDetail, Link, OpaqueId, PreconditionName, Ref};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::bridge::Session;
use crate::client::{self, Project};
use crate::model::{Discussion, FileDiff, MergeRequest, Note, VersionDetail};
use crate::requests::Target;

/// Resolves the thread of a comment, or reopens it.
pub const RESOLVE: &str = "x.gitlab.resolve";

const EXISTS: &str = "exists";
const HEAD_SHA: &str = "change_head_sha";
const GITLAB_EXISTS: &str = "gitlab.exists";
const GITLAB_HEAD_SHA: &str = "gitlab.head_sha";
const MAX_RETRY_AFTER_SECS: u64 = 3600;

/// The payload of [`RESOLVE`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolve {
    comment: Ref,
    resolved: bool,
}

/// Problems with a payload that its schema can't see: each at its path below `payload`.
pub fn check(action: &ActionRequest) -> Vec<Problem> {
    if action.kind.as_str() == RESOLVE {
        return check_resolve(&action.payload);
    }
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

fn check_resolve(payload: &Value) -> Vec<Problem> {
    let mut problems = Vec::new();
    let comment = payload.get("comment").and_then(Value::as_str);
    if !matches!(comment.and_then(Target::parse), Some(Target::Note { .. })) {
        problems.push(Problem::new("comment", "not a GitLab comment ref"));
    }
    if !payload.get("resolved").is_some_and(Value::is_boolean) {
        let message = "true resolves the thread, and false reopens it";
        problems.push(Problem::new("resolved", message));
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
    let done = match action.standard_payload() {
        Some(Ok(StandardPayload::ChangeComment(comment))) => {
            self::comment(session, action, &comment).await
        }
        Some(Ok(StandardPayload::ChangeApprove(approve))) => {
            self::approve(session, action, &approve).await
        }
        Some(Err(e)) => return rejected(ErrorCode::InvalidPayload, e.to_string()),
        None if action.kind.as_str() == RESOLVE => match Resolve::deserialize(&action.payload) {
            Ok(resolve) => self::resolve(session, action, &resolve).await,
            Err(e) => return rejected(ErrorCode::InvalidPayload, e.to_string()),
        },
        _ => return rejected(ErrorCode::UnknownKind, "not a kind of this bridge"),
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExistsSpec<'a> {
    target: Option<(&'a str, u64)>,
    exists: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeadShaSpec<'a> {
    target: Option<(&'a str, u64)>,
    sha: CommitSha,
}

fn parse_mr_ref(text: &str) -> Result<(&str, u64), String> {
    match Target::parse(text) {
        Some(Target::Mr { path, iid }) => Ok((path, iid)),
        _ => Err(format!("not a GitLab MR ref: {text}")),
    }
}

fn parse_exists(value: &Value) -> Result<ExistsSpec<'_>, String> {
    match value {
        Value::Bool(exists) => Ok(ExistsSpec {
            target: None,
            exists: *exists,
        }),
        Value::Object(obj) => {
            let target = match obj.get("change") {
                Some(v) => {
                    let text = v.as_str().ok_or_else(|| {
                        "precondition change must be a GitLab MR ref string".to_owned()
                    })?;
                    Some(parse_mr_ref(text)?)
                }
                None => None,
            };
            let exists = match obj.get("exists") {
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| "precondition exists must be a boolean".to_owned())?,
                None if target.is_some() => true,
                None => {
                    return Err(
                        "expected a boolean or {\"change\": \"<mr ref>\", \"exists\": <bool>}"
                            .to_owned(),
                    );
                }
            };
            Ok(ExistsSpec { target, exists })
        }
        _ => Err("expected a boolean or {\"change\": \"<mr ref>\", \"exists\": <bool>}".to_owned()),
    }
}

fn parse_head_sha(value: &Value) -> Result<HeadShaSpec<'_>, String> {
    match value {
        Value::String(s) => {
            let sha = CommitSha::try_from(s.as_str()).map_err(|e| e.to_string())?;
            Ok(HeadShaSpec { target: None, sha })
        }
        Value::Object(obj) => {
            let target = match obj.get("change") {
                Some(v) => {
                    let text = v.as_str().ok_or_else(|| {
                        "precondition change must be a GitLab MR ref string".to_owned()
                    })?;
                    Some(parse_mr_ref(text)?)
                }
                None => None,
            };
            let sha_text = obj
                .get("sha")
                .and_then(Value::as_str)
                .ok_or_else(|| "precondition sha must be a commit SHA string".to_owned())?;
            let sha = CommitSha::try_from(sha_text).map_err(|e| e.to_string())?;
            Ok(HeadShaSpec { target, sha })
        }
        _ => Err(
            "expected a commit SHA string or {\"change\": \"<mr ref>\", \"sha\": \"<sha>\"}"
                .to_owned(),
        ),
    }
}

async fn fetch_mr_cached<'a, 'b>(
    session: &Session,
    cache: &'b mut HashMap<(&'a str, u64), Option<MergeRequest>>,
    target: (&'a str, u64),
) -> Result<Option<&'b MergeRequest>, client::Error> {
    match cache.entry(target) {
        Entry::Occupied(entry) => Ok(entry.into_mut().as_ref()),
        Entry::Vacant(entry) => {
            let fetched = match session
                .gitlab
                .merge_request(Project::Path(target.0), target.1)
                .await
            {
                Ok(mr) => Some(mr),
                Err(client::Error::Status { status: 404, .. }) => None,
                Err(e) => return Err(e),
            };
            Ok(entry.insert(fetched).as_ref())
        }
    }
}

enum ParsedCheck<'a> {
    Exists {
        name: PreconditionName,
        target: (&'a str, u64),
        exists: bool,
    },
    HeadSha {
        name: PreconditionName,
        target: (&'a str, u64),
        sha: CommitSha,
    },
}

fn check_upstream_error(error: client::Error, ctx: &Ctx) -> CheckOutcome {
    match error {
        client::Error::Unauthorized => {
            ctx.reconfigure();
            CheckOutcome::error(ErrorCode::Unauthorized, error.to_string(), None)
        }
        client::Error::RateLimited { retry_after } => CheckOutcome::error(
            ErrorCode::RateLimited,
            error.to_string(),
            retry_after.map(|d| d.as_secs().min(MAX_RETRY_AFTER_SECS)),
        ),
        client::Error::Network(_) | client::Error::NoAnswer(_) => {
            CheckOutcome::error(ErrorCode::Unavailable, error.to_string(), None)
        }
        other => CheckOutcome::error(ErrorCode::UpstreamError, other.to_string(), None),
    }
}

/// Evaluates named preconditions without performing any write (`POST /v1/check`, SPEC §9.7).
pub async fn check_preconditions(
    session: Option<&Session>,
    req: &CheckRequest,
    ctx: &Ctx,
) -> CheckOutcome {
    if req.preconditions.is_empty() {
        return CheckOutcome::ok();
    }

    let mut exists_checks = Vec::new();
    let mut sha_checks = Vec::new();
    for (name, value) in req.preconditions.as_map() {
        let Ok(precondition) = PreconditionName::try_from(name.as_str()) else {
            return CheckOutcome::error(
                ErrorCode::InvalidPayload,
                format!("invalid precondition name {name}"),
                None,
            );
        };
        match name.as_str() {
            GITLAB_EXISTS | EXISTS => match parse_exists(value) {
                Ok(ExistsSpec {
                    target: Some(target),
                    exists,
                }) => exists_checks.push(ParsedCheck::Exists {
                    name: precondition,
                    target,
                    exists,
                }),
                Ok(ExistsSpec { target: None, .. }) => {
                    return CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("{name}: missing required \"change\" MR ref"),
                        None,
                    );
                }
                Err(why) => {
                    return CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("{name}: {why}"),
                        None,
                    );
                }
            },
            GITLAB_HEAD_SHA | HEAD_SHA => match parse_head_sha(value) {
                Ok(HeadShaSpec {
                    target: Some(target),
                    sha,
                }) => sha_checks.push(ParsedCheck::HeadSha {
                    name: precondition,
                    target,
                    sha,
                }),
                Ok(HeadShaSpec { target: None, .. }) => {
                    return CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("{name}: missing required \"change\" MR ref"),
                        None,
                    );
                }
                Err(why) => {
                    return CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("{name}: {why}"),
                        None,
                    );
                }
            },
            _ => {
                return CheckOutcome::unsupported(
                    precondition,
                    format!("GitLab bridge does not support precondition {name}"),
                );
            }
        }
    }

    let Some(session) = session else {
        return CheckOutcome::error(ErrorCode::Unavailable, "the bridge is not configured", None);
    };

    let mut fetched: HashMap<(&str, u64), Option<MergeRequest>> = HashMap::new();
    for check in exists_checks.into_iter().chain(sha_checks) {
        match check {
            ParsedCheck::Exists {
                name,
                target: (path, iid),
                exists,
            } => {
                let mr = match fetch_mr_cached(session, &mut fetched, (path, iid)).await {
                    Ok(mr) => mr,
                    Err(e) => return check_upstream_error(e, ctx),
                };
                if exists && mr.is_none() {
                    return CheckOutcome::failed(
                        name,
                        "absent",
                        Some(format!("MR {path}!{iid} was not found")),
                    );
                }
                if !exists && mr.is_some() {
                    return CheckOutcome::failed(
                        name,
                        "true",
                        Some(format!("MR {path}!{iid} already exists")),
                    );
                }
            }
            ParsedCheck::HeadSha {
                name,
                target: (path, iid),
                sha: wanted,
            } => {
                let mr = match fetch_mr_cached(session, &mut fetched, (path, iid)).await {
                    Ok(mr) => mr,
                    Err(e) => return check_upstream_error(e, ctx),
                };
                match mr {
                    None => {
                        return CheckOutcome::failed(
                            name,
                            "absent",
                            Some(format!("MR {path}!{iid} was not found")),
                        );
                    }
                    Some(mr) => match mr.sha.as_deref() {
                        Some(actual) if actual.eq_ignore_ascii_case(wanted.as_str()) => {}
                        Some(actual) => {
                            return CheckOutcome::failed(
                                name,
                                actual.to_owned(),
                                Some(format!(
                                    "MR {path}!{iid} head is {actual}, expected {wanted}"
                                )),
                            );
                        }
                        None => {
                            return CheckOutcome::failed(
                                name,
                                "none",
                                Some(format!("MR {path}!{iid} has no head commit SHA")),
                            );
                        }
                    },
                }
            }
        }
    }

    CheckOutcome::ok()
}

/// The MR, once every precondition of the action holds (SPEC §12.4).
async fn checked_mr(
    session: &Session,
    action: &ActionRequest,
    path: &str,
    iid: u64,
) -> Result<MergeRequest, Stop> {
    let mut exists_checks: Vec<(&str, ExistsSpec<'_>)> = Vec::new();
    let mut sha_checks: Vec<(&str, HeadShaSpec<'_>)> = Vec::new();
    for (name, value) in action.preconditions.as_map() {
        match name.as_str() {
            EXISTS | GITLAB_EXISTS => {
                let spec = parse_exists(value)
                    .map_err(|e| stop(rejected(ErrorCode::InvalidPayload, e)))?;
                exists_checks.push((name.as_str(), spec));
            }
            HEAD_SHA | GITLAB_HEAD_SHA => {
                let spec = parse_head_sha(value)
                    .map_err(|e| stop(rejected(ErrorCode::InvalidPayload, e)))?;
                sha_checks.push((name.as_str(), spec));
            }
            other => {
                return Err(stop(rejected(
                    ErrorCode::UnsupportedPrecondition,
                    format!("this bridge doesn't check {other}"),
                )));
            }
        }
    }

    let mr = match session.gitlab.merge_request(Project::Path(path), iid).await {
        Ok(mr) => mr,
        Err(e @ client::Error::Status { status: 404, .. }) => {
            if let Some((name, _)) = exists_checks
                .iter()
                .find(|(_, spec)| spec.target.unwrap_or((path, iid)) == (path, iid) && spec.exists)
            {
                return Err(stop(Acted::precondition_failed_finding_nothing(name)));
            }
            return Err(read_failed(e));
        }
        Err(e) => return Err(read_failed(e)),
    };

    let mut fetched: HashMap<(&str, u64), Option<MergeRequest>> = HashMap::new();
    for (name, spec) in &exists_checks {
        let target = spec.target.unwrap_or((path, iid));
        let found = if target == (path, iid) {
            true
        } else {
            fetch_mr_cached(session, &mut fetched, target)
                .await
                .map_err(read_failed)?
                .is_some()
        };
        if spec.exists && !found {
            return Err(stop(Acted::precondition_failed_finding_nothing(name)));
        }
        if !spec.exists && found {
            return Err(stop(Acted::precondition_failed(name, json!(true))));
        }
    }

    for (name, spec) in &sha_checks {
        let target = spec.target.unwrap_or((path, iid));
        let actual_sha = if target == (path, iid) {
            mr.sha.as_deref()
        } else {
            fetch_mr_cached(session, &mut fetched, target)
                .await
                .map_err(read_failed)?
                .and_then(|other| other.sha.as_deref())
        };
        match actual_sha {
            Some(sha) if sha.eq_ignore_ascii_case(spec.sha.as_str()) => {}
            Some(sha) => return Err(stop(Acted::precondition_failed(name, sha))),
            None => return Err(stop(Acted::precondition_failed_finding_nothing(name))),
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
        let thread = thread_of(session, &mr, id).await?;
        gitlab.reply(mr.project_id, iid, &thread.id, text).await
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

async fn resolve(
    session: &Session,
    action: &ActionRequest,
    resolve: &Resolve,
) -> Result<Acted, Stop> {
    let Some(Target::Note { path, iid, id }) = Target::parse(resolve.comment.as_str()) else {
        return Err(stop(rejected(
            ErrorCode::InvalidPayload,
            "not a GitLab comment ref",
        )));
    };
    let mr = checked_mr(session, action, path, iid).await?;
    let thread = thread_of(session, &mr, id).await?;
    if !thread.notes.iter().any(|n| n.resolvable) {
        let message = "GitLab can't resolve this comment: it isn't part of a thread";
        return Err(stop(Acted::Rejected(
            ErrorDetail::new(ErrorCode::InvalidPayload, message).with_field("payload.comment"),
        )));
    }
    // A thread is resolved once nothing in it is open.
    let resolved = thread.notes.iter().all(|n| n.resolved || !n.resolvable);
    if resolved == resolve.resolved {
        let state = if resolved { "resolved" } else { "open" };
        let message = format!("the thread is already {state}");
        return Err(stop(Acted::Failed(
            ErrorDetail::new(ErrorCode::Conflict, message).with_retryable(false),
        )));
    }
    session
        .gitlab
        .resolve(mr.project_id, iid, &thread.id, resolve.resolved)
        .await
        .map_err(write_failed)?;
    let note = thread.notes.iter().find(|n| n.id == id);
    let receipt = note.map(|note| note_receipt(&mr, path, note));
    Ok(Acted::succeeded(receipt.unwrap_or_default()))
}

/// The thread that holds the note. Its id is safe in an API path.
async fn thread_of(session: &Session, mr: &MergeRequest, note: u64) -> Result<Discussion, Stop> {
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
        // GitLab's ids are hex.
        Some(d) if !d.id.is_empty() && d.id.bytes().all(|b| b.is_ascii_alphanumeric()) => Ok(d),
        Some(_) => Err(stop(Acted::failed(
            ErrorCode::UpstreamError,
            "GitLab gave the thread an id the bridge can't use",
        ))),
        None => Err(stop(Acted::failed(
            ErrorCode::NotFound,
            "the comment is gone",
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
    let sha_precondition = if action.preconditions.as_map().contains_key(GITLAB_HEAD_SHA) {
        Some(GITLAB_HEAD_SHA)
    } else if action.preconditions.as_map().contains_key(HEAD_SHA) {
        Some(HEAD_SHA)
    } else {
        None
    };
    match (sha_precondition, now) {
        (Some(name), Ok(mr)) => match mr.sha {
            Some(sha) => stop(Acted::precondition_failed(name, sha)),
            None => stop(Acted::precondition_failed_finding_nothing(name)),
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

    #[test]
    fn precondition_parsers_accept_scalar_and_object_forms() {
        let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
        assert_eq!(
            parse_exists(&json!(true)).unwrap(),
            ExistsSpec {
                target: None,
                exists: true
            }
        );
        assert_eq!(
            parse_exists(&json!({"change": "gitlab:mr:pay/api!118", "exists": false})).unwrap(),
            ExistsSpec {
                target: Some(("pay/api", 118)),
                exists: false
            }
        );
        assert_eq!(
            parse_exists(&json!({"change": "gitlab:mr:pay/api!118"})).unwrap(),
            ExistsSpec {
                target: Some(("pay/api", 118)),
                exists: true
            }
        );
        assert!(parse_exists(&json!("yes")).is_err());
        assert!(parse_exists(&json!({})).is_err());
        assert!(parse_exists(&json!({"change": "jira:issue:PAY-1", "exists": true})).is_err());

        assert_eq!(
            parse_head_sha(&json!(sha)).unwrap(),
            HeadShaSpec {
                target: None,
                sha: CommitSha::try_from(sha).unwrap()
            }
        );
        assert_eq!(
            parse_head_sha(&json!({"change": "gitlab:mr:pay/api!118", "sha": sha})).unwrap(),
            HeadShaSpec {
                target: Some(("pay/api", 118)),
                sha: CommitSha::try_from(sha).unwrap()
            }
        );
        assert!(parse_head_sha(&json!("short")).is_err());
        assert!(parse_head_sha(&json!({"change": "gitlab:mr:pay/api!118"})).is_err());
        assert!(parse_head_sha(&json!(true)).is_err());
    }
}
