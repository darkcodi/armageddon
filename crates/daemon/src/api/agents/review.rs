//! Only the two Decide calls may return directories. No directory or storage
//! diagnostic belongs in an API error, a log, or a request to a bridge.

use std::time::Duration;

use armageddon_core::store::{CallError, Mode, Store};
use armageddon_proto::local_api::agents::review::{
    ApplyReviewProject, GetReviewProjects, ReviewDirectory, ReviewProjectChange, ReviewProjects,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode as Code};
use armageddon_proto::{BridgeId, Hello, Ref};
use serde_json::Value;

use super::Ctx;
use crate::executor::facts_match;
use crate::links::Links;
use crate::registry::Bridge;

fn internal() -> ApiError {
    ApiError::new(Code::Internal, "Could not access review project settings.")
}

fn unavailable() -> CallError {
    CallError::Refused(ApiError::new(
        Code::Unavailable,
        "Wait for the bridge to reconnect.",
    ))
}

fn encode(view: ReviewProjects) -> Result<Value, ApiError> {
    serde_json::to_value(view).map_err(|_| internal())
}

pub(super) async fn get(ctx: &Ctx, p: GetReviewProjects) -> Result<Value, ApiError> {
    let view = checked(ctx, p.bridge.clone(), None, move |s| s.review_projects(&p)).await?;
    encode(view)
}

pub(super) async fn apply(ctx: &Ctx, p: ApplyReviewProject) -> Result<Value, ApiError> {
    p.check().map_err(super::invalid)?;
    let repository = match &p.change {
        ReviewProjectChange::Connect { directory, .. } => {
            // Check authority before inspecting the directory, release the id
            // lock during I/O, then check again in the job that commits.
            checked(ctx, p.bridge.clone(), Some(p.clone()), |_| Ok(())).await?;
            Some(inspect(ctx, directory.clone()).await?)
        }
        ReviewProjectChange::Disconnect { .. } => None,
    };
    let timer = ctx.timer.clone();
    let links = ctx.registry.links().clone();
    let view = checked(ctx, p.bridge.clone(), Some(p.clone()), move |s| {
        let view = s.apply_review_project(&p, repository, timer.now())?;
        if matches!(p.change, ReviewProjectChange::Disconnect { .. }) {
            links.review_binding_changed();
        }
        Ok(view)
    })
    .await?;
    encode(view)
}

async fn inspect(ctx: &Ctx, directory: ReviewDirectory) -> Result<[u8; 32], ApiError> {
    let busy = || {
        ApiError::new(
            Code::Unavailable,
            "Could not finish checking the repository.",
        )
    };
    let permit = ctx
        .review_checks
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())?;
    // A slow filesystem can outlive the waiter. Keep the permit with the
    // blocking work so a timeout cannot admit more unbounded checks.
    let job = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        armageddon_agents::git::review::repository(&directory)
    });
    tokio::time::timeout(Duration::from_secs(5), job)
        .await
        .map_err(|_| busy())?
        .map_err(|_| busy())?
        .map_err(|_| {
            ApiError::invalid_params(
                Some("change.directory".into()),
                "Choose a local bare repository with its own object store.",
            )
        })
}

async fn checked<T: Send + 'static>(
    ctx: &Ctx,
    id: BridgeId,
    edit: Option<ApplyReviewProject>,
    job: impl FnOnce(&mut Store) -> Result<T, CallError> + Send + 'static,
) -> Result<T, ApiError> {
    let registry = ctx.registry.clone();
    let guard = registry.review_guard(&id).await;
    ctx.store
        .call(move |s| {
            // Even if the caller goes away, keep registration edits serialized
            // through the end of the writer job. Never retain a link lock here.
            let bridge = guard.as_ref().and_then(|_| registry.get(&id));
            Ok(
                published(s, registry.links(), bridge.as_ref(), edit.as_ref())
                    .and_then(|()| job(s)),
            )
        })
        .await
        .map_err(|_| internal())?
        .map_err(|e| match e {
            CallError::Refused(e) => e,
            CallError::Store(_) | CallError::Random(_) => internal(),
        })
}

fn published(
    s: &Store,
    links: &Links,
    bridge: Option<&Bridge>,
    edit: Option<&ApplyReviewProject>,
) -> Result<(), CallError> {
    if let Some(p) = edit
        && s.autonomy()?.revision.as_ref() != Some(&p.revision)
    {
        return Err(CallError::Refused(ApiError::new(
            Code::Conflict,
            "Review project settings changed. Read them again.",
        )));
    }
    // As in core, an edit against a removed registration is stale first.
    let bridge = bridge
        .ok_or_else(|| CallError::Refused(ApiError::new(Code::NotFound, "No such bridge.")))?;
    let reg = &bridge.registration;
    let id = &reg.id;
    if reg.removing || !s.bridges()?.iter().any(|r| r == reg) {
        return Err(unavailable());
    }
    let project = edit.and_then(|p| match &p.change {
        ReviewProjectChange::Connect { project, .. } => Some(project),
        ReviewProjectChange::Disconnect { .. } => None,
    });
    let known = if project.is_some() {
        if bridge.error.is_some() {
            return Err(unavailable());
        }
        Some(links.review_hello(reg).ok_or_else(unavailable)?)
    } else {
        links.known(id)
    };
    let row = s.hellos()?.into_iter().find(|row| &row.bridge == id);
    match (known, row) {
        (None, None) => Ok(()),
        (Some(k), Some(row)) if facts_match(&k, &row) && k.base_url == row.hello.base_url => {
            if let Mode::Url(url) = &reg.mode
                && url.endpoint("") != k.base_url.endpoint("")
            {
                return Err(unavailable());
            }
            if let Some(project) = project {
                require_support(&row.hello, project)?;
            }
            Ok(())
        }
        _ => Err(unavailable()),
    }
}

// Check the declaration before filesystem access. Core enforces the same
// requirements in the transaction that records the mapping.
fn require_support(hello: &Hello, project: &Ref) -> Result<(), CallError> {
    if hello.system.as_str() != project.system() {
        return Err(CallError::Refused(ApiError::invalid_params(
            Some("change.project".into()),
            "Expected a project in the bridge's system.",
        )));
    }
    let request = |kind: &str| hello.request_kinds.iter().any(|d| d.kind.as_str() == kind);
    let comment = hello.action_kinds.iter().any(|d| {
        d.kind.as_str() == "change.comment"
            && d.preconditions
                .iter()
                .any(|p| p.as_str() == "change_head_sha")
    });
    if !request("object") || !request("change.diff") || !comment {
        return Err(CallError::Refused(ApiError::new(
            Code::Unavailable,
            "This bridge does not declare the required review operations.",
        )));
    }
    Ok(())
}
