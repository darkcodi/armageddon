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

use crate::client::{self, Organization, Project, Sentry, User};
use crate::events::EVENT_KINDS;
use crate::settings::{self, Config, Read};
use crate::{actions, requests, scan};

/// The scope of the issues assigned to the person or their teams, in every project.
pub const ASSIGNED: &str = "assigned";
pub const PROJECT_PREFIX: &str = "project:";

const RETRY_CONFIGURE: Duration = Duration::from_secs(60);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
/// A past window. Its issues are all that had events since it began, however long it is, so there
/// are few of them.
const HISTORY_STEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_ACCOUNT_NAME: usize = 100;

/// A configured bridge: the client, who it acts as, and the projects it watches.
pub struct Session {
    pub sentry: Sentry,
    pub me: User,
    pub organization: Organization,
    pub projects: Vec<Project>,
    pub config: Config,
}

#[derive(Default)]
struct RetryState {
    generation: u64,
    task: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct SentryBridge {
    /// With what an import has read in it.
    session: Mutex<Option<(Arc<Session>, Arc<scan::Memory>)>>,
    retry: Arc<Mutex<RetryState>>,
    /// A scan was rate-limited, and the state says so until a scan goes through.
    limited: AtomicBool,
}

impl Drop for SentryBridge {
    fn drop(&mut self) {
        self.cancel_retry();
    }
}

/// What configure was reading when Sentry refused it.
#[derive(Clone, Copy)]
enum Reading<'a> {
    User(&'a Url),
    Organization(&'a str),
    Project(&'a str, &'a str),
}

impl Reading<'_> {
    /// What the person must change, when the refusal says it.
    fn refused(self, error: &client::Error) -> Option<String> {
        let status = match error {
            client::Error::Unauthorized => {
                return Some("Sentry refused the token: set a new one".to_owned());
            }
            client::Error::Status { status, .. } => *status,
            client::Error::Decode { .. } if matches!(self, Self::User(_)) => 404,
            _ => return None,
        };
        let message = match (self, status) {
            // Sentry keeps a redirect from a project's old slug.
            (Self::Project(_, slug), 300..=399) => {
                format!("Sentry moved the project {slug}: set its new slug")
            }
            (_, 300..=399) => format!(
                "Sentry sent the bridge to another URL (HTTP {status}): \
                 check the Sentry URL, e.g. https://sentry.io"
            ),
            (Self::User(url), 404) if is_sentry_subdomain(url) => format!(
                "Sentry has no user data at {}: set the Sentry URL to https://sentry.io",
                url.host_str().unwrap_or_default()
            ),
            // An organization token has no user, and Sentry answers 404 for it.
            (Self::User(_), 404) => "No Sentry user for this token here: check the Sentry URL, \
                 and use a personal token, not an organization token"
                .to_owned(),
            (Self::User(_), 403) => {
                "Sentry refused the token (HTTP 403): use a personal user auth token".to_owned()
            }
            (Self::Organization(org), 404) => {
                format!("Sentry has no organization {org}, or you are not in it")
            }
            (Self::Organization(_), 403) => {
                "The token can't read the organization: it needs org:read".to_owned()
            }
            (Self::Project(org, slug), 404) => {
                format!("Sentry has no project {slug} in {org}: check the projects")
            }
            (Self::Project(_, slug), 403) => format!(
                "Sentry refused the project {slug} (HTTP 403): \
                 the token needs project:read, or you need access to the project"
            ),
            _ => return None,
        };
        Some(message)
    }
}

impl SentryBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.current().map(|(session, _)| session)
    }

    fn current(&self) -> Option<(Arc<Session>, Arc<scan::Memory>)> {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_session(&self, session: Option<Arc<Session>>) {
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) =
            session.map(|session| (session, Arc::default()));
    }

    fn cancel_retry(&self) {
        let mut state = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        if let Some(task) = state.task.take() {
            task.abort();
        }
    }

    /// The SDK runs configure again only when asked, so an outage needs a timer.
    fn retry_later(&self, ctx: &Ctx) {
        let mut state = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(task) = state.task.take() {
            task.abort();
        }
        let generation = state.generation;
        let retry = self.retry.clone();
        let ctx = ctx.clone();
        state.task = Some(tokio::spawn(async move {
            ctx.sleep(RETRY_CONFIGURE).await;
            let should_reconfigure = {
                let mut state = retry.lock().unwrap_or_else(PoisonError::into_inner);
                if state.generation == generation {
                    state.task = None;
                    true
                } else {
                    false
                }
            };
            if should_reconfigure {
                ctx.reconfigure();
            }
        }));
    }

    fn not_configured(&self, error: client::Error, reading: Reading<'_>, ctx: &Ctx) -> Configured {
        if let Some(why) = reading.refused(&error) {
            return Configured::needs_settings(why);
        }
        ctx.log(Level::Warn, format!("configure: {error}"));
        self.retry_later(ctx);
        Configured::error(format!("{error}. Trying again in a minute"))
    }

    async fn connect(&self, config: &Config, ctx: &Ctx) -> Result<Session, Box<Configured>> {
        let sentry = Sentry::new(
            &config.base_url,
            config.token.clone(),
            config.budget_per_min,
        )
        .map_err(|e| Box::new(Configured::error(e.to_string())))?;
        let org = config.organization.as_str();
        let me = sentry
            .current_user()
            .await
            .map_err(|e| Box::new(self.not_configured(e, Reading::User(&config.base_url), ctx)))?;
        let organization = sentry
            .organization(org)
            .await
            .map_err(|e| Box::new(self.not_configured(e, Reading::Organization(org), ctx)))?;
        let mut projects = Vec::new();
        for slug in &config.projects {
            let project = sentry
                .project(org, slug)
                .await
                .map_err(|e| Box::new(self.not_configured(e, Reading::Project(org, slug), ctx)))?;
            projects.push(project);
        }
        Ok(Session {
            sentry,
            me,
            organization,
            projects,
            config: config.clone(),
        })
    }
}

impl Bridge for SentryBridge {
    fn options(&self) -> Options {
        Options {
            max_concurrent_scans: 3,
            history_step: HISTORY_STEP,
            ..Options::default()
        }
    }

    fn describe(&self) -> Describe {
        let ticket_actions = ["ticket.comment", "ticket.transition", "ticket.assign"];
        let ticket_preconditions = [
            "exists",
            "ticket_status",
            "sentry.exists",
            "sentry.ticket_status",
        ];
        Describe::new("Sentry", env!("CARGO_PKG_VERSION"), "sentry")
            .display_name("Sentry")
            .icon("bug")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .action_described(
                "ticket.comment",
                "Comment on an issue",
                "Post a markdown comment on a Sentry issue",
                ticket_preconditions,
            )
            .action_described(
                "ticket.transition",
                "Resolve, reopen or archive an issue",
                "Change a Sentry issue's status (resolved, resolved_in_next_release, unresolved, or archived), optionally with a comment",
                ticket_preconditions,
            )
            .action_described(
                "ticket.assign",
                "Assign an issue",
                "Assign a Sentry issue to yourself, another user, or a team",
                ticket_preconditions,
            )
            .request_described(
                "object",
                "Read an issue and its stack trace",
                "Read a Sentry issue's metadata, releases, and latest event stack trace",
                false,
                None,
            )
            .request_described(
                "thread",
                "Read an issue's activity",
                "Read a Sentry issue's comments, assignments, regressions, and status changes",
                false,
                None,
            )
            .request_described(
                "search",
                "Find issues",
                "Search Sentry issues by query across all projects, assigned issues, or one project",
                false,
                None,
            )
            .precondition_decl(
                "sentry.exists",
                ticket_actions,
                Some(json!({
                    "type": "object",
                    "required": ["ticket"],
                    "properties": {
                        "ticket": {"type": "string", "description": "Sentry issue ref"},
                        "exists": {"type": "boolean", "default": true}
                    }
                })),
                "The Sentry issue still exists",
                true,
            )
            .precondition_decl(
                "sentry.ticket_status",
                ticket_actions,
                Some(json!({
                    "type": "object",
                    "required": ["ticket", "status"],
                    "properties": {
                        "ticket": {"type": "string", "description": "Sentry issue ref"},
                        "status": {"type": "string", "description": "Expected Sentry issue status"}
                    }
                })),
                "The Sentry issue is still in this status",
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
        let session = match self.connect(&config, ctx).await {
            Ok(session) => session,
            Err(configured) => return *configured,
        };
        let configured = match configured(&session) {
            Ok(configured) => configured,
            Err(why) => return Configured::error(why),
        };
        ctx.log(
            Level::Info,
            format!(
                "configured for {} on {}, watching {} projects",
                session.organization.slug,
                config.base_url,
                session.projects.len()
            ),
        );
        self.limited.store(false, Ordering::SeqCst);
        self.set_session(Some(Arc::new(session)));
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
            Some(client::Error::RateLimited { retry_after }) => {
                self.limited.store(true, Ordering::SeqCst);
                let message = "Rate-limited by Sentry".to_owned();
                let until = retry_after.and_then(|wait| rate_limit_until(ctx.now(), wait));
                ctx.set_status(BridgeState::Degraded, Some(message), until);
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

    /// The bridge's state stays as the live scans say it is.
    async fn history(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Past {
        let Some((session, memory)) = self.current() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured").into();
        };
        let (id, limits) = (scope.id.as_str(), scan::Limits::default());
        let result = scan::history(&session, &memory, id, window, ctx.now(), limits).await;
        for missed in &result.read.missed {
            ctx.log(Level::Warn, format!("history {}: {missed}", scope.id));
        }
        if let Some(client::Error::Unauthorized) = &result.read.stopped {
            ctx.reconfigure();
        }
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
        actions::check_preconditions(self.session().as_deref(), req, ctx).await
    }
}

fn configured(session: &Session) -> Result<Configured, String> {
    let me = &session.me;
    let id = OpaqueId::try_from(me.id.clone()).map_err(|e| format!("user id: {e}"))?;
    let name = account_name(me);
    let interval = Some(session.config.interval_minutes * 60);
    let mut configured = Configured::ok()
        .account(Account {
            id,
            name: name.clone(),
            display_name: name,
        })
        .scope(scope(ASSIGNED, "Assigned to me", "assignee", interval)?);
    for project in &session.projects {
        let id = format!("{PROJECT_PREFIX}{}", project.slug);
        configured = configured.scope(scope(&id, &project.slug, "project", interval)?);
    }
    Ok(configured)
}

/// A host such as us.sentry.io. A region host serves only organization data.
fn is_sentry_subdomain(url: &Url) -> bool {
    url.host_str()
        .and_then(|host| host.strip_suffix(".sentry.io"))
        .is_some_and(|region| !region.is_empty() && !region.contains('.'))
}

/// Sentry's username is often the email, which the bridge keeps out of what it reports.
fn account_name(me: &User) -> Option<String> {
    let name = [me.name.trim(), me.username.trim()]
        .into_iter()
        .find(|n| !n.is_empty() && !n.contains('@'))?;
    Some(name.chars().take(MAX_ACCOUNT_NAME).collect())
}

fn rate_limit_until(now: Timestamp, retry_after: Duration) -> Option<Timestamp> {
    let wait = retry_after.min(MAX_RETRY_AFTER);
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

    fn user(name: &str, username: &str) -> User {
        User {
            id: "42".to_owned(),
            name: name.to_owned(),
            username: username.to_owned(),
        }
    }

    #[test]
    fn region_hosts_are_sentry_subdomains() {
        let region = |url: &str| is_sentry_subdomain(&Url::parse(url).unwrap());
        assert!(region("https://us.sentry.io"));
        assert!(region("https://de.sentry.io/"));
        assert!(!region("https://sentry.io"));
        assert!(!region("https://sentry.example.com"));
        assert!(!region("https://a.b.sentry.io"));
    }

    #[test]
    fn the_account_name_is_never_an_email() {
        let name = |n, u| account_name(&user(n, u));
        assert_eq!(
            name("Zed Ward", "zed@example.com").as_deref(),
            Some("Zed Ward")
        );
        assert_eq!(name("", "zward").as_deref(), Some("zward"));
        assert_eq!(name("zed@example.com", "zed@example.com"), None);
        assert_eq!(name(" ", ""), None);
    }

    #[test]
    fn rate_limit_until_adds_and_caps_retry_after() {
        let now = Timestamp::parse("2026-12-15T10:00:00Z").unwrap();
        assert_eq!(
            rate_limit_until(now, Duration::from_secs(120)),
            Some(Timestamp::parse("2026-12-15T10:02:00Z").unwrap())
        );
        assert_eq!(
            rate_limit_until(now, Duration::from_secs(7200)),
            Some(Timestamp::parse("2026-12-15T11:00:00Z").unwrap())
        );
    }
}
