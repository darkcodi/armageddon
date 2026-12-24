//! The bridge, as the SDK runs it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_bridge::sdk::{
    Answered, Bridge, CheckOutcome, Configured, Ctx, Describe, Level, Options, Past, Scanned,
    Settings,
};
use armageddon_proto::check::CheckRequest;
use armageddon_proto::error::Problem;
use armageddon_proto::hello::{Account, Scope};
use armageddon_proto::requests::RequestCall;
use armageddon_proto::{BridgeState, ErrorCode, OpaqueId, ScopeId, Timestamp, Window};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::alerts;
use crate::check;
use crate::client::{self, Splunk, User};
use crate::events::EVENT_KINDS;
use crate::requests::{self, TABLE};
use crate::scan;
use crate::settings::{self, Config, Read};

/// The scope of one watched query: the prefix, then the query's name.
pub const QUERY_PREFIX: &str = "query:";
/// The scope of one Splunk user's fired alerts: the prefix, then the user's name.
pub const OWNER_PREFIX: &str = "owner:";
/// Open precondition name: check whether a referenced Splunk object still exists.
pub const PRECONDITION_EXISTS: &str = "splunk.exists";

const RETRY_CONFIGURE: Duration = Duration::from_secs(60);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
/// A past window. It takes one search for each hour, one after the other.
const HISTORY_STEP: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ACCOUNT_NAME: usize = 100;

/// A configured bridge: the client, and who it reads as.
pub struct Session {
    pub splunk: Splunk,
    pub me: User,
    pub config: Config,
    pub fired_alerts: alerts::FiredCache,
}

#[derive(Default)]
struct RetryTimer {
    generation: u64,
    task: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct SplunkBridge {
    /// With what imports have read in it.
    session: Mutex<Option<(Arc<Session>, Arc<scan::Memory>)>>,
    retry: Arc<Mutex<RetryTimer>>,
    /// A scan was rate-limited, and the state says so until a scan goes through.
    limited: AtomicBool,
}

impl Drop for SplunkBridge {
    fn drop(&mut self) {
        self.cancel_retry();
    }
}

impl SplunkBridge {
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

    fn cancel_retry(&self) -> u64 {
        let mut retry = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        retry.generation = retry.generation.wrapping_add(1);
        if let Some(task) = retry.task.take() {
            task.abort();
        }
        retry.generation
    }

    /// The SDK runs configure again only when asked, so an outage needs a timer.
    fn retry_later(&self, ctx: &Ctx, generation: u64) {
        let mut retry = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        if retry.generation != generation || retry.task.is_some() {
            return;
        }
        let state = self.retry.clone();
        let ctx = ctx.clone();
        retry.task = Some(tokio::spawn(async move {
            ctx.sleep(RETRY_CONFIGURE).await;
            let fire = {
                let mut retry = state.lock().unwrap_or_else(PoisonError::into_inner);
                if retry.generation == generation {
                    retry.task = None;
                    true
                } else {
                    false
                }
            };
            if fire {
                ctx.reconfigure();
            }
        }));
    }

    fn not_configured(&self, error: client::Error, ctx: &Ctx, generation: u64) -> Configured {
        match error {
            client::Error::Unauthorized => {
                Configured::needs_settings("Splunk refused the token: set a new one")
            }
            client::Error::Status { status: 403, .. } => Configured::needs_settings(
                "Splunk refused the token (HTTP 403): its user can't use the REST API",
            ),
            client::Error::Status {
                status: 300..=399, ..
            } => Configured::needs_settings(
                "Splunk sent the bridge to another URL: check the Splunk URL",
            ),
            client::Error::Status { status: 404, .. } | client::Error::Decode { .. } => {
                Configured::needs_settings(
                    "No Splunk REST API at this URL: check the Splunk URL and its port, often 8089",
                )
            }
            other => {
                ctx.log(Level::Warn, format!("configure: {other}"));
                self.retry_later(ctx, generation);
                Configured::error(format!("{other}. Trying again in a minute"))
            }
        }
    }
}

impl Bridge for SplunkBridge {
    fn options(&self) -> Options {
        Options {
            max_concurrent_scans: 4,
            history_step: HISTORY_STEP,
            ..Options::default()
        }
    }

    fn describe(&self) -> Describe {
        Describe::new("Splunk", env!("CARGO_PKG_VERSION"), "splunk")
            .display_name("Splunk")
            .icon("activity")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .sensitive_request(
                "search",
                "Search logs with SPL",
                "Run an SPL search over a time window",
            )
            .request_described(
                "thread",
                "Lines around a log line",
                "Read surrounding log lines from the same host, source, and sourcetype",
                false,
                None,
            )
            .request_described(
                "object",
                "A log line or a watched query",
                "Read a log line with its fields or a watched query definition by ref",
                false,
                None,
            )
            .vendor_request(
                TABLE,
                "Run SPL that makes a table",
                requests::table_params_schema(),
                requests::table_result_schema(),
            )
            .precondition_decl(
                PRECONDITION_EXISTS,
                std::iter::empty::<&str>(),
                Some(json!({
                    "type": "object",
                    "required": ["ref"],
                    "properties": {
                        "ref": {
                            "type": "string",
                            "description": "Splunk ref of a saved search, watched query, or log line"
                        },
                        "exists": {
                            "type": "boolean",
                            "description": "Whether the object is expected to exist (default: true)"
                        }
                    }
                })),
                "The Splunk object still exists",
                false,
            )
    }

    fn validate(&self, settings: &Settings) -> Vec<Problem> {
        settings::validate(settings.values())
    }

    async fn configure(&self, settings: &Settings, ctx: &Ctx) -> Configured {
        let generation = self.cancel_retry();
        self.set_session(None);
        let config = match Config::read(settings) {
            Read::Ready(config) => config,
            Read::Incomplete(why) => return Configured::needs_settings(why),
        };
        let splunk = match Splunk::new(
            &config.base_url,
            config.token.clone(),
            config.budget_per_min,
        ) {
            Ok(splunk) => splunk,
            Err(e) => return Configured::error(e.to_string()),
        };
        let me = match splunk.current_user().await {
            Ok(me) => me,
            Err(e) => return self.not_configured(e, ctx, generation),
        };
        let configured = match configured(&config, &me) {
            Ok(configured) => configured,
            Err(why) => return Configured::error(why),
        };
        let who = account_name(&me.username).unwrap_or_else(|| "a user".to_owned());
        ctx.log(
            Level::Info,
            format!("configured as {who} on {}", config.base_url),
        );
        self.limited.store(false, Ordering::SeqCst);
        self.set_session(Some(Arc::new(Session {
            splunk,
            me,
            config,
            fired_alerts: alerts::FiredCache::default(),
        })));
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
            Some(client::Error::RateLimited { retry_after }) => {
                self.limited.store(true, Ordering::SeqCst);
                let message = "Rate-limited by Splunk".to_owned();
                let until = retry_after.and_then(|after| rate_limit_until(ctx.now(), after));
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
        check::evaluate(session.as_deref(), req, ctx).await
    }
}

fn configured(config: &Config, me: &User) -> Result<Configured, String> {
    let id = OpaqueId::try_from(me.username.clone()).map_err(|e| format!("user name: {e}"))?;
    let interval = Some(config.interval_minutes * 60);
    let display_name = me.realname.as_deref().and_then(account_name);
    let mut configured = Configured::ok().account(Account {
        id,
        name: account_name(&me.username),
        display_name,
    });
    for query in &config.queries {
        let id = format!("{QUERY_PREFIX}{}", query.name);
        configured = configured.scope(scope(&id, &query.name, "query", interval)?);
    }
    for owner in &config.owners {
        let id = format!("{OWNER_PREFIX}{owner}");
        let label = format!("Alerts of {owner}");
        configured = configured.scope(scope(&id, &label, "alerts", interval)?);
    }
    Ok(configured)
}

/// A Splunk user name is often an email, which the bridge keeps out of the names it shows.
fn account_name(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name.contains('@') {
        return None;
    }
    Some(name.chars().take(MAX_ACCOUNT_NAME).collect())
}

fn rate_limit_until(now: Timestamp, retry_after: Duration) -> Option<Timestamp> {
    if retry_after.is_zero() {
        return None;
    }
    now.as_jiff()
        .checked_add(retry_after.min(MAX_RETRY_AFTER))
        .ok()
        .map(Timestamp::from)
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
    fn the_account_name_is_never_an_email() {
        assert_eq!(account_name(" svc-zzz "), Some("svc-zzz".to_owned()));
        assert_eq!(account_name("Zed Ward"), Some("Zed Ward".to_owned()));
        assert_eq!(account_name("zed@example.com"), None);
        assert_eq!(account_name("  "), None);
        let long = "z".repeat(MAX_ACCOUNT_NAME + 10);
        assert_eq!(account_name(&long).unwrap().len(), MAX_ACCOUNT_NAME);
    }

    #[test]
    fn rate_limit_until_adds_and_caps_retry_after() {
        let now = Timestamp::parse("2026-12-15T10:00:00Z").unwrap();
        assert_eq!(rate_limit_until(now, Duration::ZERO), None);
        assert_eq!(
            rate_limit_until(now, Duration::from_secs(120)),
            Some(Timestamp::parse("2026-12-15T10:02:00Z").unwrap())
        );
        assert_eq!(
            rate_limit_until(now, Duration::from_secs(86_400)),
            Some(Timestamp::parse("2026-12-15T11:00:00Z").unwrap())
        );
    }
}
