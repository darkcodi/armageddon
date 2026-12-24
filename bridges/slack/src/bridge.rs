//! The bridge, as the SDK runs it.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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
use armageddon_proto::{ErrorCode, OpaqueId, ScopeId, Window};
use serde_json::json;
use tokio::sync::watch;

use crate::claude::{self, Call, Claude, Missing, Ran, Reply, one_line};
use crate::events::EVENT_KINDS;
use crate::scan::ScanResult;
use crate::settings::{self, Config, Read};
use crate::slack::{self, Profile};
use crate::{actions, requests, scan};

/// The scope of the messages that mention the person, in every channel.
pub const MENTIONS: &str = "mentions";
/// The scope of the person's direct and group messages.
pub const DMS: &str = "dms";
pub const CHANNEL_PREFIX: &str = "channel:";

/// After an outage.
const RETRY_CONFIGURE: Duration = Duration::from_secs(60);
/// After a problem the person fixes outside the bridge.
const RETRY_SETUP: Duration = Duration::from_secs(600);
/// A past window. A search page has 20 messages and each run takes seconds, so a week of busy
/// direct messages takes a minute or two, and a quiet week one run.
const HISTORY_STEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The runs' working folder, inside the bridge's own. It stays empty.
const WORKDIR: &str = "claude";
/// The bridge's mod, written there at each configure.
const MOD_DIR: &str = "mod";
/// A mark for each action key. They stay, so a key never writes twice.
const ACTIONS_DIR: &str = "actions";
const SEARCHED: [&str; 2] = ["/opt/homebrew/bin/claude", "/usr/local/bin/claude"];

/// A watched channel, as Slack names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub id: String,
    pub name: String,
}

/// A configured bridge: how it runs Claude Code, and who it reads as.
pub struct Session {
    pub claude: Claude,
    pub me: Profile,
    pub channels: Vec<Channel>,
    pub config: Config,
    /// The workspace's base URL, for links. Only a search's permalinks show it.
    pub workspace: Mutex<Option<String>>,
    /// How many live scans are at work.
    live: watch::Sender<usize>,
}

/// A live scan at work, until it is dropped.
pub(crate) struct Live<'a>(&'a watch::Sender<usize>);

impl Drop for Live<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|live| *live = live.saturating_sub(1));
    }
}

impl Session {
    pub fn new(claude: Claude, me: Profile, channels: Vec<Channel>, config: Config) -> Self {
        Self {
            claude,
            me,
            channels,
            config,
            workspace: Mutex::new(None),
            live: watch::Sender::new(0),
        }
    }

    pub(crate) fn begin_live(&self) -> Live<'_> {
        self.live.send_modify(|live| *live += 1);
        Live(&self.live)
    }

    /// Lets the live scans at work end first, for at most `most`.
    pub(crate) async fn give_way(&self, most: Duration) {
        let mut live = self.live.subscribe();
        // It doesn't matter whether they have ended: an import can't wait forever.
        let _ = tokio::time::timeout(most, live.wait_for(|live| *live == 0)).await;
    }

    pub fn workspace(&self) -> Option<String> {
        self.workspace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn learn_workspace(&self, url: &str) {
        let mut known = self
            .workspace
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if known.is_none() {
            *known = Some(url.to_owned());
        }
    }
}

#[derive(Default)]
struct RetryState {
    generation: u64,
    task: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Default)]
pub struct SlackBridge {
    session: Mutex<Option<Arc<Session>>>,
    retry: Arc<Mutex<RetryState>>,
}

impl Drop for SlackBridge {
    fn drop(&mut self) {
        self.cancel_retry();
    }
}

impl SlackBridge {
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

    fn cancel_retry(&self) {
        let mut state = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        if let Some(task) = state.task.take() {
            task.abort();
        }
    }

    /// The SDK runs configure again only when asked, so a problem needs a timer.
    fn retry_later(&self, after: Duration, ctx: &Ctx) {
        let mut state = self.retry.lock().unwrap_or_else(PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        if let Some(task) = state.task.take() {
            task.abort();
        }
        let generation = state.generation;
        let retry = self.retry.clone();
        let ctx = ctx.clone();
        let task = tokio::spawn(async move {
            ctx.sleep(after).await;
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
        });
        state.task = Some(task);
    }

    fn not_configured(&self, error: claude::Error, ctx: &Ctx) -> Configured {
        match error {
            claude::Error::NotFound => {
                Configured::needs_settings("No program at the Claude Code path: check it")
            }
            claude::Error::NotLoggedIn => {
                self.retry_later(RETRY_SETUP, ctx);
                Configured::needs_settings("Claude Code is not logged in: run claude, then /login")
            }
            claude::Error::NoSlack(why) => {
                self.retry_later(RETRY_SETUP, ctx);
                Configured::needs_settings(format!(
                    "Claude Code can't reach Slack ({why}): connect Slack in claude.ai (Settings, Connectors)"
                ))
            }
            claude::Error::NoMod(why) => {
                self.retry_later(RETRY_SETUP, ctx);
                Configured::needs_settings(format!(
                    "Claude Code did not run the bridge's mod ({why}): update Claude Code"
                ))
            }
            other => self.again(&other.to_string(), ctx),
        }
    }

    fn again(&self, why: &str, ctx: &Ctx) -> Configured {
        ctx.log(Level::Warn, format!("configure: {why}"));
        self.retry_later(RETRY_CONFIGURE, ctx);
        Configured::error(format!("{why}. Trying again in a minute"))
    }
}

impl Bridge for SlackBridge {
    fn options(&self) -> Options {
        Options {
            max_concurrent_scans: 3,
            history_step: HISTORY_STEP,
            ..Options::default()
        }
    }

    fn describe(&self) -> Describe {
        Describe::new("Slack", env!("CARGO_PKG_VERSION"), "slack")
            .display_name("Slack")
            .icon("message-square")
            .settings_schema(settings::schema())
            .event_kinds(EVENT_KINDS)
            .action_described(
                actions::REPLY,
                "Reply in a thread",
                "Post a reply in an existing Slack thread",
                [
                    actions::EXISTS,
                    actions::NOT_REPLIED_SINCE,
                    actions::SLACK_EXISTS,
                    actions::SLACK_NOT_REPLIED_SINCE,
                    actions::SLACK_THREAD_QUIET_SINCE,
                ],
            )
            .action_described(
                actions::SEND,
                "Post in a channel",
                "Post a new message to a Slack channel, DM, or user",
                [
                    actions::EXISTS,
                    actions::SLACK_EXISTS,
                    actions::SLACK_THREAD_QUIET_SINCE,
                ],
            )
            .action_described(
                actions::REACT,
                "React to a message",
                "Add an emoji reaction to a Slack message",
                [
                    actions::EXISTS,
                    actions::SLACK_EXISTS,
                    actions::SLACK_THREAD_QUIET_SINCE,
                ],
            )
            .request_described(
                "thread",
                "Read a thread",
                "Read all messages in a Slack thread by message ref",
                false,
                None,
            )
            .request_described(
                "search",
                "Search messages",
                "Search Slack messages across channels, DMs, or mentions",
                false,
                None,
            )
            .precondition_decl(
                actions::SLACK_EXISTS,
                [actions::REPLY, actions::SEND, actions::REACT],
                Some(json!({
                    "type": "object",
                    "properties": {
                        "target": {"type": "string", "description": "Slack message, channel, or user ref"},
                        "exists": {"type": "boolean", "default": true}
                    }
                })),
                "The Slack channel or message still exists",
                true,
            )
            .precondition_decl(
                actions::SLACK_NOT_REPLIED_SINCE,
                [actions::REPLY],
                Some(json!({
                    "type": "object",
                    "required": ["thread", "since"],
                    "properties": {
                        "thread": {"type": "string", "description": "Slack thread message ref"},
                        "since": {"type": "string", "format": "date-time", "description": "RFC 3339 timestamp"}
                    }
                })),
                "You have not replied in this thread since this time",
                true,
            )
            .precondition_decl(
                actions::SLACK_THREAD_QUIET_SINCE,
                std::iter::empty::<&str>(),
                Some(json!({
                    "type": "object",
                    "required": ["thread", "since"],
                    "properties": {
                        "thread": {"type": "string", "description": "Slack thread message ref"},
                        "since": {"type": "string", "format": "date-time", "description": "RFC 3339 timestamp"}
                    }
                })),
                "No one else has posted in the thread since this time",
                false,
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
        let program = match &config.claude_path {
            Some(path) if is_executable(path) => path.clone(),
            Some(_) => return self.not_configured(claude::Error::NotFound, ctx),
            None => match locate() {
                Some(path) => path,
                None => return Configured::needs_settings("Can't find Claude Code: set its path"),
            },
        };
        let workdir = ctx.state_dir().join(WORKDIR);
        if let Err(e) = std::fs::create_dir_all(&workdir) {
            return Configured::error(format!("Can't make the folder for Claude Code runs: {e}"));
        }
        let mod_dir = ctx.state_dir().join(MOD_DIR);
        if let Err(e) = claude::install_mod(&mod_dir) {
            return Configured::error(format!("Can't write the bridge's mod: {e}"));
        }
        let claude = Claude::new(program, workdir, mod_dir);
        let calls = first_calls(&config, ctx.now().as_jiff().as_second());
        let ran = match claude.run(&calls).await {
            Ok(ran) => ran,
            Err(e) => return self.not_configured(e, ctx),
        };
        let (me, channels) = match read_first(&config, &ran) {
            Ok(found) => found,
            Err(Unready::Channel(id)) => {
                return Configured::needs_settings(format!(
                    "Can't read channel {id}: check the id, and join the channel if it is private"
                ));
            }
            Err(Unready::Again(why)) => return self.again(&why, ctx),
        };
        let configured = match configured(&config, &me, &channels) {
            Ok(configured) => configured,
            Err(why) => return Configured::error(why),
        };
        let who = me.username.as_deref().unwrap_or(&me.id);
        ctx.log(
            Level::Info,
            format!("configured as {who}, {} channels", channels.len()),
        );
        self.set_session(Some(Arc::new(Session::new(claude, me, channels, config))));
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Scanned {
        let Some(session) = self.session() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        let result = scan::scan(&session, scope.id.as_str(), window).await;
        learn(&session, "scan", scope, &result, ctx);
        result.into_scanned()
    }

    async fn history(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Past {
        let Some(session) = self.session() else {
            return Scanned::failed(ErrorCode::Unavailable, "the bridge is not configured").into();
        };
        let limits = scan::Limits::default();
        let result = scan::history(&session, scope.id.as_str(), window, ctx.now(), limits).await;
        learn(&session, "history", scope, &result.read, ctx);
        result.into_past()
    }

    fn check_payload(&self, action: &ActionRequest) -> Vec<Problem> {
        actions::check(action)
    }

    async fn act(&self, action: &ActionRequest, ctx: &Ctx) -> Acted {
        let Some(session) = self.session() else {
            return Acted::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        let dir = ctx.state_dir().join(ACTIONS_DIR);
        let acting = actions::act(&session, action, &dir).await;
        if acting.needs_setup {
            ctx.reconfigure();
        }
        acting.acted
    }

    fn check_params(&self, call: &RequestCall) -> Vec<Problem> {
        requests::check(call, self.session().as_deref())
    }

    async fn request(&self, call: &RequestCall, ctx: &Ctx) -> Answered {
        let Some(session) = self.session() else {
            return Answered::failed(ErrorCode::Unavailable, "the bridge is not configured");
        };
        let reading = requests::read(&session, call).await;
        let kind = reading.kind;
        if let Ok(found) = &reading.outcome {
            for problem in &found.problems {
                ctx.log(Level::Warn, format!("{kind}: {problem}"));
            }
        }
        if let Some(url) = &reading.workspace {
            session.learn_workspace(url);
        }
        if reading.needs_setup {
            ctx.reconfigure();
        }
        reading.into_answered()
    }

    async fn check_preconditions(&self, req: &CheckRequest, ctx: &Ctx) -> CheckOutcome {
        let session = self.session();
        let checking = actions::check_preconditions(session.as_deref(), req).await;
        if let (Some(session), Some(url)) = (session.as_deref(), checking.workspace.as_deref()) {
            session.learn_workspace(url);
        }
        if checking.needs_setup {
            ctx.reconfigure();
        }
        checking.outcome
    }
}

/// Logs what a scan missed, and keeps what it shows about the workspace and the setup.
fn learn(session: &Session, what: &str, scope: &Scope, result: &ScanResult, ctx: &Ctx) {
    for missed in &result.missed {
        ctx.log(Level::Warn, format!("{what} {}: {missed}", scope.id));
    }
    ctx.log(
        Level::Debug,
        format!("{what} {}: {} events", scope.id, result.found.events.len()),
    );
    if let Some(url) = &result.workspace {
        session.learn_workspace(url);
    }
    if result
        .stopped
        .as_ref()
        .is_some_and(claude::Error::needs_setup)
    {
        ctx.reconfigure();
    }
}

/// Who the person is, and a look at each channel: does it exist, can they read it.
fn first_calls(config: &Config, now: i64) -> Vec<Call> {
    let mut calls = vec![Call::new(slack::READ_USER_PROFILE, slack::my_profile())];
    for id in &config.channels {
        // An empty second, so the answer holds the channel's name and no messages.
        let input = json!({
            "channel_id": id,
            "oldest": (now - 1).to_string(),
            "latest": now.to_string(),
            "limit": 1,
        });
        calls.push(Call::new(slack::READ_CHANNEL, input));
    }
    calls
}

#[derive(Debug, PartialEq, Eq)]
enum Unready {
    /// The person can't read this channel.
    Channel(String),
    /// Something else went wrong, and a later try can work.
    Again(String),
}

const CHANNEL_ACCESS_ERRORS: [&str; 7] = [
    "channel_not_found",
    "not_in_channel",
    "is_archived",
    "access_denied",
    "missing_scope",
    "restricted_action",
    "invalid_channel",
];

fn is_channel_access_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    CHANNEL_ACCESS_ERRORS
        .iter()
        .any(|needle| lower.contains(needle))
}

fn read_first(config: &Config, ran: &Ran) -> Result<(Profile, Vec<Channel>), Unready> {
    let mut replies = ran.replies.iter();
    let me = match replies.next() {
        Some(Ok(Reply::Ok(text))) => slack::parse_profile(text)
            .map_err(|why| Unready::Again(format!("Can't read your Slack profile: {why}")))?,
        Some(Ok(Reply::Failed(text))) => {
            return Err(Unready::Again(format!(
                "Slack refused to read your profile: {}",
                one_line(text)
            )));
        }
        Some(Err(missing)) => return Err(unread("your profile", missing)),
        None => return Err(Unready::Again("No answer for your profile".to_owned())),
    };
    let mut channels = Vec::new();
    for id in &config.channels {
        let name = match replies.next() {
            Some(Ok(Reply::Ok(text))) => {
                slack::parse_channel_name(text, id).map_err(|_| Unready::Channel(id.clone()))?
            }
            Some(Ok(Reply::Failed(text))) => {
                if is_channel_access_error(text) {
                    return Err(Unready::Channel(id.clone()));
                }
                return Err(Unready::Again(format!(
                    "Slack refused to read channel {id}: {}",
                    one_line(text)
                )));
            }
            Some(Err(missing)) => return Err(unread(&format!("channel {id}"), missing)),
            None => return Err(Unready::Again(format!("No answer for channel {id}"))),
        };
        channels.push(Channel {
            id: id.clone(),
            name,
        });
    }
    Ok((me, channels))
}

fn unread(what: &str, missing: &Missing) -> Unready {
    Unready::Again(format!("Can't read {what}: {missing}"))
}

fn configured(config: &Config, me: &Profile, channels: &[Channel]) -> Result<Configured, String> {
    let id = OpaqueId::try_from(me.id.clone()).map_err(|e| format!("user id: {e}"))?;
    let interval = Some(config.interval_minutes * 60);
    let mut configured = Configured::ok().account(Account {
        id,
        name: me.username.clone(),
        display_name: me.real_name.clone(),
    });
    if config.watch_mentions {
        let label = match &me.username {
            Some(name) => format!("Mentions of @{name}"),
            None => "My mentions".to_owned(),
        };
        configured = configured.scope(scope(MENTIONS, &label, "mentions", interval)?);
    }
    if config.watch_dms {
        configured = configured.scope(scope(DMS, "My direct messages", "dms", interval)?);
    }
    for channel in channels {
        let id = format!("{CHANNEL_PREFIX}{}", channel.id);
        let label = format!("#{}", channel.name);
        configured = configured.scope(scope(&id, &label, "channel", interval)?);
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

/// The daemon can run with a short PATH, so the usual install folders are searched too.
pub fn locate() -> Option<PathBuf> {
    let path = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    candidates(path.as_deref(), home.as_deref())
        .into_iter()
        .find(|p| is_executable(p))
}

fn candidates(path: Option<&OsStr>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = path
        .map(|p| {
            std::env::split_paths(p)
                // A relative entry would find a program in whatever folder the daemon is in.
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("claude"))
                .collect()
        })
        .unwrap_or_default();
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        found.push(home.join(".local/bin/claude"));
    }
    found.extend(SEARCHED.iter().map(PathBuf::from));
    found
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(channels: &[&str]) -> Config {
        Config {
            channels: channels.iter().map(|c| c.to_string()).collect(),
            watch_dms: true,
            watch_mentions: true,
            interval_minutes: 2,
            claude_path: None,
        }
    }

    fn ran(replies: Vec<Result<Reply, Missing>>) -> Ran {
        Ran { replies }
    }

    fn profile() -> Reply {
        Reply::Ok(
            json!({"result": "User ID: U07ZZZ0WARD\nUsername: zzz\nReal Name: Zed Ward\n"})
                .to_string(),
        )
    }

    fn channel(header: &str) -> Reply {
        Reply::Ok(json!({"messages": format!("{header}\n\n")}).to_string())
    }

    #[test]
    fn the_first_calls_read_the_profile_and_an_empty_second_of_each_channel() {
        let calls = first_calls(&config(&["C06NKSERR6V"]), 1797328800);
        assert_eq!(
            calls,
            [
                Call::new(slack::READ_USER_PROFILE, slack::my_profile()),
                Call::new(
                    slack::READ_CHANNEL,
                    json!({"channel_id": "C06NKSERR6V", "oldest": "1797328799",
                           "latest": "1797328800", "limit": 1})
                ),
            ]
        );
    }

    #[test]
    fn the_first_replies_give_the_person_and_the_channel_names() {
        let config = config(&["C06NKSERR6V"]);
        let ran = ran(vec![
            Ok(profile()),
            Ok(channel("Channel: #pay-team (C06NKSERR6V)")),
        ]);
        let (me, channels) = read_first(&config, &ran).unwrap();
        assert_eq!(me.id, "U07ZZZ0WARD");
        assert_eq!(
            channels,
            [Channel {
                id: "C06NKSERR6V".into(),
                name: "pay-team".into()
            }]
        );
    }

    #[test]
    fn a_channel_the_person_can_not_read_needs_settings() {
        let config = config(&["C06NKSERR6V"]);
        for err in [
            "channel_not_found",
            "not_in_channel",
            "is_archived",
            "access_denied",
            "missing_scope",
            "restricted_action",
            "invalid_channel",
        ] {
            let refused = ran(vec![Ok(profile()), Ok(Reply::Failed(err.into()))]);
            assert_eq!(
                read_first(&config, &refused),
                Err(Unready::Channel("C06NKSERR6V".into())),
                "{err}"
            );
        }
        let other = ran(vec![
            Ok(profile()),
            Ok(channel("Channel: #other (C0OTHER0001)")),
        ]);
        assert_eq!(
            read_first(&config, &other),
            Err(Unready::Channel("C06NKSERR6V".into()))
        );
    }

    #[test]
    fn a_transient_channel_error_is_tried_again_later() {
        let config = config(&["C06NKSERR6V"]);
        for err in [
            "ratelimited",
            "rate_limited",
            "service_unavailable",
            "timeout",
            "internal_error",
            "fatal_error",
        ] {
            let transient = ran(vec![Ok(profile()), Ok(Reply::Failed(err.into()))]);
            assert_eq!(
                read_first(&config, &transient),
                Err(Unready::Again(format!(
                    "Slack refused to read channel C06NKSERR6V: {err}"
                ))),
                "{err}"
            );
        }
    }

    #[test]
    fn a_call_with_no_answer_is_tried_again_later() {
        let config = config(&["C06NKSERR6V"]);
        let lost = Missing {
            why: "the call failed: socket hang up".into(),
            maybe_sent: true,
        };
        let skipped = ran(vec![Ok(profile()), Err(lost.clone())]);
        assert_eq!(
            read_first(&config, &skipped),
            Err(Unready::Again(
                "Can't read channel C06NKSERR6V: the call failed: socket hang up".into()
            ))
        );
        let broke = ran(vec![Err(lost.clone()), Err(lost)]);
        assert_eq!(
            read_first(&config, &broke),
            Err(Unready::Again(
                "Can't read your profile: the call failed: socket hang up".into()
            ))
        );
    }

    #[test]
    fn claude_is_searched_in_path_then_in_the_usual_folders() {
        let path = std::env::join_paths(["/usr/bin", "relative/bin", "/bin"]).unwrap();
        let found = candidates(Some(&path), Some(Path::new("/Users/zzz")));
        assert_eq!(
            found,
            [
                "/usr/bin/claude",
                "/bin/claude",
                "/Users/zzz/.local/bin/claude",
                "/opt/homebrew/bin/claude",
                "/usr/local/bin/claude"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(candidates(None, None).len(), 2);
    }
}
