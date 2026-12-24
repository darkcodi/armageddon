//! The bridge, as the SDK runs it.

use std::sync::atomic::{AtomicBool, Ordering};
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
use reqwest::Url;
use serde_json::json;
use tokio::task::JoinHandle;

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
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
const MAX_ACCOUNT_NAME: usize = 100;
/// How much an import reads at once. A search goes from its window's start until now, so a short
/// window costs nearly as much as a long one. Two weeks are quick to read all the same, and are
/// what the person looks at first.
const HISTORY_STEP: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How long one of these may take: less than the SDK's ten minutes, which would drop it all.
const HISTORY_TIME: Duration = Duration::from_secs(9 * 60);
const JIRA_ACTIONS: [&str; 3] = ["ticket.comment", "ticket.transition", "ticket.assign"];
const JIRA_PRECONDITIONS: [&str; 4] = [
    "exists",
    "ticket_status",
    "jira.exists",
    "jira.ticket_status",
];

/// A configured bridge: the client, and who it acts as.
pub struct Session {
    pub jira: Jira,
    pub me: User,
    pub config: Config,
    pub cache: scan::ScanCache,
}

impl Session {
    pub fn new(jira: Jira, me: User, config: Config) -> Self {
        Self {
            jira,
            me,
            config,
            cache: scan::ScanCache::new(),
        }
    }
}

#[derive(Default)]
struct RetryTimer {
    generation: u64,
    handle: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct JiraBridge {
    session: Mutex<Option<Arc<Session>>>,
    retry: Arc<Mutex<RetryTimer>>,
    /// A scan was rate-limited, and the state says so until a scan goes through.
    limited: AtomicBool,
    /// Atlassian's gateway, unless a test gives its own.
    gateway: Option<Url>,
}

impl Drop for JiraBridge {
    fn drop(&mut self) {
        self.cancel_retry();
    }
}

impl JiraBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// A bridge that reaches the gateway at `gateway`: for tests.
    pub fn with_gateway(gateway: Url) -> Self {
        let mut bridge = Self::default();
        bridge.gateway = Some(gateway);
        bridge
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

    fn cancel_retry(&self) {
        let mut retry = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        retry.generation = retry.generation.wrapping_add(1);
        if let Some(handle) = retry.handle.take() {
            handle.abort();
        }
    }

    /// The SDK runs configure again only when asked, so an outage needs a timer.
    fn retry_later(&self, ctx: &Ctx) {
        let mut retry = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        retry.generation = retry.generation.wrapping_add(1);
        if let Some(handle) = retry.handle.take() {
            handle.abort();
        }
        let generation = retry.generation;
        let state = self.retry.clone();
        let ctx = ctx.clone();
        retry.handle = Some(tokio::spawn(async move {
            ctx.sleep(RETRY_CONFIGURE).await;
            let current = {
                let mut retry = state.lock().unwrap_or_else(PoisonError::into_inner);
                if retry.generation == generation {
                    retry.handle = None;
                    true
                } else {
                    false
                }
            };
            if current {
                ctx.reconfigure();
            }
        }));
    }

    /// Notes what a scan ran into, for the log and for the bridge's state.
    fn scanned(&self, scope: &Scope, result: &scan::ScanResult, ctx: &Ctx) {
        for missed in &result.missed {
            ctx.log(Level::Warn, format!("scan {}: {missed}", scope.id));
        }
        match &result.stopped {
            Some(client::Error::Unauthorized) => ctx.reconfigure(),
            Some(client::Error::RateLimited { retry_after }) => {
                self.limited.store(true, Ordering::SeqCst);
                let message = "Rate-limited by Jira".to_owned();
                let until = rate_limit_until(ctx.now(), *retry_after);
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
    fn options(&self) -> Options {
        Options {
            max_concurrent_scans: 3,
            history_step: HISTORY_STEP,
            ..Options::default()
        }
    }

    fn describe(&self) -> Describe {
        Describe::new("Jira", env!("CARGO_PKG_VERSION"), "jira")
            .display_name("Jira")
            .icon("ticket")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .action_described(
                "ticket.comment",
                "Comment on an issue",
                "Post a plain-text comment on a Jira issue",
                JIRA_PRECONDITIONS,
            )
            .action_described(
                "ticket.transition",
                "Move an issue to another status",
                "Transition a Jira issue to another workflow status, optionally with a comment",
                JIRA_PRECONDITIONS,
            )
            .action_described(
                "ticket.assign",
                "Assign an issue",
                "Assign a Jira issue to yourself or another Jira user",
                JIRA_PRECONDITIONS,
            )
            .request_described(
                "object",
                "Read an issue",
                "Read a Jira issue's current fields and description",
                false,
                None,
            )
            .request_described(
                "thread",
                "Read an issue's history and comments",
                "Read a Jira issue's creation, changelog edits, and comments",
                false,
                None,
            )
            .request_described(
                "search",
                "Find issues",
                "Search Jira issues by text query, optionally within a configured scope",
                false,
                None,
            )
            .precondition_decl(
                "jira.exists",
                JIRA_ACTIONS,
                Some(json!({
                    "type": "object",
                    "required": ["ticket"],
                    "properties": {
                        "ticket": {
                            "type": "string",
                            "description": "Jira issue ref"
                        },
                        "exists": {
                            "type": "boolean",
                            "description": "Whether the Jira issue must exist (defaults to true)"
                        }
                    }
                })),
                "The Jira issue still exists",
                true,
            )
            .precondition_decl(
                "jira.ticket_status",
                JIRA_ACTIONS,
                Some(json!({
                    "type": "object",
                    "required": ["ticket", "status"],
                    "properties": {
                        "ticket": {
                            "type": "string",
                            "description": "Jira issue ref"
                        },
                        "status": {
                            "type": "string",
                            "description": "Expected Jira issue status"
                        }
                    }
                })),
                "The Jira issue is still in this status",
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
        self.set_session(Some(Arc::new(Session::new(jira, me, config))));
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Scanned {
        let Some(session) = self.session() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        let result = scan::scan(&session, scope.id.as_str(), window, ctx.now()).await;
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
        result.into_past()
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
        let session = self.session();
        actions::check_preconditions(session.as_deref(), req, ctx).await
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

fn rate_limit_until(now: Timestamp, retry_after: Option<Duration>) -> Option<Timestamp> {
    let wait = retry_after?.min(MAX_RETRY_AFTER);
    if wait.is_zero() {
        return None;
    }
    now.as_jiff().checked_add(wait).ok().map(Timestamp::from)
}

fn scope(id: &str, label: &str, kind: &str, interval: Option<u32>) -> Result<Scope, String> {
    Ok(Scope {
        id: ScopeId::try_from(id).map_err(|e| format!("scope {id}: {e}"))?,
        label: label.to_owned(),
        kind: kind.to_owned(),
        interval_seconds: interval,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_until_adds_capped_retry_after() {
        let now = Timestamp::parse("2026-12-15T10:00:00Z").unwrap();
        assert_eq!(rate_limit_until(now, None), None);
        assert_eq!(rate_limit_until(now, Some(Duration::ZERO)), None);
        assert_eq!(
            rate_limit_until(now, Some(Duration::from_secs(120))),
            Some(Timestamp::parse("2026-12-15T10:02:00Z").unwrap())
        );
        assert_eq!(
            rate_limit_until(now, Some(Duration::from_secs(9_000))),
            Some(Timestamp::parse("2026-12-15T11:00:00Z").unwrap())
        );
    }
}
