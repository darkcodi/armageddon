//! The bridge, as the SDK runs it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_bridge::sdk::{
    Answered, Bridge, Configured, Ctx, Describe, Level, Scanned, Settings,
};
use armageddon_proto::error::Problem;
use armageddon_proto::hello::{Account, Scope};
use armageddon_proto::requests::RequestCall;
use armageddon_proto::{BridgeState, ErrorCode, OpaqueId, ScopeId, Window};

use crate::client::{self, Splunk, User};
use crate::events::EVENT_KINDS;
use crate::requests::{self, TABLE};
use crate::scan;
use crate::settings::{self, Config, Read};

/// The scope of one watched query: the prefix, then the query's name.
pub const QUERY_PREFIX: &str = "query:";
/// The scope of one Splunk user's fired alerts: the prefix, then the user's name.
pub const OWNER_PREFIX: &str = "owner:";

const RETRY_CONFIGURE: Duration = Duration::from_secs(60);
const MAX_ACCOUNT_NAME: usize = 100;

/// A configured bridge: the client, and who it reads as.
pub struct Session {
    pub splunk: Splunk,
    pub me: User,
    pub config: Config,
}

#[derive(Default)]
pub struct SplunkBridge {
    session: Mutex<Option<Arc<Session>>>,
    retrying: Arc<AtomicBool>,
    /// A scan was rate-limited, and the state says so until a scan goes through.
    limited: AtomicBool,
}

impl SplunkBridge {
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
                self.retry_later(ctx);
                Configured::error(format!("{other}. Trying again in a minute"))
            }
        }
    }
}

impl Bridge for SplunkBridge {
    fn describe(&self) -> Describe {
        Describe::new("Splunk", env!("CARGO_PKG_VERSION"), "splunk")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .request_labelled("search", "Search logs with SPL")
            .request_labelled("thread", "Lines around a log line")
            .request_labelled("object", "A log line or a watched query")
            .vendor_request(
                TABLE,
                "Run SPL that makes a table",
                requests::table_params_schema(),
                requests::table_result_schema(),
            )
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
            Err(e) => return self.not_configured(e, ctx),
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
        self.set_session(Some(Arc::new(Session { splunk, me, config })));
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
                let message = "Rate-limited by Splunk".to_owned();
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
}
