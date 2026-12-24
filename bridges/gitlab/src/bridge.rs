//! The bridge, as the SDK runs it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_bridge::sdk::{
    Acted, Answered, Bridge, CheckOutcome, Configured, Ctx, Describe, Level, Options, Past,
    Scanned, Settings,
};
use armageddon_proto::actions::ActionRequest;
use armageddon_proto::check::CheckRequest;
use armageddon_proto::error::Problem;
use armageddon_proto::hello::{Account, Scope};
use armageddon_proto::requests::RequestCall;
use armageddon_proto::{BridgeState, ErrorCode, OpaqueId, ScopeId, Timestamp, Window};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::client::{self, GitLab, User};
use crate::events::EVENT_KINDS;
use crate::scan::{ScanCache, ScanResult};
use crate::settings::{self, Config, Read};
use crate::{actions, requests, scan};

/// The scope of the merge requests the person wrote, in every project.
pub const MINE: &str = "mine";
/// The scope of the merge requests the person reviews, in every project.
pub const REVIEWS: &str = "reviews";
pub const PROJECT_PREFIX: &str = "project:";

const RETRY_CONFIGURE: Duration = Duration::from_secs(60);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
/// How much an import reads at once. A list goes from its window's start until now, so a short
/// window costs nearly as much as a long one. Two weeks are quick to read all the same, and are
/// what the person looks at first.
const HISTORY_STEP: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How long one of these may take: less than the SDK's ten minutes, which would drop it all.
const HISTORY_TIME: Duration = Duration::from_secs(9 * 60);
const ACTION_PRECONDITIONS: [&str; 4] = [
    "exists",
    "change_head_sha",
    "gitlab.exists",
    "gitlab.head_sha",
];

/// A configured bridge: the client, and who it acts as.
#[derive(Clone)]
pub struct Session {
    pub gitlab: GitLab,
    pub me: User,
    pub config: Config,
    pub cache: ScanCache,
}

#[derive(Default)]
pub struct GitLabBridge {
    session: Mutex<Option<Arc<Session>>>,
    retry_gen: Arc<AtomicU64>,
    retry_task: Mutex<Option<JoinHandle<()>>>,
    /// A scan was rate-limited, and the state says so until a scan goes through.
    limited: AtomicBool,
}

impl Drop for GitLabBridge {
    fn drop(&mut self) {
        self.cancel_retry();
    }
}

impl GitLabBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_session(&self, session: Option<Arc<Session>>) {
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) = session;
    }

    /// Cancels any pending retry timer and invalidates its generation.
    fn cancel_retry(&self) {
        self.retry_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(handle) = self
            .retry_task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            handle.abort();
        }
    }

    /// The SDK runs configure again only when asked, so an outage needs a timer.
    fn retry_later(&self, ctx: &Ctx) {
        let mut slot = self
            .retry_task
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(old) = slot.take() {
            old.abort();
        }
        let expected = self.retry_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let retry_gen = self.retry_gen.clone();
        let ctx = ctx.clone();
        *slot = Some(tokio::spawn(async move {
            ctx.sleep(RETRY_CONFIGURE).await;
            if retry_gen.load(Ordering::SeqCst) == expected {
                ctx.reconfigure();
            }
        }));
    }

    /// Notes what a scan ran into, for the log and for the bridge's state.
    fn scanned(&self, scope: &Scope, result: &ScanResult, ctx: &Ctx) {
        for missed in &result.missed {
            ctx.log(Level::Warn, format!("scan {}: {missed}", scope.id));
        }
        match &result.stopped {
            Some(client::Error::Unauthorized) => ctx.reconfigure(),
            Some(client::Error::RateLimited { retry_after }) => {
                self.limited.store(true, Ordering::SeqCst);
                let message = "Rate-limited by GitLab".to_owned();
                let until = retry_after.and_then(|d| {
                    ctx.now()
                        .as_jiff()
                        .checked_add(d.min(MAX_RETRY_AFTER))
                        .ok()
                        .map(Timestamp::from)
                });
                ctx.set_status(BridgeState::Degraded, Some(message), until);
            }
            Some(_) => {}
            None => {
                if self.limited.swap(false, Ordering::SeqCst) {
                    ctx.set_status(BridgeState::Ok, None, None);
                }
            }
        }
    }

    fn not_configured(&self, error: client::Error, ctx: &Ctx) -> Configured {
        match error {
            client::Error::Unauthorized => {
                Configured::needs_settings("GitLab refused the token: set a new one")
            }
            client::Error::Status { status: 403, .. } => Configured::needs_settings(
                "The token can't read the API: it needs the read_api or api scope",
            ),
            client::Error::Status { status: 404, .. } | client::Error::Decode { .. } => {
                Configured::needs_settings("No GitLab API at this URL: check the GitLab URL")
            }
            other => {
                ctx.log(Level::Warn, format!("configure: {other}"));
                self.retry_later(ctx);
                Configured::error(format!("{other}. Trying again in a minute"))
            }
        }
    }
}

impl Bridge for GitLabBridge {
    fn options(&self) -> Options {
        Options {
            max_concurrent_scans: 3,
            history_step: HISTORY_STEP,
            ..Options::default()
        }
    }

    fn describe(&self) -> Describe {
        Describe::new("GitLab", env!("CARGO_PKG_VERSION"), "gitlab")
            .display_name("GitLab")
            .icon("git-merge")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .action_described(
                "change.comment",
                "Comment on an MR",
                "Post a comment, thread reply, or inline diff comment on a GitLab merge request",
                ACTION_PRECONDITIONS,
            )
            .action_described(
                "change.approve",
                "Approve an MR",
                "Approve a GitLab merge request at its current head commit",
                ACTION_PRECONDITIONS,
            )
            .vendor_action_described(
                actions::RESOLVE,
                "Resolve a thread",
                "Resolve or reopen the thread of a review comment on a GitLab merge request",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["comment", "resolved"],
                    "properties": {
                        "comment": {
                            "type": "string",
                            "description": "GitLab ref of any comment in the thread"
                        },
                        "resolved": {
                            "type": "boolean",
                            "description": "true to resolve the thread, false to reopen it"
                        }
                    }
                }),
                ACTION_PRECONDITIONS,
            )
            .request_described(
                "object",
                "Read an MR or a pipeline",
                "Fetch current details, state, approvals, and failed jobs for a GitLab MR or pipeline",
                false,
                None,
            )
            .request_described(
                "change.diff",
                "Read an MR's diff",
                "Fetch the unified file diffs for the newest version of a GitLab merge request",
                false,
                None,
            )
            .request_described(
                "thread",
                "Read an MR's threads",
                "Fetch all comments, review requests, approvals, and pushes on a GitLab merge request",
                false,
                None,
            )
            .request_described(
                "search",
                "Find MRs",
                "Search GitLab merge requests by title or description",
                false,
                None,
            )
            .precondition_decl(
                "gitlab.exists",
                ["change.comment", "change.approve", actions::RESOLVE],
                Some(json!({
                    "type": "object",
                    "required": ["change", "exists"],
                    "properties": {
                        "change": {
                            "type": "string",
                            "description": "GitLab MR ref"
                        },
                        "exists": {
                            "type": "boolean",
                            "description": "Whether the merge request must exist"
                        }
                    }
                })),
                "The merge request still exists",
                true,
            )
            .precondition_decl(
                "gitlab.head_sha",
                ["change.comment", "change.approve", actions::RESOLVE],
                Some(json!({
                    "type": "object",
                    "required": ["change", "sha"],
                    "properties": {
                        "change": {
                            "type": "string",
                            "description": "GitLab MR ref"
                        },
                        "sha": {
                            "type": "string",
                            "description": "Expected 40-char commit SHA"
                        }
                    }
                })),
                "The MR head is still this commit",
                true,
            )
    }

    fn validate(&self, settings: &Settings) -> Vec<Problem> {
        settings::validate(settings.values())
    }

    async fn configure(&self, settings: &Settings, ctx: &Ctx) -> Configured {
        self.cancel_retry();
        self.set_session(None);
        let config = match Config::read(settings) {
            Read::Ready(config) => config,
            Read::Incomplete(why) => return Configured::needs_settings(why),
        };
        let gitlab = match GitLab::new(
            &config.base_url,
            config.token.clone(),
            config.budget_per_min,
        ) {
            Ok(gitlab) => gitlab,
            Err(e) => return Configured::error(e.to_string()),
        };
        let me = match gitlab.current_user().await {
            Ok(me) => me,
            Err(e) => return self.not_configured(e, ctx),
        };
        let configured = match configured(&config, &me) {
            Ok(configured) => configured,
            Err(why) => return Configured::error(why),
        };
        ctx.log(
            Level::Info,
            format!("configured as @{} on {}", me.username, config.base_url),
        );
        self.limited.store(false, Ordering::SeqCst);
        self.set_session(Some(Arc::new(Session {
            gitlab,
            me,
            config,
            cache: ScanCache::default(),
        })));
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Scanned {
        let Some(session) = self.session() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        let result = scan::scan(&session, scope.id.as_str(), window).await;
        self.scanned(scope, &result, ctx);
        result.into_scanned()
    }

    async fn history(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Past {
        let Some(session) = self.session() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured").into();
        };
        let id = scope.id.as_str();
        let result = scan::history(&session, id, window, ctx.now(), HISTORY_TIME).await;
        self.scanned(scope, &result, ctx);
        result.into_past(id)
    }

    fn check_payload(&self, action: &ActionRequest) -> Vec<Problem> {
        actions::check(action)
    }

    async fn act(&self, action: &ActionRequest, ctx: &Ctx) -> Acted {
        let Some(session) = self.session() else {
            return Acted::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        actions::act(&session, action, ctx).await
    }

    fn check_params(&self, call: &RequestCall) -> Vec<Problem> {
        requests::check(call, self.session().as_deref())
    }

    async fn request(&self, call: &RequestCall, ctx: &Ctx) -> Answered {
        let Some(session) = self.session() else {
            return Answered::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        requests::answer(&session, call, ctx).await
    }

    async fn check_preconditions(&self, req: &CheckRequest, ctx: &Ctx) -> CheckOutcome {
        actions::check_preconditions(self.session().as_deref(), req, ctx).await
    }
}

fn configured(config: &Config, me: &User) -> Result<Configured, String> {
    let id = OpaqueId::try_from(me.id.to_string()).map_err(|e| format!("user id: {e}"))?;
    let interval = Some(config.interval_minutes * 60);
    let mut configured = Configured::ok()
        .account(Account {
            id,
            name: Some(me.username.clone()),
            display_name: Some(me.name.clone()),
        })
        .scope(scope(MINE, "My merge requests", "author", interval)?)
        .scope(scope(
            REVIEWS,
            &format!("Reviews for @{}", me.username),
            "reviewer",
            interval,
        )?);
    for project in &config.projects {
        let id = format!("{PROJECT_PREFIX}{project}");
        configured = configured.scope(scope(&id, project, "project", interval)?);
    }
    Ok(configured)
}

fn scope(id: &str, label: &str, kind: &str, interval: Option<u32>) -> Result<Scope, String> {
    Ok(Scope {
        id: ScopeId::try_from(id).map_err(|e| format!("scope {id}: {e}"))?,
        label: label.to_owned(),
        kind: kind.to_owned(),
        interval_seconds: interval,
    })
}
