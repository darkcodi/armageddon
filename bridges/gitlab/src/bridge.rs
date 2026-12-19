//! The bridge, as the SDK runs it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_bridge::sdk::{
    Acted, Answered, Bridge, Configured, Ctx, Describe, Level, Scanned, Settings,
};
use armageddon_proto::actions::ActionRequest;
use armageddon_proto::error::Problem;
use armageddon_proto::hello::{Account, Scope};
use armageddon_proto::requests::RequestCall;
use armageddon_proto::{BridgeState, ErrorCode, OpaqueId, ScopeId, Window};

use crate::client::{self, GitLab, User};
use crate::events::EVENT_KINDS;
use crate::settings::{self, Config, Read};
use crate::{actions, requests, scan};

/// The scope of the merge requests the person wrote, in every project.
pub const MINE: &str = "mine";
/// The scope of the merge requests the person reviews, in every project.
pub const REVIEWS: &str = "reviews";
pub const PROJECT_PREFIX: &str = "project:";

const RETRY_CONFIGURE: Duration = Duration::from_secs(60);

/// A configured bridge: the client, and who it acts as.
pub struct Session {
    pub gitlab: GitLab,
    pub me: User,
    pub config: Config,
}

#[derive(Default)]
pub struct GitLabBridge {
    session: Mutex<Option<Arc<Session>>>,
    retrying: Arc<AtomicBool>,
    /// A scan was rate-limited, and the state says so until a scan goes through.
    limited: AtomicBool,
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

    /// The SDK runs configure again only when asked, so an outage needs a timer.
    fn retry_later(&self, ctx: &Ctx) {
        if self.retrying.swap(true, Ordering::SeqCst) {
            return;
        }
        let retrying = self.retrying.clone();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            ctx.sleep(RETRY_CONFIGURE).await;
            retrying.store(false, Ordering::SeqCst);
            ctx.reconfigure();
        });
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
    fn describe(&self) -> Describe {
        Describe::new("GitLab", env!("CARGO_PKG_VERSION"), "gitlab")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .action(
                "change.comment",
                "Comment on an MR",
                ["exists", "change_head_sha"],
            )
            .action(
                "change.approve",
                "Approve an MR",
                ["exists", "change_head_sha"],
            )
            .request_labelled("object", "Read an MR or a pipeline")
            .request_labelled("change.diff", "Read an MR's diff")
            .request_labelled("thread", "Read an MR's threads")
            .request_labelled("search", "Find MRs")
    }

    fn validate(&self, settings: &Settings) -> Vec<Problem> {
        settings::validate(settings.values())
    }

    async fn configure(&self, settings: &Settings, ctx: &Ctx) -> Configured {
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
        self.set_session(Some(Arc::new(Session { gitlab, me, config })));
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Scanned {
        let Some(session) = self.session() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        let result = scan::scan(&session, scope.id.as_str(), window).await;
        for missed in &result.missed {
            ctx.log(Level::Warn, format!("scan {}: {missed}", scope.id));
        }
        match &result.stopped {
            Some(client::Error::Unauthorized) => ctx.reconfigure(),
            Some(client::Error::RateLimited { .. }) => {
                self.limited.store(true, Ordering::SeqCst);
                let message = "Rate-limited by GitLab".to_owned();
                ctx.set_status(BridgeState::Degraded, Some(message), None);
            }
            Some(_) => {}
            None => {
                if self.limited.swap(false, Ordering::SeqCst) {
                    ctx.set_status(BridgeState::Ok, None, None);
                }
            }
        }
        result.into_scanned()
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
