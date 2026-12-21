//! Requests (SPEC §13.4): an MR or a pipeline as it is now, an MR's diff and threads, and MR
//! search. Each one only reads.

use armageddon_bridge::sdk::{Answered, Ctx, Level};
use armageddon_proto::ErrorCode;
use armageddon_proto::error::Problem;
use armageddon_proto::limits::{MAX_MESSAGE_CHARS, MAX_RESULT_BYTES, MAX_TEXT_BYTES};
use armageddon_proto::requests::{
    ChangeDiffResult, ObjectResult, RefParams, RequestCall, SearchParams, StandardParams,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::bridge::{MINE, PROJECT_PREFIX, REVIEWS, Session};
use crate::client::{self, MrFilter, Project};
use crate::events::{self, Found, MrView, Origin};
use crate::model::FileDiff;
use crate::settings;

const MAX_QUERY_CHARS: usize = 200;
const MAX_SEARCH: u32 = 100;
const DEFAULT_SEARCH: u32 = 50;

/// What a GitLab ref names, as far as requests read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Mr {
        path: &'a str,
        iid: u64,
    },
    /// A comment in an MR. Its conversation is the MR's.
    Note {
        path: &'a str,
        iid: u64,
        id: u64,
    },
    Pipeline {
        path: &'a str,
        id: u64,
    },
}

impl<'a> Target<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        let (kind, rest) = text.strip_prefix("gitlab:")?.split_once(':')?;
        let target = match kind {
            "mr" => {
                let (path, iid) = rest.rsplit_once('!')?;
                Self::Mr {
                    path,
                    iid: number(iid)?,
                }
            }
            "note" => {
                let (path, rest) = rest.rsplit_once('!')?;
                let (iid, id) = rest.split_once(':')?;
                Self::Note {
                    path,
                    iid: number(iid)?,
                    id: number(id)?,
                }
            }
            "pipeline" => {
                let (path, id) = rest.rsplit_once('#')?;
                Self::Pipeline {
                    path,
                    id: number(id)?,
                }
            }
            _ => return None,
        };
        settings::is_project_path(target.path()).then_some(target)
    }

    fn path(self) -> &'a str {
        match self {
            Self::Mr { path, .. } | Self::Note { path, .. } | Self::Pipeline { path, .. } => path,
        }
    }
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Problems with a request's params that its schema can't see (SPEC §9.6).
pub fn check(call: &RequestCall, session: Option<&Session>) -> Vec<Problem> {
    let Some(Ok(params)) = call.standard_params() else {
        return Vec::new();
    };
    match params {
        StandardParams::Object(params) => check_ref(&params, OBJECT),
        StandardParams::ChangeDiff(params) => check_ref(&params, CHANGE),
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
    what: "an MR or a pipeline",
    fits: |t| matches!(t, Target::Mr { .. } | Target::Pipeline { .. }),
};
const CHANGE: Takes = Takes {
    what: "an MR",
    fits: |t| matches!(t, Target::Mr { .. }),
};
const THREAD: Takes = Takes {
    what: "an MR or a comment",
    fits: |t| matches!(t, Target::Mr { .. } | Target::Note { .. }),
};

impl Takes {
    fn target<'a>(&self, params: &'a RefParams) -> Option<Target<'a>> {
        Target::parse(params.r#ref.as_str()).filter(|t| (self.fits)(*t))
    }

    fn problem(&self) -> Problem {
        Problem::new("ref", format!("not a GitLab ref to {}", self.what))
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
    match scope {
        MINE | REVIEWS => true,
        other => other
            .strip_prefix(PROJECT_PREFIX)
            .is_some_and(|project| match session {
                Some(session) => session.config.projects.iter().any(|p| p == project),
                None => settings::is_project_path(project),
            }),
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
        StandardParams::ChangeDiff(params) => change_diff(session, &params).await,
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
        client::Error::Status { status: 404, .. } => ErrorCode::NotFound,
        _ => ErrorCode::UpstreamError,
    };
    let message = error.to_string();
    Answered::failed(code, cut_chars(&message, MAX_MESSAGE_CHARS))
}

fn cut_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

async fn object(
    session: &Session,
    params: &RefParams,
    origin: Origin<'_>,
) -> Result<Answered, client::Error> {
    match OBJECT.target(params) {
        Some(Target::Mr { path, iid }) => mr_object(session, params, path, iid, origin).await,
        Some(Target::Pipeline { path, id }) => pipeline_object(session, params, path, id).await,
        _ => Ok(OBJECT.refused()),
    }
}

async fn mr_object(
    session: &Session,
    params: &RefParams,
    path: &str,
    iid: u64,
    origin: Origin<'_>,
) -> Result<Answered, client::Error> {
    let gitlab = &session.gitlab;
    let mr = gitlab.merge_request(Project::Path(path), iid).await?;
    let view = MrView::read(&mr, &session.me, path, origin);
    let mut fields = view.fields();
    if let Some(head) = &mr.head_pipeline {
        fields.insert("pipeline_status".into(), json!(head.status));
        if head.status == "failed" {
            let jobs = failed_jobs(session, mr.project_id.into(), head.id).await?;
            fields.insert("failed_jobs".into(), json!(jobs));
        }
    }
    // GitLab may not offer approvals on this tier or project: the MR is still worth reading.
    match gitlab.approvals(mr.project_id, iid).await {
        Ok(approvals) => {
            let by: Vec<&str> = approvals
                .approved_by
                .iter()
                .map(|a| a.user.username.as_str())
                .collect();
            fields.insert("approvals".into(), json!(by.len()));
            fields.insert("approved_by".into(), json!(by));
            if let Some(required) = approvals.approvals_required {
                fields.insert("approvals_required".into(), json!(required));
            }
        }
        Err(client::Error::Status { .. } | client::Error::Decode { .. }) => {}
        Err(e) => return Err(e),
    }
    let text = mr.description.as_deref().filter(|d| !d.is_empty());
    Ok(object_result(json!({
        "ref": params.r#ref,
        "title": mr.title,
        "url": mr.web_url,
        "text": text.map(|t| events::cut(t, MAX_TEXT_BYTES)),
        "text_format": text.map(|_| "markdown"),
        "fields": bounded(fields),
    })))
}

async fn pipeline_object(
    session: &Session,
    params: &RefParams,
    path: &str,
    id: u64,
) -> Result<Answered, client::Error> {
    let project = Project::Path(path);
    let pipeline = session.gitlab.pipeline(project, id).await?;
    let jobs = if pipeline.status == "failed" {
        failed_jobs(session, project, id).await?
    } else {
        Vec::new()
    };
    let mut fields = Map::new();
    fields.insert("status".into(), json!(pipeline.status));
    fields.insert("pipeline_status".into(), json!(pipeline.status));
    fields.insert("ref".into(), json!(pipeline.git_ref));
    fields.insert("sha".into(), json!(pipeline.sha));
    fields.insert("failed_jobs".into(), json!(jobs));
    if let Some(finished) = &pipeline.finished_at {
        fields.insert("finished_at".into(), json!(finished));
    }
    Ok(object_result(json!({
        "ref": params.r#ref,
        "title": format!("Pipeline #{}", pipeline.id),
        "url": pipeline.web_url,
        "fields": bounded(fields),
    })))
}

/// The names of the failed jobs, sorted and unique, as the scan gives them.
pub async fn failed_jobs(
    session: &Session,
    project: Project<'_>,
    pipeline: u64,
) -> Result<Vec<String>, client::Error> {
    let failed = session.gitlab.failed_jobs(project, pipeline).await?;
    let mut jobs: Vec<String> = failed.items.into_iter().map(|j| j.name).collect();
    jobs.sort();
    jobs.dedup();
    Ok(jobs)
}

fn bounded(fields: Map<String, Value>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key, events::bounded(value)))
            .collect(),
    )
}

fn object_result(value: Value) -> Answered {
    match checked::<ObjectResult>(value) {
        Ok(object) => Answered::object(&object),
        Err(failed) => failed,
    }
}

/// The result read as its protocol type, so a bad value fails here and not at the daemon.
fn checked<T: DeserializeOwned>(value: Value) -> Result<T, Answered> {
    serde_json::from_value(value).map_err(|e| {
        let message = format!("GitLab gave a value the protocol does not allow: {e}");
        Answered::failed(
            ErrorCode::UpstreamError,
            cut_chars(&message, MAX_MESSAGE_CHARS),
        )
    })
}

async fn change_diff(session: &Session, params: &RefParams) -> Result<Answered, client::Error> {
    let Some(Target::Mr { path, iid }) = CHANGE.target(params) else {
        return Ok(CHANGE.refused());
    };
    let gitlab = &session.gitlab;
    let mr = gitlab.merge_request(Project::Path(path), iid).await?;
    let versions = gitlab.versions(mr.project_id, iid).await?;
    let Some(newest) = versions.items.iter().map(|v| v.id).max() else {
        return Ok(Answered::failed(
            ErrorCode::NotFound,
            "the MR has no diff yet",
        ));
    };
    // One version holds a head, a base and the files that belong together.
    let version = gitlab.version(mr.project_id, iid, newest).await?;
    let files: Vec<Value> = version.diffs.iter().map(diff_file).collect();
    let value = json!({
        "head_sha": version.head_commit_sha,
        "base_sha": version.base_commit_sha,
        "files": files,
    });
    if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > MAX_RESULT_BYTES) {
        let message = format!("the diff is over {} MiB", MAX_RESULT_BYTES >> 20);
        return Ok(Answered::failed(ErrorCode::TooLarge, message));
    }
    Ok(match checked::<ChangeDiffResult>(value) {
        Ok(diff) => Answered::change_diff(&diff),
        Err(failed) => failed,
    })
}

fn diff_file(file: &FileDiff) -> Value {
    let (status, path) = if file.new_file {
        ("added", &file.new_path)
    } else if file.deleted_file {
        ("deleted", &file.old_path)
    } else if file.renamed_file {
        ("renamed", &file.new_path)
    } else {
        ("modified", &file.new_path)
    };
    json!({
        "path": path,
        "old_path": file.renamed_file.then_some(&file.old_path),
        "status": status,
        "diff": file.diff,
    })
}

async fn thread(
    session: &Session,
    params: &RefParams,
    origin: Origin<'_>,
    ctx: &Ctx,
) -> Result<Answered, client::Error> {
    let (path, iid) = match THREAD.target(params) {
        Some(Target::Mr { path, iid } | Target::Note { path, iid, .. }) => (path, iid),
        _ => return Ok(THREAD.refused()),
    };
    let Some(window) = events::all_time() else {
        return Ok(Answered::failed(
            ErrorCode::Internal,
            "no window for all time",
        ));
    };
    let gitlab = &session.gitlab;
    let mr = gitlab.merge_request(Project::Path(path), iid).await?;
    let discussions = gitlab.discussions(mr.project_id, iid).await?;
    let versions = gitlab.versions(mr.project_id, iid).await?;
    let view = MrView::read(&mr, &session.me, path, origin);
    let mut found = Found::default();
    events::mr_events(&view, window, &mut found);
    events::discussion_events(&view, &discussions.items, window, &mut found);
    if !discussions.complete {
        found.problems.push(format!(
            "{} has more threads than one answer holds",
            view.mr_ref()
        ));
    }
    if versions.complete {
        events::version_events(
            &view,
            &versions.items,
            &discussions.items,
            window,
            &mut found,
        );
    } else {
        found.problems.push(format!(
            "{} has more pushes than one answer holds",
            view.mr_ref()
        ));
    }
    Ok(events_answer(found, "thread", ctx))
}

async fn search(
    session: &Session,
    params: &SearchParams,
    origin: Origin<'_>,
    ctx: &Ctx,
) -> Result<Answered, client::Error> {
    let me = session.me.id;
    let filter = match params.scope.as_ref().map(|s| s.as_str()) {
        None => None,
        Some(MINE) => Some(MrFilter::Author(me)),
        Some(REVIEWS) => Some(MrFilter::Reviewer(me)),
        Some(other) => match other.strip_prefix(PROJECT_PREFIX) {
            Some(project) => Some(MrFilter::Project(project)),
            None => {
                return Ok(Answered::failed(
                    ErrorCode::InvalidParams,
                    "not a scope of this bridge",
                ));
            }
        },
    };
    let limit = params.limit.unwrap_or(DEFAULT_SEARCH).clamp(1, MAX_SEARCH);
    let query = params.query.trim();
    let mrs = session
        .gitlab
        .search_merge_requests(filter, query, limit)
        .await?;
    let mut found = Found::default();
    for mr in &mrs {
        match MrView::new(mr, &session.me, origin) {
            Some(view) => events::opened_event(&view, &mut found),
            None => found
                .problems
                .push(format!("MR !{} has no project path", mr.iid)),
        }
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
            Target::parse("gitlab:mr:pay/api!118"),
            Some(Target::Mr {
                path: "pay/api",
                iid: 118
            })
        );
        assert_eq!(
            Target::parse("gitlab:note:grp/sub/api!7:901"),
            Some(Target::Note {
                path: "grp/sub/api",
                iid: 7,
                id: 901
            })
        );
        assert_eq!(
            Target::parse("gitlab:pipeline:pay/api#77"),
            Some(Target::Pipeline {
                path: "pay/api",
                id: 77
            })
        );
        for bad in [
            "gitlab:mr:pay/api!x",
            "gitlab:mr:pay/api!",
            "gitlab:mr:api!1",
            "gitlab:mr:pay/..!1",
            "gitlab:mr:pay/a%2Fb!1",
            "gitlab:note:pay/api!7",
            "gitlab:commit:pay/api@abc",
            "jira:issue:PAY-1",
        ] {
            assert_eq!(Target::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn failed_truncates_multibyte_messages_by_character_count() {
        // "GitLab can't be reached: " is 25 ASCII chars; add 225 'é' (2 bytes each)
        // for 250 chars total (475 bytes > 300 bytes, < 300 chars).
        let short_err = client::Error::Network("é".repeat(225));
        let expected_short = short_err.to_string();
        assert_eq!(expected_short.chars().count(), 250);
        assert!(expected_short.len() > MAX_MESSAGE_CHARS);
        match failed(&short_err) {
            Answered::Failed(detail) => {
                assert_eq!(detail.message, expected_short);
                assert_eq!(detail.message.chars().count(), 250);
            }
            other => panic!("expected Failed, got {other:?}"),
        }

        // 25 ASCII chars + 325 'é' = 350 chars (675 bytes) -> truncated to 300 chars.
        let long_err = client::Error::Network("é".repeat(325));
        let full_long = long_err.to_string();
        assert_eq!(full_long.chars().count(), 350);
        match failed(&long_err) {
            Answered::Failed(detail) => {
                assert_eq!(detail.message.chars().count(), MAX_MESSAGE_CHARS);
                let expected: String = full_long.chars().take(MAX_MESSAGE_CHARS).collect();
                assert_eq!(detail.message, expected);
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }
}
