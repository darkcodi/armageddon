//! The words for bridges (DESIGN, Bridge states): every state's line, the health line, and the
//! durations, kinds and intervals they use. The daemon sends states and facts. Messages and
//! refusal problems are shown as plain text.

use armageddon_proto::Timestamp as Wire;
use armageddon_proto::local_api::bridges::TestResult;
use armageddon_proto::local_api::bridges::{BlockedReason, Exit, HelloRefused, SpawnFailure};
use armageddon_proto::local_api::wire::KeyringFailure;
use armageddon_proto::local_api::{
    Bridge, BridgeStatus, CallFailure, Mode, ScopeCoverage, ScopeHealth,
};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use crate::bridges::timeline::{Kind as PieceKind, Piece};
use crate::clock::when;

/// A line's glyph, which also colours its words (DESIGN, Bridge states: Glyphs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Glyph {
    /// ✓ circle-check, green. The list draws none: only what is wrong stands out there.
    Good,
    /// ◌ circle-dashed, in the degraded violet.
    Degraded,
    /// ● the needs dot.
    Needs,
    /// ✕ circle-x, red.
    Failed,
    /// ⟳ the spinner.
    Working,
    /// – no glyph: the line is muted.
    #[default]
    None,
}

/// A state's line: its glyph, its words, when it ends (" until 11:40") in their colour, and
/// what follows them muted (" · acts as @zzz"). The words can be the bridge's own message, of
/// any length: they are what an ellipsis takes, never `until` or `after`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub glyph: Glyph,
    pub words: String,
    pub until: String,
    pub after: String,
}

impl Line {
    fn new(glyph: Glyph, words: impl Into<String>) -> Self {
        Self {
            glyph,
            words: words.into(),
            ..Self::default()
        }
    }

    /// `message`, else `otherwise`, until `until` (" until 11:40", or nothing).
    fn message(glyph: Glyph, message: Option<&str>, otherwise: &str, until: String) -> Self {
        Self {
            until,
            ..Self::new(glyph, message.unwrap_or(otherwise))
        }
    }
}

/// What a bridge's state asks of the person on its page, beside Test, Scan now and Restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Its token is missing, unreadable or refused: Regenerate…, through its dialog.
    Regenerate,
    /// A removal that didn't finish: Remove, with no dialog, since it was confirmed once.
    FinishRemoving,
}

/// The time words a line needs: now, and the zone its times are said in.
#[derive(Clone, Copy, Debug)]
pub struct At<'a> {
    pub now: Timestamp,
    pub tz: &'a TimeZone,
}

impl At<'_> {
    fn when(&self, at: Wire) -> String {
        when(at.as_jiff(), self.now, self.tz)
    }

    fn until(&self, until: Option<Wire>) -> String {
        until
            .map(|u| format!(" until {}", self.when(u)))
            .unwrap_or_default()
    }

    fn since(&self, since: Wire) -> String {
        duration(self.now.duration_since(since.as_jiff()))
    }
}

/// A duration as the app says one (DESIGN, Bridge states: Durations): "0.4 s" under 10 s, "42 s"
/// under a minute, "25 min" under an hour, "1 h 9 min" or "3 h" under 48 h, then "2 d". Each
/// rounds down; a negative one is 0.
pub fn duration(d: SignedDuration) -> String {
    let ms = d.as_millis().max(0);
    let s = ms / 1000;
    match s {
        _ if s < 10 => format!("{}.{} s", ms / 1000, ms % 1000 / 100),
        _ if s < 60 => format!("{s} s"),
        _ if s < 3600 => format!("{} min", s / 60),
        _ if s < 48 * 3600 => match (s / 3600, s % 3600 / 60) {
            (h, 0) => format!("{h} h"),
            (h, m) => format!("{h} h {m} min"),
        },
        _ => format!("{} d", s / 86_400),
    }
}

fn scopes(n: u32) -> String {
    match n {
        1 => "1 scope".into(),
        n => format!("{n} scopes"),
    }
}

/// An ok bridge's line, from its scopes: failing, then stale, then fresh.
fn from_scopes(bridge: &Bridge, at: At) -> Option<Line> {
    let c = bridge.coverage;
    if c.broken > 0 {
        let keeps = if c.broken == 1 { "keeps" } else { "keep" };
        return Some(Line::new(
            Glyph::Failed,
            format!("{} {keeps} failing", scopes(c.broken)),
        ));
    }
    if c.stale > 0 {
        let words = match c.behind_since {
            Some(since) => format!("No complete scan for {}", at.since(since)),
            None => "No complete scan".into(),
        };
        return Some(Line::new(Glyph::Degraded, words));
    }
    None
}

fn fresh(bridge: &Bridge) -> String {
    match bridge.coverage.fresh {
        0 => "Connected".into(),
        1 => "1 scope, fresh".into(),
        n => format!("{n} scopes, all fresh"),
    }
}

fn program(bridge: &Bridge) -> &str {
    match &bridge.mode {
        Mode::Command(c) => &c.program,
        Mode::Builtin { builtin } => builtin.label(),
        Mode::Url { .. } => "",
    }
}

fn starting(bridge: &Bridge) -> Line {
    match bridge.mode {
        Mode::Command(_) | Mode::Builtin { .. } => Line::new(Glyph::Working, "Starting"),
        Mode::Url { .. } => Line::new(Glyph::Working, "Waiting for it to connect"),
    }
}

/// The program's explicit reasons for exiting (SPEC §7.2) take precedence over a refusal.
fn refusal(status: &BridgeStatus) -> Option<&HelloRefused> {
    match status {
        BridgeStatus::Exited {
            exit: Exit::Code { code: 75 | 78 } | Exit::SpawnFailed { .. },
            ..
        } => None,
        BridgeStatus::Starting { hello_refused, .. }
        | BridgeStatus::Exited { hello_refused, .. } => hello_refused.as_ref(),
        _ => None,
    }
}

fn problems(refused: &HelloRefused) -> impl Iterator<Item = String> + '_ {
    refused.problems.iter().map(|p| {
        if p.path.is_empty() {
            p.message.clone()
        } else {
            format!("{}: {}", p.path, p.message)
        }
    })
}

fn refused_line(first: Option<String>) -> String {
    match first {
        Some(problem) => format!("Its hello was refused: {problem}"),
        None => "Its hello was refused".into(),
    }
}

/// A locked keyring or an older daemon's unspecified problem can still clear by itself.
pub(super) fn keyring_words(
    failure: Option<&KeyringFailure>,
) -> Option<(&'static str, &'static str)> {
    use KeyringFailure as K;
    Some(match failure? {
        K::NoAnswer | K::Refused => return None,
        K::Absent => (
            "No keyring",
            "Armageddon can't reach the keyring, so it can't read its token",
        ),
        K::Unreadable => (
            "Token unreadable",
            "The keyring gave back a token Armageddon can't read",
        ),
        K::Incomplete => (
            "Secret missing",
            "Secret missing. Edit the connection to replace or remove it.",
        ),
        K::Failed | K::Other(_) => ("Keyring failed", "The keyring couldn't give its token"),
    })
}

/// An exit's words: the list's short ones, and the page's whole ones.
fn exited(bridge: &Bridge, exit: &Exit, said_hello: bool) -> (String, String) {
    let program = program(bridge);
    let (short, whole) = match exit {
        Exit::Signal { signal } => (
            format!("Ended by signal {signal}"),
            format!("The program was ended by signal {signal}"),
        ),
        Exit::Code { code: 75 } => (
            "Another copy is running".into(),
            "Another copy of the program holds its folder".into(),
        ),
        // EX_CONFIG: the program says its configuration is wrong.
        Exit::Code { code: 78 } => (
            "Not set up right".into(),
            "The program says it isn't set up right".into(),
        ),
        Exit::Code { .. } if !said_hello => (
            "Stopped before it said hello".into(),
            "The program stopped before it said hello".into(),
        ),
        Exit::Code { code } => (
            format!("Stopped with status {code}"),
            format!("The program stopped with status {code}"),
        ),
        Exit::SpawnFailed { failure } => match failure {
            SpawnFailure::NotFound => (
                "Program not found".into(),
                format!("Armageddon couldn't find {program}"),
            ),
            SpawnFailure::PermissionDenied => (
                "Not allowed to run".into(),
                format!("Armageddon isn't allowed to run {program}"),
            ),
            SpawnFailure::Other => (
                "Couldn't start".into(),
                format!("Armageddon couldn't start {program}"),
            ),
        },
    };
    (short, whole)
}

/// The bridge's line in Settings › Bridges (frame `bridges`).
pub fn list_line(bridge: &Bridge, at: At) -> Line {
    use Glyph as G;
    if is_off(bridge) {
        return Line::new(G::None, "Off");
    }
    match &bridge.status {
        status if refusal(status).is_some() => Line::new(G::Failed, "Hello refused"),
        BridgeStatus::Starting { .. } => {
            from_scopes(bridge, at).unwrap_or_else(|| starting(bridge))
        }
        BridgeStatus::Ok { .. } => {
            from_scopes(bridge, at).unwrap_or_else(|| Line::new(G::Good, fresh(bridge)))
        }
        BridgeStatus::Degraded { message, until, .. } => Line::message(
            G::Degraded,
            message.as_deref(),
            "Working partly",
            at.until(*until),
        ),
        BridgeStatus::NeedsSettings { .. } => Line::new(G::Needs, "Needs settings"),
        BridgeStatus::Error { message, until, .. } => Line::message(
            G::Failed,
            message.as_deref(),
            "Not working",
            at.until(*until),
        ),
        BridgeStatus::Stopped { .. } => Line::new(G::None, "Off"),
        BridgeStatus::Unreachable {
            failure: Some(CallFailure::Unauthorized),
            ..
        } => Line::new(G::Failed, "Token refused"),
        BridgeStatus::Unreachable { .. } => Line::new(G::Failed, "Not answering"),
        BridgeStatus::Exited {
            exit, said_hello, ..
        } => Line::new(G::Failed, exited(bridge, exit, *said_hello).0),
        BridgeStatus::Blocked {
            reason, keyring, ..
        } => match reason {
            BlockedReason::TokenMissing => Line::new(G::Failed, "Token missing"),
            BlockedReason::KeyringUnavailable => match keyring_words(keyring.as_ref()) {
                Some((short, _)) => Line::new(G::Failed, short),
                None => Line::new(G::Degraded, "Waiting for the keyring"),
            },
        },
        BridgeStatus::Removing { .. } => Line::new(G::Failed, "Removal didn't finish"),
    }
}

/// Whether the bridge reads Off. A disabled bridge is stopped (DESIGN, Bridge states: "Which
/// row"), all but one whose removal didn't finish: it is disabled too, and has its own row.
pub fn is_off(bridge: &Bridge) -> bool {
    !bridge.enabled && !matches!(bridge.status, BridgeStatus::Removing { .. })
}

/// The page's Remove: "Remove bridge…", which asks first, or "Remove" for a removal that didn't
/// finish, which was confirmed once and goes on with no dialog.
pub fn remove_label(bridge: &Bridge) -> &'static str {
    match action(bridge) {
        Some(Action::FinishRemoving) => "Remove",
        _ => "Remove bridge…",
    }
}

/// The line under a bridge's page title (frames `bridge-overview`, `bridge-coverage`), with
/// " · acts as @zzz" after it when the bridge's hello named an account.
pub fn head_line(bridge: &Bridge, at: At) -> Line {
    use Glyph as G;
    let mut line = match &bridge.status {
        _ if is_off(bridge) => Line::new(G::None, "Off"),
        BridgeStatus::Ok { message, until, .. } => {
            from_scopes(bridge, at).unwrap_or_else(|| match message {
                Some(m) => Line::message(G::Good, Some(m), "", at.until(*until)),
                None => Line::new(G::Good, "Connected"),
            })
        }
        BridgeStatus::NeedsSettings { message, until, .. } => match message {
            Some(m) => Line::message(G::Needs, Some(m), "", at.until(*until)),
            None => Line::new(G::Needs, "Needs settings"),
        },
        BridgeStatus::Starting {
            hello_refused: Some(r),
            ..
        } => Line::new(G::Failed, refused_line(problems(r).next())),
        BridgeStatus::Unreachable { since, failure, .. } => {
            let since = at.when(bridge.last_seen_at.unwrap_or(*since));
            let words = match failure {
                Some(CallFailure::Unauthorized) => {
                    format!("Refusing Armageddon's token since {since}")
                }
                Some(reason) => format!("Not answering since {since} · {}", reason.words()),
                None => format!("Not answering since {since}"),
            };
            Line::new(G::Failed, words)
        }
        BridgeStatus::Exited {
            exit,
            said_hello,
            restart_at,
            ..
        } => {
            let mut words = match refusal(&bridge.status) {
                Some(r) => refused_line(problems(r).next()),
                None => exited(bridge, exit, *said_hello).1,
            };
            if let Some(restart_at) = restart_at {
                if restart_at.as_jiff().duration_since(at.now) <= SignedDuration::from_secs(60) {
                    words.push_str(" · starting again");
                } else {
                    words.push_str(&format!(" · starting again at {}", at.when(*restart_at)));
                }
            }
            Line::new(G::Failed, words)
        }
        BridgeStatus::Blocked {
            reason, keyring, ..
        } => match reason {
            BlockedReason::TokenMissing => {
                Line::new(G::Failed, "Its token is gone from the keyring")
            }
            BlockedReason::KeyringUnavailable => match keyring_words(keyring.as_ref()) {
                Some((_, whole)) => Line::new(G::Failed, whole),
                None => Line::new(G::Degraded, "Waiting for the keyring to unlock"),
            },
        },
        BridgeStatus::Removing { .. } => Line::new(G::Failed, "Removing it didn't finish"),
        _ => list_line(bridge, at),
    };
    if let Some(who) = acts_as(bridge) {
        line.after = format!(" · acts as {who}");
    }
    line
}

/// Who the bridge acts as, "@zzz", when its hello named an account.
fn acts_as(bridge: &Bridge) -> Option<String> {
    let account = bridge.hello.as_ref()?.account.as_ref()?;
    let name = account
        .name
        .as_deref()
        .or(account.display_name.as_deref())?;
    let at_sign = if account.name.is_some() && !name.starts_with('@') {
        "@"
    } else {
        ""
    };
    Some(format!("{at_sign}{name}"))
}

/// The last step of Add bridge (frames `bridge-add-3*`): its glyph, its title and the line under
/// it (DESIGN, Bridge states: the last step's column). `None` before the bridge shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    pub glyph: Glyph,
    pub title: String,
    pub line: String,
    /// Multiple refusal problems go below the line. A single one fits in the line itself.
    pub problems: Vec<String>,
}

impl Last {
    fn new(glyph: Glyph, title: String, line: impl Into<String>) -> Self {
        Self {
            glyph,
            title,
            line: line.into(),
            problems: Vec::new(),
        }
    }
}

/// The last step's words for `bridge` as it stands.
pub fn last_step(bridge: &Bridge) -> Last {
    use Glyph as G;
    let name = &bridge.name;
    let failed = |line: String| Last::new(G::Failed, format!("Couldn't connect to {name}"), line);
    if let Some(r) = refusal(&bridge.status) {
        let mut problems = problems(r).collect::<Vec<_>>();
        let inline = if problems.len() == 1 {
            problems.pop()
        } else {
            None
        };
        return Last {
            problems,
            ..failed(refused_line(inline))
        };
    }
    let connected = |glyph, line: String| Last::new(glyph, format!("{name} is connected"), line);
    let version = bridge
        .hello
        .as_ref()
        .map(|h| format!("Version {}", h.version))
        .unwrap_or_default();
    match &bridge.status {
        BridgeStatus::NeedsSettings { .. } if bridge.hello.is_some() => {
            connected(G::Needs, format!("{version} · it needs its settings"))
        }
        BridgeStatus::Ok { .. } | BridgeStatus::Degraded { .. } if bridge.hello.is_some() => {
            let line = match acts_as(bridge) {
                Some(who) => format!("{version} · acts as {who}"),
                None => version,
            };
            connected(G::Good, line)
        }
        BridgeStatus::Error { message, .. } => failed(
            message
                .clone()
                .unwrap_or_else(|| "It says it isn't working".into()),
        ),
        BridgeStatus::Unreachable {
            failure: Some(CallFailure::Unauthorized),
            ..
        } => failed("It refused Armageddon's token".into()),
        BridgeStatus::Unreachable { .. } => failed("It stopped answering".into()),
        BridgeStatus::Exited {
            exit, said_hello, ..
        } => failed(exited(bridge, exit, *said_hello).1),
        BridgeStatus::Blocked {
            reason, keyring, ..
        } => match reason {
            BlockedReason::TokenMissing => failed("Its token is gone from the keyring".into()),
            BlockedReason::KeyringUnavailable => match keyring_words(keyring.as_ref()) {
                Some((_, whole)) => failed(whole.into()),
                None => Last::new(
                    G::Degraded,
                    "Waiting for the keyring to unlock".into(),
                    "It goes on by itself once the keyring opens",
                ),
            },
        },
        BridgeStatus::Removing { .. } => failed("Removing it didn't finish".into()),
        _ => Last::new(
            G::Working,
            format!("Waiting for {name} to connect…"),
            match bridge.mode {
                Mode::Command(_) | Mode::Builtin { .. } => "This usually takes a few seconds",
                Mode::Url { .. } => "It connects once it has the token",
            },
        ),
    }
}

/// How the program ended, as the last step says it under its log: "exited with status 2 after
/// 0.4 s", "ended by signal 9 after 1 h 9 min", or the system's own words when it couldn't be
/// started.
pub fn ended(status: &BridgeStatus) -> Option<String> {
    use armageddon_proto::local_api::bridges::{DaemonEvent, Event, LogLine};
    let BridgeStatus::Exited {
        since,
        exit,
        started_at,
        last_lines,
        ..
    } = status
    else {
        return None;
    };
    let after = duration(since.as_jiff().duration_since(started_at.as_jiff()));
    Some(match exit {
        Exit::Code { code } => format!("exited with status {code} after {after}"),
        Exit::Signal { signal } => format!("ended by signal {signal} after {after}"),
        Exit::SpawnFailed { .. } => last_lines.iter().rev().find_map(|line| match line {
            LogLine::Daemon(d) => match &d.event {
                Event::Known(DaemonEvent::SpawnFailed { os_error, .. }) => Some(os_error.clone()),
                _ => None,
            },
            _ => None,
        })?,
    })
}

/// Joins a bridge's labels as one sentence: the first as it is, the rest with a small first
/// letter unless the next is a capital too ("Page comments, mentions of @zzz", "Find MRs").
fn sentence(labels: impl IntoIterator<Item = String>) -> Option<String> {
    let mut out = String::new();
    for (i, label) in labels.into_iter().enumerate() {
        if i == 0 {
            out.push_str(&label);
            continue;
        }
        out.push_str(", ");
        let mut chars = label.chars();
        let first = chars.next();
        let second = chars.clone().next();
        match first {
            Some(c) if !second.is_some_and(char::is_uppercase) => {
                out.extend(c.to_lowercase());
                out.push_str(chars.as_str());
            }
            _ => out.push_str(&label),
        }
    }
    (!out.is_empty()).then_some(out)
}

/// What a bridge can do (frame `bridge-settings-full`'s What it can do, and the last step's
/// facts in `bridge-add-3`): what it reports (its event kinds, in SPEC §15.1's words, mentions
/// last), what it can do (its action kinds' labels) and what it answers (its request kinds: a
/// label when it gave one, else the app's words for a standard kind). A kind with no words
/// shows its id; `test.*` kinds and `scan` are the daemon's, and left out. A row with nothing in
/// it isn't drawn.
pub fn facts(bridge: &Bridge) -> Vec<(&'static str, String)> {
    use armageddon_proto::vocab::StandardRequestKind as K;
    let Some(hello) = &bridge.hello else {
        return Vec::new();
    };
    let reports = reports(
        hello.event_kinds.iter().map(|k| k.as_str()),
        hello.system.as_str(),
        acts_as(bridge).as_deref(),
    );
    let can_do = sentence(
        hello
            .action_kinds
            .iter()
            .filter(|a| !is_test(a.kind.as_str()))
            .map(|a| {
                if a.label.trim().is_empty() {
                    a.kind.as_str().to_owned()
                } else {
                    a.label.clone()
                }
            }),
    );
    let answers = sentence(hello.request_kinds.iter().filter_map(|r| {
        let kind = r.kind.as_str();
        let standard = K::parse(kind);
        if matches!(standard, Some(K::Scan | K::TestPing)) || is_test(kind) {
            return None;
        }
        r.label.clone().or_else(|| {
            Some(
                match standard {
                    Some(K::Search) => "Search",
                    Some(K::Thread) => "Read a thread",
                    Some(K::Object) => "Read an item",
                    Some(K::ChangeDiff) => "Read a change",
                    Some(K::Scan | K::TestPing) => return None,
                    None => kind,
                }
                .to_owned(),
            )
        })
    }));
    [
        ("Reports", reports),
        ("Can do", can_do),
        ("Answers", answers),
    ]
    .into_iter()
    .filter_map(|(what, words)| Some((what, words?)))
    .collect()
}

/// A kind the daemon keeps to itself: `test.*`.
fn is_test(kind: &str) -> bool {
    kind.starts_with("test.")
}

/// What a bridge reports, from its event kinds in its hello's order, in SPEC §15.1's words:
/// each said once, mentions of the person last ("Merge requests, pipelines, comments, mentions
/// of @zzz"). `system` names changes (GitLab's merge requests, GitHub's pull requests).
pub fn reports<'a>(
    kinds: impl IntoIterator<Item = &'a str>,
    system: &str,
    handle: Option<&str>,
) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    let mut mentions = false;
    for kind in kinds {
        let (family, name) = kind.split_once('.').unwrap_or((kind, ""));
        let said = match (family, name) {
            ("test", _) => continue,
            ("message", "mention") | ("ticket", "mentioned") => {
                mentions = true;
                continue;
            }
            ("message", "dm") => "Direct messages",
            ("message", "channel") => "Channel messages",
            ("message", "thread_reply") => "Thread replies",
            ("ticket", "created" | "assigned" | "transitioned" | "updated") => "Tickets",
            ("ticket" | "change", "commented") => "Comments",
            ("change", _) if system == "gitlab" || system.starts_with("gitlab-") => {
                "Merge requests"
            }
            ("change", _) if system == "github" || system.starts_with("github-") => "Pull requests",
            ("change", _) => "Changes",
            ("pipeline", _) => "Pipelines",
            ("deploy", _) => "Deploys",
            ("alert", _) => "Alerts",
            ("query", _) => "Query results",
            _ => kind,
        };
        if !words.iter().any(|w| w == said) {
            words.push(said.to_owned());
        }
    }
    if mentions {
        // The first of the sentence keeps its capital.
        let first = if words.is_empty() {
            "Mentions"
        } else {
            "mentions"
        };
        words.push(match handle {
            Some(handle) => format!("{first} of {handle}"),
            None => first.to_owned(),
        });
    }
    sentence(words)
}

/// Settings' "Restart required" line, after its title: what changed and when it is used
/// (DESIGN, Bridges). One changed field is named by its title ("the new base URL"); more are
/// "the new settings". A command bridge's is used after a restart, which its bar's Restart
/// starts; a URL bridge's once it restarts where it runs.
pub fn restart_line(name: &str, command: bool, changed: &[String]) -> String {
    let what = match changed {
        [one] => format!("the new {} is", small_first(one)),
        _ => "the new settings are".to_owned(),
    };
    if command {
        format!("{what} used after a restart")
    } else {
        format!("{what} used once {name} restarts where it runs")
    }
}

/// `words` with a small first letter, unless its second is a capital too ("Base URL" → "base
/// URL", "API key" stays).
fn small_first(words: &str) -> String {
    let mut chars = words.chars();
    let first = chars.next();
    let second = chars.clone().next();
    match first {
        Some(c) if !second.is_some_and(char::is_uppercase) => {
            c.to_lowercase().chain(chars).collect()
        }
        _ => words.to_owned(),
    }
}

/// Why Save didn't save, under the form (DESIGN, Bridges). A 409 and a 422 aren't said here:
/// they show as the "Changed elsewhere" bar and under the fields.
pub fn save_error(error: &crate::api::client::CallError, name: &str) -> String {
    use crate::api::client::CallError;
    use armageddon_proto::local_api::{ApiErrorCode, CallFailure};
    match error {
        CallError::Api(e) => match (&e.code, &e.details.failure) {
            (ApiErrorCode::Unavailable, Some(CallFailure::Timeout)) => {
                format!("{name} didn't answer in time. Its settings may have changed")
            }
            (ApiErrorCode::Unavailable, _) => {
                format!("{name} can't be reached, so nothing was saved")
            }
            (ApiErrorCode::Forbidden, _) => "This app can't change settings".to_owned(),
            (code, _) => format!("Couldn't save: {code}"),
        },
        CallError::NotAllowed => "This app can't change settings".to_owned(),
        other => format!("Couldn't save: {other}"),
    }
}

/// A daemon line of a bridge's log, in the app's words (DESIGN, Bridges): "Started", "Stopping
/// (restart)", "Killed 5 s after it was asked to stop", "Exited with status 2 after 0.4 s",
/// "Starting again at 11:40", "Couldn't start: {os_error}". One the app doesn't know is its
/// kind.
pub fn daemon_line(event: &armageddon_proto::local_api::bridges::Event, at: At) -> String {
    use armageddon_proto::local_api::bridges::{DaemonEvent as E, Event, StopReason as R};
    let event = match event {
        Event::Known(event) => event,
        Event::Other(kind) => return kind.clone(),
    };
    match event {
        E::Started => "Started".to_owned(),
        E::Stopping { reason } => {
            let why = match reason {
                R::Disabled => "turned off",
                R::Restart => "restart",
                R::Update => "update",
                R::Regenerate => "new token",
                R::Removed => "removed",
                R::Shutdown => "Armageddon stopping",
            };
            format!("Stopping ({why})")
        }
        E::Killed { after_seconds } => {
            // Whole seconds: "5 s", not the "5.0 s" of a measured duration.
            let after = if *after_seconds < 60 {
                format!("{after_seconds} s")
            } else {
                duration(SignedDuration::from_secs(i64::from(*after_seconds)))
            };
            format!("Killed {after} after it was asked to stop")
        }
        E::Exited { exit, ran_ms } => {
            let after = duration(SignedDuration::from_millis(
                i64::try_from(*ran_ms).unwrap_or(i64::MAX),
            ));
            match exit {
                Exit::Code { code } => format!("Exited with status {code} after {after}"),
                Exit::Signal { signal } => format!("Ended by signal {signal} after {after}"),
                Exit::SpawnFailed { .. } => "Couldn't start".to_owned(),
            }
        }
        E::RestartScheduled { at: when_at } => {
            format!(
                "Starting again at {}",
                when(when_at.as_jiff(), at.now, at.tz)
            )
        }
        E::SpawnFailed { os_error, .. } => format!("Couldn't start: {os_error}"),
        E::Anomaly { what, .. } => {
            let mut chars = what.chars();
            chars
                .next()
                .into_iter()
                .flat_map(char::to_uppercase)
                .chain(chars)
                .collect()
        }
        E::LeftoverEnded { pid } => format!("Ended the copy the last run left (pid {pid})"),
        E::StateDirHeld { holder: Some(pid) } => {
            format!("Another copy holds its folder (pid {pid})")
        }
        E::StateDirHeld { holder: None } => "Another copy holds its folder".to_owned(),
        E::SettingsSecretDropped { fields, more } => match (fields.as_slice(), *more) {
            ([], _) => "Its settings held a secret's value. It was left out.".to_owned(),
            ([one], 0) => {
                format!("Its settings held the value of {one}, a secret. It was left out.")
            }
            (fields, more) => {
                let named = if more == 0 {
                    listed(fields)
                } else {
                    format!("{} and {more} more", fields.join(", "))
                };
                format!("Its settings held the values of {named}, secrets. They were left out.")
            }
        },
    }
}

/// What the Settings part says when it can't show the form: Armageddon isn't running, or the
/// bridge isn't connected (it reads its settings from the bridge).
pub fn settings_unreadable(name: &str, running: bool) -> String {
    if running {
        format!("{name}'s settings can be read once it's connected")
    } else {
        "Settings show once Armageddon is running".to_owned()
    }
}

/// What the state asks of the person, if anything, beyond the page's usual buttons.
pub fn action(bridge: &Bridge) -> Option<Action> {
    match bridge.status {
        BridgeStatus::Blocked {
            reason: BlockedReason::TokenMissing,
            ..
        }
        | BridgeStatus::Blocked {
            reason: BlockedReason::KeyringUnavailable,
            keyring: Some(KeyringFailure::Unreadable),
            ..
        }
        | BridgeStatus::Unreachable {
            failure: Some(CallFailure::Unauthorized),
            ..
        } => Some(Action::Regenerate),
        BridgeStatus::Removing { .. } => Some(Action::FinishRemoving),
        _ => None,
    }
}

/// This state has a fixed recovery instruction in place of a status message.
pub fn missing_secret(bridge: &Bridge) -> bool {
    matches!(
        bridge.status,
        BridgeStatus::Blocked {
            keyring: Some(KeyringFailure::Incomplete),
            ..
        }
    )
}

/// Offer Restart for an enabled command unless it's being removed or a
/// required secret is known to be missing. Restart cannot supply a value.
pub fn can_restart(bridge: &Bridge) -> bool {
    bridge.mode.is_managed()
        && bridge.enabled
        && !missing_secret(bridge)
        && !matches!(
            bridge.status,
            BridgeStatus::Removing { .. } | BridgeStatus::Stopped { .. }
        )
}

/// Test's result, for the head line (DESIGN, Bridge states: Test). A call the daemon couldn't
/// make, or answered with an error, is "Can't test it now".
pub fn tested<E>(result: &Result<TestResult, E>) -> Line {
    match result {
        Ok(TestResult::Answered { took_ms, .. }) => {
            Line::new(Glyph::Good, format!("Answered in {took_ms} ms"))
        }
        Ok(TestResult::Failed { failure, .. }) => {
            let why = match failure {
                CallFailure::Connect => "couldn't reach it".to_string(),
                CallFailure::Timeout => "no answer in time".into(),
                other => other.words(),
            };
            Line::new(Glyph::Failed, format!("Test failed: {why}"))
        }
        Err(_) => Line::new(Glyph::Failed, "Can't test it now"),
    }
}

/// A command bridge's program as the person would type it: the program, then its arguments,
/// each one with a space or a quote in it single-quoted.
pub fn command_line(program: &str, args: &[String]) -> String {
    let quoted = args.iter().map(|a| {
        if a.is_empty()
            || a.chars()
                .any(|c| c.is_whitespace() || "'\"\\$`".contains(c))
        {
            format!("'{}'", a.replace('\'', "'\\''"))
        } else {
            a.clone()
        }
    });
    std::iter::once(program.to_string())
        .chain(quoted)
        .collect::<Vec<_>>()
        .join(" ")
}

/// How often a scope is scanned: "every 1 min", "every 30 s", "every 2 h", "every 1 h 30 min";
/// "on events" when it isn't.
pub fn interval(seconds: Option<u32>) -> String {
    let Some(s) = seconds else {
        return "on events".into();
    };
    let every = match s {
        _ if s < 60 => format!("{s} s"),
        _ if s < 3600 => format!("{} min", s / 60),
        _ => match (s / 3600, s % 3600 / 60) {
            (h, 0) => format!("{h} h"),
            (h, m) => format!("{h} h {m} min"),
        },
    };
    format!("every {every}")
}

/// A scope's kind, as the bridge named it, written as a word: "Channel", "Saved search",
/// "DMs".
pub fn scope_kind(kind: &str) -> String {
    match kind {
        "dms" | "dm" => kind.to_uppercase().replace("MS", "Ms"),
        _ => {
            let kind = kind.replace('_', " ");
            let mut chars = kind.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// A scope's health as its row says it.
pub fn scope_state(health: &ScopeHealth) -> Line {
    match health {
        ScopeHealth::Fresh => Line::new(Glyph::Good, "Fresh"),
        ScopeHealth::Stale { .. } => Line::new(Glyph::Degraded, "Stale"),
        ScopeHealth::Broken => Line::new(Glyph::Failed, "Failing"),
        ScopeHealth::Archived => Line::new(Glyph::None, "Archived"),
    }
}

/// A count with its thousands set apart: "1,204".
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str, more: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { more })
}

/// What a scope's row says under its bar, part by part; a part that is `true` stands out
/// ("3 late", "1 failed scan"). Fresh, it says its last scan; otherwise its last complete one.
pub fn scope_facts(scope: &ScopeCoverage, at: At) -> Vec<(String, bool)> {
    let last = match scope.health {
        ScopeHealth::Fresh => scope
            .last_report
            .as_ref()
            .map(|r| format!("Last scan {}", at.when(r.received_at))),
        _ => Some(match scope.complete_until {
            Some(until) => format!("Last complete {}", at.when(until)),
            None => "No complete scan yet".into(),
        }),
    };
    let mut facts: Vec<(String, bool)> = last.into_iter().map(|l| (l, false)).collect();
    facts.push((plural(scope.events, "event", "events"), false));
    if scope.late > 0 {
        facts.push((format!("{} late", count(scope.late)), true));
    }
    if scope.failed_scans > 0 {
        facts.push((
            plural(scope.failed_scans, "failed scan", "failed scans"),
            true,
        ));
    }
    facts
}

/// What a stretch of the bar is, under the pointer: "No data 02:10–02:50 · 40 min". A complete
/// one, or the track before the bridge was registered, says nothing.
pub fn piece_tip(piece: &Piece, at: At) -> Option<String> {
    let what = match piece.kind {
        PieceKind::NoData => "No data",
        PieceKind::Partial => "Partial",
        PieceKind::Failed => "Failed",
        PieceKind::Complete | PieceKind::Before => return None,
    };
    let when = |t: jiff::Timestamp| crate::clock::when(t, at.now, at.tz);
    // The end on the start's day is its time alone: "14 Dec, 15:30–16:10".
    let day = |t: jiff::Timestamp| t.to_zoned_datetime(at.tz.clone()).date();
    let to = if day(piece.to) == day(piece.from) {
        crate::clock::when(piece.to, piece.to, at.tz)
    } else {
        when(piece.to)
    };
    Some(format!(
        "{what} {}–{to} · {}",
        when(piece.from),
        duration(piece.to.duration_since(piece.from))
    ))
}

/// Up to three of `items`, then how many more: "a", "a and b", "a, b and c", "a, b, c and 2
/// more".
fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if items.len() <= 3 => format!("{} and {last}", first.join(", ")),
        _ => format!(
            "{} and {} more",
            items.iter().take(3).cloned().collect::<Vec<_>>().join(", "),
            items.len() - 3
        ),
    }
}

/// Remove's dialog (frame `dialogs`): its title and sentence.
pub fn remove_confirm(bridge: &Bridge) -> (String, String) {
    let name = &bridge.name;
    let scopes: Vec<String> = bridge
        .hello
        .iter()
        .flat_map(|h| h.scopes.iter().map(|s| s.label.clone()))
        .collect();
    let body = if scopes.is_empty() {
        format!("Armageddon stops {name} and deletes its settings, state and token.")
    } else {
        format!(
            "Armageddon stops watching {} and deletes the bridge's settings, state and token.",
            listed(&scopes)
        )
    };
    (format!("Remove {name}?"), body)
}

/// Regenerate's dialog (frame `dialogs`): a URL bridge disconnects until the person pastes the
/// new token in; a command bridge restarts with it.
pub fn regenerate_confirm(bridge: &Bridge) -> (String, String) {
    let name = &bridge.name;
    let body = match bridge.mode {
        Mode::Url { .. } => format!(
            "The current token stops working at once, so {name} disconnects until you paste the new one into it."
        ),
        Mode::Command(_) | Mode::Builtin { .. } => format!(
            "The current token stops working at once, and {name} restarts with the new one."
        ),
    };
    (format!("Regenerate the {name} token?"), body)
}

/// The bridge's mode for its row, "Built-in", "Command" or "URL", and its version once it has
/// said hello: drawn "Built-in · 0.1.0". The version is the bridge's own text, of any length.
pub fn mode_and_version(bridge: &Bridge) -> (&'static str, Option<&str>) {
    let mode = match bridge.mode {
        Mode::Builtin { .. } => "Built-in",
        Mode::Command(_) => "Command",
        Mode::Url { .. } => "URL",
    };
    (mode, bridge.hello.as_ref().map(|h| h.version.as_str()))
}

/// The sidebar's health line, for the bridges behind, by name: one is named, more are counted,
/// so the line fits the sidebar where names don't (DESIGN, Source health).
pub fn health_line(behind: &[String]) -> Option<String> {
    match behind {
        [] => None,
        [one] => Some(format!("{one} is behind")),
        more => Some(format!("{} sources are behind", more.len())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(now: &str) -> (Timestamp, TimeZone) {
        (now.parse().unwrap(), TimeZone::UTC)
    }

    /// A bridge as the daemon sends one, `status` and the rest laid over a command bridge that
    /// said hello as @zzz.
    fn bridge(status: serde_json::Value, more: serde_json::Value) -> Bridge {
        let mut value = serde_json::json!({
            "id": "slack",
            "name": "Slack",
            "mode": {"mode": "command", "program": "slack-bridge"},
            "enabled": true,
            "registered_at": "2026-12-01T09:00:00Z",
            "status": status,
            "coverage": {"fresh": 4, "stale": 0, "broken": 0, "archived": 0},
        });
        if let (Some(value), Some(more)) = (value.as_object_mut(), more.as_object()) {
            for (k, v) in more {
                value.insert(k.clone(), v.clone());
            }
        }
        serde_json::from_value(value).unwrap()
    }

    fn lines(b: &Bridge) -> (String, String) {
        let (now, tz) = at("2026-12-15T11:24:00Z");
        let at = At { now, tz: &tz };
        let words = |l: Line| format!("{:?} {}{}{}", l.glyph, l.words, l.until, l.after);
        (words(list_line(b, at)), words(head_line(b, at)))
    }

    fn exited(exit: serde_json::Value, hello: bool, restart_at: Option<&str>) -> Bridge {
        let mut status = serde_json::json!({
            "state": "exited", "since": "2026-12-15T11:20:00Z", "exit": exit,
            "started_at": "2026-12-15T11:19:59.600Z", "said_hello": hello,
        });
        if let Some(r) = restart_at {
            status["restart_at"] = r.into();
        }
        bridge(status, serde_json::json!({}))
    }

    #[test]
    fn a_refused_hello_is_said_even_after_exit_unless_the_exit_has_its_own_reason() {
        use serde_json::json;
        let mut status = json!({"state":"starting", "since":"2026-12-15T11:20:00Z",
            "hello_refused":{"at":"2026-12-15T11:20:01Z",
                "problems":[{"path":"scopes[0]", "message":"missing id"}]}});
        for exit in [
            None,
            Some(json!({"kind":"code","code":2})),
            Some(json!({"kind":"signal","signal":9})),
        ] {
            if let Some(exit) = exit {
                status["state"] = json!("exited");
                status["started_at"] = json!("2026-12-15T11:19:59Z");
                status["said_hello"] = json!(false);
                status["exit"] = exit;
            }
            let one = bridge(status.clone(), json!({}));
            let why = "Its hello was refused: scopes[0]: missing id";
            assert_eq!(
                lines(&one),
                ("Failed Hello refused".into(), format!("Failed {why}"))
            );
            let last = last_step(&one);
            assert_eq!(last.glyph, Glyph::Failed);
            assert_eq!(last.line, why);
            assert!(last.problems.is_empty());
            let mut several = status.clone();
            several["hello_refused"]["problems"] = json!([
                {"path":"", "message":"bad hello"}, {"path":"a", "message":"**plain**"}]);
            let many = bridge(several, json!({}));
            assert_eq!(lines(&many).1, "Failed Its hello was refused: bad hello");
            let last = last_step(&many);
            assert_eq!(last.line, "Its hello was refused");
            assert_eq!(last.problems, ["bad hello", "a: **plain**"]);
        }
        status["restart_at"] = json!("2026-12-15T11:24:04Z");
        assert_eq!(
            lines(&bridge(status.clone(), json!({}))).1,
            "Failed Its hello was refused: scopes[0]: missing id · starting again"
        );
        status.as_object_mut().unwrap().remove("restart_at");
        for (code, short, whole) in [
            (
                75,
                "Another copy is running",
                "Another copy of the program holds its folder",
            ),
            (
                78,
                "Not set up right",
                "The program says it isn't set up right",
            ),
        ] {
            status["exit"] = json!({"kind":"code","code":code});
            let b = bridge(status.clone(), json!({}));
            assert_eq!(
                lines(&b),
                (format!("Failed {short}"), format!("Failed {whole}"))
            );
            assert_eq!(last_step(&b).line, whole);
        }
    }

    #[test]
    fn an_incomplete_command_needs_edit_instead_of_restart_or_regeneration() {
        use crate::bridges::add::{Outcome, outcome_of};
        let b = bridge(
            serde_json::json!({"state":"blocked","since":"2026-12-15T11:20:00Z",
                "reason":"keyring_unavailable","keyring":"incomplete"}),
            serde_json::json!({}),
        );
        let (list, head) = lines(&b);
        assert_eq!(list, "Failed Secret missing");
        assert_eq!(
            head,
            "Failed Secret missing. Edit the connection to replace or remove it."
        );
        assert_eq!(last_step(&b).glyph, Glyph::Failed);
        assert_eq!(outcome_of(&b), Outcome::Failed);
        assert_eq!(action(&b), None);
        assert!(!can_restart(&b));
    }

    #[test]
    fn only_a_keyring_that_may_unlock_keeps_the_last_step_waiting() {
        use crate::bridges::add::{Outcome, outcome_of};
        use serde_json::json;
        for (keyring, short, whole) in [
            (
                "absent",
                "No keyring",
                "Armageddon can't reach the keyring, so it can't read its token",
            ),
            (
                "unreadable",
                "Token unreadable",
                "The keyring gave back a token Armageddon can't read",
            ),
            (
                "failed",
                "Keyring failed",
                "The keyring couldn't give its token",
            ),
            (
                "future",
                "Keyring failed",
                "The keyring couldn't give its token",
            ),
            ("refused", "", ""),
            ("no_answer", "", ""),
            ("", "", ""),
        ] {
            let mut status = json!({"state":"blocked","since":"2026-12-15T11:20:00Z","reason":"keyring_unavailable"});
            if !keyring.is_empty() {
                status["keyring"] = json!(keyring);
            }
            let b = bridge(status, json!({}));
            let last = last_step(&b);
            assert_eq!(
                action(&b),
                (keyring == "unreadable").then_some(Action::Regenerate)
            );
            if short.is_empty() {
                assert_eq!(
                    lines(&b),
                    (
                        "Degraded Waiting for the keyring".into(),
                        "Degraded Waiting for the keyring to unlock".into()
                    )
                );
                assert_eq!(last.title, "Waiting for the keyring to unlock");
                assert_eq!(outcome_of(&b), Outcome::Waiting);
            } else {
                assert_eq!(
                    lines(&b),
                    (format!("Failed {short}"), format!("Failed {whole}"))
                );
                assert_eq!(last.glyph, Glyph::Failed);
                assert_eq!(last.line, whole);
                assert_eq!(outcome_of(&b), Outcome::Failed);
            }
        }
    }

    #[test]
    fn the_head_names_the_failure_and_a_refused_token_has_its_own_row() {
        use serde_json::json;
        let status = |failure| {
            bridge(
                json!({"state":"unreachable","since":"2026-12-15T11:06:00Z","failures":3,"failure":failure}),
                json!({"last_seen_at":"2026-12-15T11:05:00Z"}),
            )
        };
        let token = status(Some(CallFailure::Unauthorized));
        assert_eq!(
            lines(&token),
            (
                "Failed Token refused".into(),
                "Failed Refusing Armageddon's token since 11:05".into()
            )
        );
        assert_eq!(last_step(&token).line, "It refused Armageddon's token");
        assert_eq!(action(&token), Some(Action::Regenerate));
        for (failure, why) in [
            (CallFailure::Connect, "nothing answers on its port"),
            (CallFailure::Timeout, "it didn't answer in time"),
            (CallFailure::Network, "the connection broke"),
            (CallFailure::Status { status: 500 }, "it answered 500"),
            (CallFailure::Malformed, "its answer wasn't valid"),
            (CallFailure::TooLarge, "its answer was too large"),
        ] {
            let b = status(Some(failure));
            assert_eq!(
                lines(&b),
                (
                    "Failed Not answering".into(),
                    format!("Failed Not answering since 11:05 · {why}")
                )
            );
            assert_eq!(last_step(&b).line, "It stopped answering");
            assert_eq!(action(&b), None);
        }
        assert_eq!(lines(&status(None)).1, "Failed Not answering since 11:05");
    }

    #[test]
    fn durations_as_design_says_them() {
        let d = |ms: i64| duration(SignedDuration::from_millis(ms));
        assert_eq!(d(400), "0.4 s");
        assert_eq!(d(9_990), "9.9 s");
        assert_eq!(d(42_000), "42 s");
        assert_eq!(d(25 * 60_000 + 59_000), "25 min");
        assert_eq!(d((69 * 60) * 1000), "1 h 9 min");
        assert_eq!(d(3 * 3_600_000), "3 h");
        assert_eq!(d(47 * 3_600_000 + 59 * 60_000), "47 h 59 min");
        assert_eq!(d(48 * 3_600_000), "2 d");
        assert_eq!(d(-5_000), "0.0 s");
    }

    #[test]
    fn every_state_has_its_lines() {
        let since = "2026-12-15T08:00:00Z";
        let s = |state: &str| serde_json::json!({"state": state, "since": since});
        let none = serde_json::json!({});
        let url =
            serde_json::json!({"mode": {"mode": "url", "base_url": "http://127.0.0.1:47831"}});
        let cases: Vec<(Bridge, &str, &str)> = vec![
            (
                bridge(s("starting"), none.clone()),
                "Working Starting",
                "Working Starting",
            ),
            (
                bridge(s("starting"), url.clone()),
                "Working Waiting for it to connect",
                "Working Waiting for it to connect",
            ),
            (
                bridge(s("ok"), none.clone()),
                "Good 4 scopes, all fresh",
                "Good Connected",
            ),
            (
                bridge(
                    serde_json::json!({"state": "ok", "since": since, "message": "All quiet"}),
                    none.clone(),
                ),
                "Good 4 scopes, all fresh",
                "Good All quiet",
            ),
            (
                bridge(
                    s("ok"),
                    serde_json::json!({"coverage": {"fresh": 1, "stale": 0, "broken": 0, "archived": 0}}),
                ),
                "Good 1 scope, fresh",
                "Good Connected",
            ),
            (
                bridge(
                    s("ok"),
                    serde_json::json!({"coverage": {"fresh": 0, "stale": 0, "broken": 0, "archived": 0}}),
                ),
                "Good Connected",
                "Good Connected",
            ),
            (
                bridge(
                    s("ok"),
                    serde_json::json!({"coverage": {"fresh": 2, "stale": 2, "broken": 0, "archived": 0,
                        "behind_since": "2026-12-15T10:59:00Z"}}),
                ),
                "Degraded No complete scan for 25 min",
                "Degraded No complete scan for 25 min",
            ),
            (
                bridge(
                    s("ok"),
                    serde_json::json!({"coverage": {"fresh": 2, "stale": 1, "broken": 1, "archived": 0,
                        "behind_since": "2026-12-15T10:59:00Z"}}),
                ),
                "Failed 1 scope keeps failing",
                "Failed 1 scope keeps failing",
            ),
            (
                bridge(
                    s("ok"),
                    serde_json::json!({"coverage": {"fresh": 0, "stale": 0, "broken": 2, "archived": 0}}),
                ),
                "Failed 2 scopes keep failing",
                "Failed 2 scopes keep failing",
            ),
            (
                bridge(
                    serde_json::json!({"state": "degraded", "since": since, "message": "Rate-limited",
                        "until": "2026-12-15T11:40:00Z"}),
                    none.clone(),
                ),
                "Degraded Rate-limited until 11:40",
                "Degraded Rate-limited until 11:40",
            ),
            (
                bridge(
                    serde_json::json!({"state": "degraded", "since": since,
                        "until": "2026-12-16T11:40:00Z"}),
                    none.clone(),
                ),
                "Degraded Working partly until 16 Dec, 11:40",
                "Degraded Working partly until 16 Dec, 11:40",
            ),
            (
                bridge(
                    serde_json::json!({"state": "needs_settings", "since": since,
                        "message": "Needs a base URL and a token"}),
                    none.clone(),
                ),
                "Needs Needs settings",
                "Needs Needs a base URL and a token",
            ),
            (
                bridge(s("needs_settings"), none.clone()),
                "Needs Needs settings",
                "Needs Needs settings",
            ),
            (
                bridge(
                    serde_json::json!({"state": "error", "since": since, "message": "Token expired"}),
                    none.clone(),
                ),
                "Failed Token expired",
                "Failed Token expired",
            ),
            (
                bridge(s("error"), none.clone()),
                "Failed Not working",
                "Failed Not working",
            ),
            (bridge(s("stopped"), none.clone()), "None Off", "None Off"),
            (
                bridge(s("ok"), serde_json::json!({"enabled": false})),
                "None Off",
                "None Off",
            ),
            (
                bridge(
                    serde_json::json!({"state": "unreachable", "since": "2026-12-15T11:06:00Z", "failures": 3}),
                    serde_json::json!({"last_seen_at": "2026-12-15T11:05:00Z"}),
                ),
                "Failed Not answering",
                "Failed Not answering since 11:05",
            ),
            (
                exited(serde_json::json!({"kind": "code", "code": 2}), false, None),
                "Failed Stopped before it said hello",
                "Failed The program stopped before it said hello",
            ),
            (
                exited(serde_json::json!({"kind": "code", "code": 2}), true, None),
                "Failed Stopped with status 2",
                "Failed The program stopped with status 2",
            ),
            (
                exited(serde_json::json!({"kind": "code", "code": 78}), true, None),
                "Failed Not set up right",
                "Failed The program says it isn't set up right",
            ),
            (
                exited(
                    serde_json::json!({"kind": "signal", "signal": 9}),
                    true,
                    None,
                ),
                "Failed Ended by signal 9",
                "Failed The program was ended by signal 9",
            ),
            (
                exited(
                    serde_json::json!({"kind": "spawn_failed", "failure": "not_found"}),
                    false,
                    None,
                ),
                "Failed Program not found",
                "Failed Armageddon couldn't find slack-bridge",
            ),
            (
                exited(
                    serde_json::json!({"kind": "spawn_failed", "failure": "permission_denied"}),
                    false,
                    None,
                ),
                "Failed Not allowed to run",
                "Failed Armageddon isn't allowed to run slack-bridge",
            ),
            (
                exited(
                    serde_json::json!({"kind": "spawn_failed", "failure": "other"}),
                    false,
                    None,
                ),
                "Failed Couldn't start",
                "Failed Armageddon couldn't start slack-bridge",
            ),
            (
                exited(
                    serde_json::json!({"kind": "code", "code": 2}),
                    true,
                    Some("2026-12-15T11:41:00Z"),
                ),
                "Failed Stopped with status 2",
                "Failed The program stopped with status 2 · starting again at 11:41",
            ),
            (
                exited(
                    serde_json::json!({"kind": "code", "code": 2}),
                    true,
                    Some("2026-12-15T11:24:40Z"),
                ),
                "Failed Stopped with status 2",
                "Failed The program stopped with status 2 · starting again",
            ),
            (
                bridge(
                    serde_json::json!({"state": "blocked", "since": since, "reason": "token_missing"}),
                    none.clone(),
                ),
                "Failed Token missing",
                "Failed Its token is gone from the keyring",
            ),
            (
                bridge(
                    serde_json::json!({"state": "blocked", "since": since, "reason": "keyring_unavailable"}),
                    none.clone(),
                ),
                "Degraded Waiting for the keyring",
                "Degraded Waiting for the keyring to unlock",
            ),
            (
                bridge(s("removing"), none.clone()),
                "Failed Removal didn't finish",
                "Failed Removing it didn't finish",
            ),
        ];
        for (b, list, head) in cases {
            assert_eq!(
                lines(&b),
                (list.to_string(), head.to_string()),
                "{:?}",
                b.status
            );
        }
    }

    #[test]
    fn the_head_line_says_who_it_acts_as() {
        let mut b = bridge(
            serde_json::json!({"state": "ok", "since": "2026-12-15T08:00:00Z"}),
            serde_json::json!({}),
        );
        let fixture = crate::fixture::parse(
            include_str!("../../../../fixtures/app/inbox.json"),
            std::path::Path::new("inbox.json"),
        )
        .unwrap();
        let slack = fixture
            .api
            .bridges
            .iter()
            .find(|b| b.name == "Slack")
            .unwrap();
        b.hello = slack.hello.clone();
        assert_eq!(lines(&b).1, "Good Connected · acts as @zzz");
        fn account(b: &mut Bridge) -> &mut armageddon_proto::hello::Account {
            b.hello.as_mut().and_then(|h| h.account.as_mut()).unwrap()
        }
        account(&mut b).name = None;
        assert_eq!(lines(&b).1, "Good Connected · acts as Zed Ward");
        account(&mut b).display_name = None;
        assert_eq!(lines(&b).1, "Good Connected");
    }

    #[test]
    fn test_says_how_long_or_why_not() {
        let answered: TestResult = serde_json::from_value(serde_json::json!({
            "result": "answered", "at": "2026-12-15T11:24:00Z", "took_ms": 120,
            "health": {"state": "ok"},
        }))
        .unwrap();
        let line =
            |r: &Result<TestResult, ()>| format!("{:?} {}", tested(r).glyph, tested(r).words);
        assert_eq!(line(&Ok(answered)), "Good Answered in 120 ms");
        let failed = |failure: serde_json::Value| -> Result<TestResult, ()> {
            Ok(serde_json::from_value(serde_json::json!({
                "result": "failed", "at": "2026-12-15T11:24:00Z", "failure": failure,
            }))
            .unwrap())
        };
        for (failure, why) in [
            (serde_json::json!({"kind": "connect"}), "couldn't reach it"),
            (serde_json::json!({"kind": "timeout"}), "no answer in time"),
            (
                serde_json::json!({"kind": "network"}),
                "the connection broke",
            ),
            (
                serde_json::json!({"kind": "unauthorized"}),
                "it refused the token",
            ),
            (
                serde_json::json!({"kind": "status", "status": 503}),
                "it answered 503",
            ),
            (
                serde_json::json!({"kind": "malformed"}),
                "its answer wasn't valid",
            ),
            (
                serde_json::json!({"kind": "too_large"}),
                "its answer was too large",
            ),
        ] {
            assert_eq!(line(&failed(failure)), format!("Failed Test failed: {why}"));
        }
        assert_eq!(line(&Err(())), "Failed Can't test it now");
    }

    #[test]
    fn a_scopes_kind_and_interval_as_words() {
        assert_eq!(scope_kind("channel"), "Channel");
        assert_eq!(scope_kind("saved search"), "Saved search");
        assert_eq!(scope_kind("saved_search"), "Saved search");
        assert_eq!(scope_kind("dms"), "DMs");
        assert_eq!(scope_kind(""), "");
        assert_eq!(interval(Some(60)), "every 1 min");
        assert_eq!(interval(Some(300)), "every 5 min");
        assert_eq!(interval(Some(30)), "every 30 s");
        assert_eq!(interval(Some(7200)), "every 2 h");
        assert_eq!(interval(Some(5400)), "every 1 h 30 min");
        assert_eq!(interval(None), "on events");
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1204), "1,204");
        assert_eq!(count(1_234_567), "1,234,567");
    }

    #[test]
    fn a_scopes_facts_as_the_frames_say_them() {
        let fixture = crate::fixture::parse(
            include_str!("../../../../fixtures/app/inbox.json"),
            std::path::Path::new("inbox.json"),
        )
        .unwrap();
        let (now, tz) = at("2026-12-15T11:24:00Z");
        let at = At { now, tz: &tz };
        let facts = |scope: &str| {
            let report = fixture.api.coverage.as_ref().unwrap();
            let scope = report
                .scopes
                .iter()
                .find(|s| s.scope.as_str() == scope)
                .unwrap();
            scope_facts(scope, at)
                .into_iter()
                .map(|(f, bold)| if bold { format!("*{f}*") } else { f })
                .collect::<Vec<_>>()
                .join(" · ")
        };
        assert_eq!(facts("channel:C0123"), "Last scan 11:23 · 214 events");
        assert_eq!(facts("mentions"), "Last scan 11:22 · 9 events");
        assert_eq!(
            facts("saved:checkout-p95"),
            "Last complete 10:59 · 1,204 events · *3 late*"
        );
        assert_eq!(
            facts("saved:payments-5xx"),
            "Last complete 10:59 · 87 events · *1 failed scan*"
        );
    }

    #[test]
    fn a_stretch_under_the_pointer_says_what_and_when() {
        let (now, tz) = at("2026-12-15T11:24:00Z");
        let at = At { now, tz: &tz };
        let piece = |kind| Piece {
            kind,
            from: "2026-12-15T02:10:00Z".parse().unwrap(),
            to: "2026-12-15T02:50:00Z".parse().unwrap(),
            x0: 0.,
            x1: 0.,
        };
        assert_eq!(
            piece_tip(&piece(PieceKind::NoData), at).as_deref(),
            Some("No data 02:10–02:50 · 40 min")
        );
        assert_eq!(
            piece_tip(&piece(PieceKind::Partial), at).as_deref(),
            Some("Partial 02:10–02:50 · 40 min")
        );
        assert_eq!(piece_tip(&piece(PieceKind::Complete), at), None);
    }

    /// QA 660ae8e: a stretch on another day says its date once.
    #[test]
    fn a_stretch_on_another_day_says_its_date_once() {
        let (now, tz) = at("2026-12-15T11:24:00Z");
        let at = At { now, tz: &tz };
        let piece = |from: &str, to: &str| Piece {
            kind: PieceKind::Partial,
            from: from.parse().unwrap(),
            to: to.parse().unwrap(),
            x0: 0.,
            x1: 0.,
        };
        assert_eq!(
            piece_tip(&piece("2026-12-14T15:30:00Z", "2026-12-14T16:10:00Z"), at).as_deref(),
            Some("Partial 14 Dec, 15:30–16:10 · 40 min")
        );
        // Across midnight, the end keeps its own day.
        assert_eq!(
            piece_tip(&piece("2026-12-14T23:30:00Z", "2026-12-15T00:10:00Z"), at).as_deref(),
            Some("Partial 14 Dec, 23:30–00:10 · 40 min")
        );
    }

    #[test]
    fn the_dialogs_say_what_goes_as_the_frame_does() {
        let fixture = crate::fixture::parse(
            include_str!("../../../../fixtures/app/inbox.json"),
            std::path::Path::new("inbox.json"),
        )
        .unwrap();
        let bridge = |id: &str| {
            fixture
                .api
                .bridges
                .iter()
                .find(|b| b.id.as_str() == id)
                .unwrap()
                .clone()
        };
        assert_eq!(
            remove_confirm(&bridge("gitlab")),
            (
                "Remove GitLab?".into(),
                "Armageddon stops watching pay/api and pay/web and deletes the bridge's settings, state and token.".into()
            )
        );
        assert_eq!(
            regenerate_confirm(&bridge("splunk")),
            (
                "Regenerate the Splunk token?".into(),
                "The current token stops working at once, so Splunk disconnects until you paste the new one into it.".into()
            )
        );
        assert_eq!(
            regenerate_confirm(&bridge("slack")).1,
            "The current token stops working at once, and Slack restarts with the new one."
        );
        assert_eq!(
            remove_confirm(&bridge("slack")).1,
            "Armageddon stops watching #team-payments, #checkout-oncall, Direct messages and 1 more and deletes the bridge's settings, state and token."
        );
        let mut none = bridge("confluence");
        if let Some(hello) = none.hello.as_mut() {
            hello.scopes.clear();
        }
        assert_eq!(
            remove_confirm(&none).1,
            "Armageddon stops Confluence and deletes its settings, state and token."
        );
        let names = |n: usize| (0..n).map(|i| format!("s{i}")).collect::<Vec<_>>();
        assert_eq!(listed(&names(1)), "s0");
        assert_eq!(listed(&names(2)), "s0 and s1");
        assert_eq!(listed(&names(3)), "s0, s1 and s2");
        assert_eq!(listed(&names(5)), "s0, s1, s2 and 2 more");
    }

    #[test]
    fn a_program_line_quotes_what_the_shell_would_split() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            command_line("slack-bridge", &args(&["--workspace", "acme"])),
            "slack-bridge --workspace acme"
        );
        assert_eq!(
            command_line("bridge", &args(&["--name", "My team", "it's", ""])),
            "bridge --name 'My team' 'it'\\''s' ''"
        );
    }

    #[test]
    fn a_token_gone_asks_for_regenerate_and_a_removal_for_remove() {
        let s = |v| bridge(v, serde_json::json!({}));
        let since = "2026-12-15T08:00:00Z";
        assert_eq!(
            action(&s(
                serde_json::json!({"state": "blocked", "since": since, "reason": "token_missing"})
            )),
            Some(Action::Regenerate)
        );
        assert_eq!(
            action(&s(serde_json::json!({"state": "removing", "since": since}))),
            Some(Action::FinishRemoving)
        );
        assert_eq!(
            action(&s(serde_json::json!({"state": "ok", "since": since}))),
            None
        );
    }

    #[test]
    fn the_health_line_names_one_and_counts_more() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(health_line(&[]), None);
        assert_eq!(
            health_line(&names(&["GitLab"])).as_deref(),
            Some("GitLab is behind")
        );
        assert_eq!(
            health_line(&names(&["GitLab", "Splunk"])).as_deref(),
            Some("2 sources are behind")
        );
        assert_eq!(
            health_line(&names(&["GitLab", "Splunk", "Jira"])).as_deref(),
            Some("3 sources are behind")
        );
    }

    /// The last step's column of DESIGN's table, for each state the fixture has.
    #[test]
    fn the_last_step_says_each_state_as_the_table_does() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let fixture = crate::fixture::load(&dir.join("bridge-states.json")).unwrap();
        let said = |id: &str| {
            let bridge = fixture
                .api
                .bridges
                .iter()
                .find(|b| b.id.as_str() == id)
                .unwrap();
            let last = last_step(bridge);
            format!("{:?} {} / {}", last.glyph, last.title, last.line)
        };
        for (id, words) in [
            (
                "starting",
                "Working Waiting for Starting to connect… / This usually takes a few seconds",
            ),
            (
                "waiting",
                "Working Waiting for Waiting to connect… / It connects once it has the token",
            ),
            (
                "fresh",
                "Good All fresh is connected / Version 1.4.2 · acts as @zzz",
            ),
            (
                "needs",
                "Needs Needs settings is connected / Version 1.4.2 · it needs its settings",
            ),
            ("error", "Failed Couldn't connect to Error / Token expired"),
            (
                "unreachable",
                "Failed Couldn't connect to Unreachable / It stopped answering",
            ),
            (
                "before-hello",
                "Failed Couldn't connect to Before hello / The program stopped before it said hello",
            ),
            (
                "status",
                "Failed Couldn't connect to Status 2 / The program stopped with status 2",
            ),
            (
                "config",
                "Failed Couldn't connect to Exit 78 / The program says it isn't set up right",
            ),
            (
                "signal",
                "Failed Couldn't connect to Signal / The program was ended by signal 9",
            ),
            (
                "not-found",
                "Failed Couldn't connect to Not found / Armageddon couldn't find not-found-bridge",
            ),
            (
                "token-missing",
                "Failed Couldn't connect to Token missing / Its token is gone from the keyring",
            ),
            (
                "keyring",
                "Degraded Waiting for the keyring to unlock / It goes on by itself once the keyring opens",
            ),
        ] {
            assert_eq!(said(id), words, "{id}");
        }
    }

    #[test]
    fn how_the_program_ended_is_said_under_its_log() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let fixture = crate::fixture::load(&dir.join("bridge-states.json")).unwrap();
        let ended_of = |id: &str| {
            let bridge = fixture
                .api
                .bridges
                .iter()
                .find(|b| b.id.as_str() == id)
                .unwrap();
            ended(&bridge.status)
        };
        assert_eq!(
            ended_of("before-hello").as_deref(),
            Some("exited with status 2 after 0.4 s")
        );
        assert!(
            ended_of("signal")
                .unwrap()
                .starts_with("ended by signal 9 after ")
        );
        assert_eq!(ended_of("fresh"), None);
    }

    /// Reports are the event kinds in §15.1's words, mentions last; Can do the action kinds'
    /// labels; Answers the request kinds' own labels or the app's words. scan and test.* are the
    /// daemon's; a vendor kind with no label shows its id.
    #[test]
    fn the_connected_step_lists_what_it_reports_does_and_answers() {
        let mut b = bridge(
            serde_json::json!({"state": "ok", "since": "2026-12-15T08:02:06Z"}),
            serde_json::json!({"hello": {"at": "2026-12-15T08:02:06Z", "protocol": "1.0",
                "name": "confluence-bridge", "version": "0.3.1", "system": "confluence",
                "scopes": [], "event_kinds": [], "action_kinds": [], "request_kinds": [],
                "has_settings": false}}),
        );
        let hello = b.hello.as_mut().unwrap();
        hello.account =
            serde_json::from_value(serde_json::json!({"id": "U1", "name": "zzz"})).unwrap();
        hello.event_kinds = serde_json::from_value(serde_json::json!([
            "message.mention",
            "message.thread_reply",
            "test.event",
            "x.confluence.page_moved",
        ]))
        .unwrap();
        hello.action_kinds = serde_json::from_value(serde_json::json!([
            {"kind": "comment", "label": "Comment on a page"},
            {"kind": "reply", "label": "Reply to a comment"},
            {"kind": "test.echo", "label": "Echo"},
        ]))
        .unwrap();
        hello.request_kinds = serde_json::from_value(serde_json::json!([
            {"kind": "scan"}, {"kind": "search", "label": "Search pages"}, {"kind": "object"},
            {"kind": "test.ping"}, {"kind": "x.confluence.audit"},
        ]))
        .unwrap();
        assert_eq!(
            facts(&b),
            [
                (
                    "Reports",
                    "Thread replies, x.confluence.page_moved, mentions of @zzz".to_owned()
                ),
                ("Can do", "Comment on a page, reply to a comment".to_owned()),
                (
                    "Answers",
                    "Search pages, read an item, x.confluence.audit".to_owned()
                ),
            ]
        );
        let hello = b.hello.as_mut().unwrap();
        hello.action_kinds.clear();
        hello.request_kinds.retain(|r| r.kind.as_str() == "scan");
        assert_eq!(facts(&b).len(), 1, "rows with nothing are left out");
    }

    /// §15.1's words, in the hello's order, each once, mentions last: frame
    /// `bridge-settings-full`'s "Merge requests, pipelines, comments, mentions of @zzz".
    #[test]
    fn reports_say_the_event_kinds_in_spec_words() {
        let say =
            |kinds: &[&str], system: &str| reports(kinds.iter().copied(), system, Some("@zzz"));
        assert_eq!(
            say(
                &[
                    "change.opened",
                    "change.updated",
                    "pipeline.failed",
                    "change.commented",
                    "message.mention"
                ],
                "gitlab"
            )
            .as_deref(),
            Some("Merge requests, pipelines, comments, mentions of @zzz")
        );
        assert_eq!(
            say(&["change.opened"], "github").as_deref(),
            Some("Pull requests")
        );
        assert_eq!(
            say(&["change.opened"], "gerrit").as_deref(),
            Some("Changes")
        );
        assert_eq!(
            say(
                &[
                    "message.mention",
                    "message.dm",
                    "message.channel",
                    "message.thread_reply"
                ],
                "slack"
            )
            .as_deref(),
            Some("Direct messages, channel messages, thread replies, mentions of @zzz")
        );
        assert_eq!(
            say(
                &[
                    "ticket.assigned",
                    "ticket.commented",
                    "ticket.mentioned",
                    "ticket.created"
                ],
                "jira"
            )
            .as_deref(),
            Some("Tickets, comments, mentions of @zzz")
        );
        assert_eq!(
            say(
                &[
                    "alert.fired",
                    "alert.resolved",
                    "query.threshold_breached",
                    "deploy.finished"
                ],
                "splunk"
            )
            .as_deref(),
            Some("Alerts, query results, deploys")
        );
        assert_eq!(say(&["test.ping"], "x"), None);
        assert_eq!(
            reports(["message.mention"], "slack", None).as_deref(),
            Some("Mentions")
        );
    }

    #[test]
    fn restart_required_names_the_one_changed_field() {
        assert_eq!(
            restart_line("GitLab", true, &["Base URL".into()]),
            "the new base URL is used after a restart"
        );
        assert_eq!(
            restart_line("GitLab", true, &["Base URL".into(), "Projects".into()]),
            "the new settings are used after a restart"
        );
        assert_eq!(
            restart_line("GitLab", false, &["Base URL".into()]),
            "the new base URL is used once GitLab restarts where it runs"
        );
        assert_eq!(
            restart_line("GitLab", false, &[]),
            "the new settings are used once GitLab restarts where it runs"
        );
        assert_eq!(small_first("API key"), "API key");
    }

    #[test]
    fn a_failed_save_says_why() {
        use crate::api::client::CallError;
        use armageddon_proto::local_api::{ApiError, ApiErrorCode};
        let api = |value: serde_json::Value| {
            CallError::Api(serde_json::from_value::<ApiError>(value).unwrap())
        };
        assert_eq!(
            save_error(
                &api(
                    serde_json::json!({"code": "unavailable", "message": "", "failure": {"kind": "timeout"}})
                ),
                "GitLab"
            ),
            "GitLab didn't answer in time. Its settings may have changed"
        );
        assert_eq!(
            save_error(
                &api(serde_json::json!({"code": "unavailable", "message": ""})),
                "GitLab"
            ),
            "GitLab can't be reached, so nothing was saved"
        );
        assert_eq!(
            save_error(
                &api(serde_json::json!({"code": "forbidden", "message": ""})),
                "GitLab"
            ),
            "This app can't change settings"
        );
        assert_eq!(
            save_error(&CallError::NotAllowed, "GitLab"),
            "This app can't change settings"
        );
        assert_eq!(
            save_error(
                &CallError::Api(ApiError::new(ApiErrorCode::Internal, "")),
                "GitLab"
            ),
            "Couldn't save: internal"
        );
    }

    #[test]
    fn the_daemons_log_lines_are_said_in_the_apps_words() {
        use armageddon_proto::local_api::bridges::Event;
        let tz = TimeZone::UTC;
        let at = At {
            now: "2026-12-15T11:00:00Z".parse().unwrap(),
            tz: &tz,
        };
        let say = |event: serde_json::Value| {
            daemon_line(&serde_json::from_value::<Event>(event).unwrap(), at)
        };
        assert_eq!(say(serde_json::json!({"kind": "started"})), "Started");
        assert_eq!(
            say(serde_json::json!({"kind": "leftover_ended", "pid": 4242})),
            "Ended the copy the last run left (pid 4242)"
        );
        assert_eq!(
            say(serde_json::json!({"kind": "state_dir_held", "holder": 4242})),
            "Another copy holds its folder (pid 4242)"
        );
        assert_eq!(
            say(serde_json::json!({"kind": "state_dir_held"})),
            "Another copy holds its folder"
        );
        assert_eq!(
            say(serde_json::json!({"kind": "stopping", "reason": "restart"})),
            "Stopping (restart)"
        );
        assert_eq!(
            say(serde_json::json!({"kind": "killed", "after_seconds": 5})),
            "Killed 5 s after it was asked to stop"
        );
        assert_eq!(
            say(
                serde_json::json!({"kind": "exited", "exit": {"kind": "code", "code": 2}, "ran_ms": 400})
            ),
            "Exited with status 2 after 0.4 s"
        );
        assert_eq!(
            say(serde_json::json!({"kind": "restart_scheduled", "at": "2026-12-15T11:40:00Z"})),
            "Starting again at 11:40"
        );
        assert_eq!(
            say(
                serde_json::json!({"kind": "spawn_failed", "failure": "not_found", "os_error": "No such file or directory"})
            ),
            "Couldn't start: No such file or directory"
        );
        assert_eq!(say(serde_json::json!({"kind": "paused"})), "paused");
        let dropped = |fields: &[&str], more: u32| {
            say(
                serde_json::json!({"kind": "settings_secret_dropped", "fields": fields, "more": more}),
            )
        };
        assert_eq!(
            dropped(&["server.token"], 0),
            "Its settings held the value of server.token, a secret. It was left out."
        );
        assert_eq!(
            dropped(&["server.token", "auth.key"], 0),
            "Its settings held the values of server.token and auth.key, secrets. They were left out."
        );
        assert_eq!(
            dropped(&["server.token", "auth.key", "db.password"], 2),
            "Its settings held the values of server.token, auth.key, db.password and 2 more, \
             secrets. They were left out."
        );
    }
}
