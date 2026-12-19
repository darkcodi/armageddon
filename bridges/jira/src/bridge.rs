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
use reqwest::Url;

use crate::client::{self, Jira, Route, User};
use crate::events::EVENT_KINDS;
use crate::settings::{self, Config, Read};
use crate::{actions, requests, scan};

/// The scope of the issues assigned to the person, in every project.
pub const ASSIGNED: &str = "assigned";
/// The scope of the issues the person watches, in every project.
pub const WATCHING: &str = "watching";
pub const PROJECT_PREFIX: &str = "project:";

const RETRY_CONFIGURE: Duration = Duration::from_secs(60);
const MAX_ACCOUNT_NAME: usize = 100;

/// A configured bridge: the client, and who it acts as.
pub struct Session {
    pub jira: Jira,
    pub me: User,
    pub config: Config,
}

#[derive(Default)]
pub struct JiraBridge {
    session: Mutex<Option<Arc<Session>>>,
    retrying: Arc<AtomicBool>,
    /// A scan was rate-limited, and the state says so until a scan goes through.
    limited: AtomicBool,
    /// Atlassian's gateway, unless a test gives its own.
    gateway: Option<Url>,
}

impl JiraBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// A bridge that reaches the gateway at `gateway`: for tests.
    pub fn with_gateway(gateway: Url) -> Self {
        Self {
            gateway: Some(gateway),
            ..Self::default()
        }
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

    fn gateway(&self) -> Result<Url, String> {
        match &self.gateway {
            Some(gateway) => Ok(gateway.clone()),
            None => Url::parse(client::GATEWAY).map_err(|e| format!("gateway: {e}")),
        }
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
            client::Error::Unauthorized => Configured::needs_settings(
                "Jira refused the email and token: check both, and the token's scopes",
            ),
            client::Error::Status { status: 403, .. } => Configured::needs_settings(
                "Jira refused access (HTTP 403): check the token's scopes, or sign in to Jira once in a browser",
            ),
            client::Error::Status { status: 404, .. } | client::Error::Decode { .. } => {
                Configured::needs_settings("No Jira Cloud at this site: check the Jira site")
            }
            other => {
                ctx.log(Level::Warn, format!("configure: {other}"));
                self.retry_later(ctx);
                Configured::error(format!("{other}. Trying again in a minute"))
            }
        }
    }
}

impl Bridge for JiraBridge {
    fn describe(&self) -> Describe {
        Describe::new("Jira", env!("CARGO_PKG_VERSION"), "jira")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .action(
                "ticket.comment",
                "Comment on an issue",
                ["exists", "ticket_status"],
            )
            .action(
                "ticket.transition",
                "Move an issue to another status",
                ["exists", "ticket_status"],
            )
            .action(
                "ticket.assign",
                "Assign an issue",
                ["exists", "ticket_status"],
            )
            .request_labelled("object", "Read an issue")
            .request_labelled("thread", "Read an issue's history and comments")
            .request_labelled("search", "Find issues")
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
        let gateway = match self.gateway() {
            Ok(gateway) => gateway,
            Err(why) => return Configured::error(why),
        };
        let connected = Jira::connect(
            &config.site,
            &gateway,
            &config.email,
            config.token.clone(),
            config.budget_per_min,
        )
        .await;
        let (jira, me) = match connected {
            Ok(connected) => connected,
            Err(e) => return self.not_configured(e, ctx),
        };
        let configured = match configured(&config, &me) {
            Ok(configured) => configured,
            Err(why) => return Configured::error(why),
        };
        let route = match jira.route() {
            Route::Site => "at the site",
            Route::Gateway => "through Atlassian's gateway",
        };
        ctx.log(
            Level::Info,
            format!("configured on {}, {route}", config.site),
        );
        self.limited.store(false, Ordering::SeqCst);
        self.set_session(Some(Arc::new(Session { jira, me, config })));
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Scanned {
        let Some(session) = self.session() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        let result = scan::scan(&session, scope.id.as_str(), window, ctx.now()).await;
        for missed in &result.missed {
            ctx.log(Level::Warn, format!("scan {}: {missed}", scope.id));
        }
        match &result.stopped {
            Some(client::Error::Unauthorized) => ctx.reconfigure(),
            Some(client::Error::RateLimited { .. }) => {
                self.limited.store(true, Ordering::SeqCst);
                let message = "Rate-limited by Jira".to_owned();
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
    let id = OpaqueId::try_from(me.account_id.clone()).map_err(|e| format!("account id: {e}"))?;
    let name: String = me.display_name.chars().take(MAX_ACCOUNT_NAME).collect();
    let interval = Some(config.interval_minutes * 60);
    let mut configured = Configured::ok()
        .account(Account {
            id,
            name: Some(name.clone()),
            display_name: Some(name),
        })
        .scope(scope(ASSIGNED, "Assigned to me", "assignee", interval)?)
        .scope(scope(WATCHING, "Issues I watch", "watcher", interval)?);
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
