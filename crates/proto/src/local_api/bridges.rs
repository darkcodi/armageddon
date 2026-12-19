//! Bridges: the [`Bridge`] object, and every `bridges.*` method's params and answer.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::hello::{Account, Health, Hello, PreconditionDecl, Scope};
use crate::ids::{
    BridgeId, IdempotencyKey, LoopbackUrl, ProtocolVersion, RequestId, Revision, ScopeId, System,
};
use crate::serde_util::{is_default, or_default};
use crate::settings::{Secret, SettingsGet, SettingsPut};
use crate::time::Timestamp;
use crate::vocab::{ActionKind, EventKind, PreconditionName, RequestKind};

use super::autonomy::AutonomyRevision;
use super::wire::{CallFailure, KeyringFailure};
use crate::error::Problem;
use crate::limits::MAX_MESSAGE_CHARS;
use crate::text::cleaned;

/// A registered bridge, as `bridges.list`, `bridges.get` and the `bridges` topic give it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bridge {
    pub id: BridgeId,
    /// The name the person gave it.
    pub name: String,
    pub mode: Mode,
    pub enabled: bool,
    pub registered_at: Timestamp,
    pub status: BridgeStatus,
    /// What its latest accepted hello said; `None` before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hello: Option<HelloFacts>,
    pub coverage: BridgeCoverage,
    /// The newest settings revision the daemon has seen. A form edited from an older one shows
    /// "changed elsewhere".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<Revision>,
    /// A command-mode bridge only: true after `bridges.settings_put` answered
    /// `restart_required`, until its process next starts (Restart, a restart after an exit,
    /// disable and enable, the daemon's own restart). Always false for a URL-mode bridge: the
    /// daemon can't see one restart, so settings_put's own answer is what tells the app.
    #[serde(default, skip_serializing_if = "is_default")]
    pub restart_required: bool,
    /// A command-mode bridge's process start: "Running since 08:02".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_started_at: Option<Timestamp>,
    /// When the bridge was last heard from: a hello, a push or a health answer. URL mode's "Last
    /// heard from".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<Timestamp>,
}

/// One of the bridges shipped inside Armageddon (`armctl bridge run <kind>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinBridge {
    Gitlab,
    Jira,
    Sentry,
    Slack,
    Splunk,
}

impl BuiltinBridge {
    /// Every built-in bridge, in display order.
    pub const ALL: [Self; 5] = [
        Self::Gitlab,
        Self::Jira,
        Self::Sentry,
        Self::Slack,
        Self::Splunk,
    ];

    /// The stable wire, database, and CLI name (`gitlab`, `jira`, `sentry`, `slack`, `splunk`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gitlab => "gitlab",
            Self::Jira => "jira",
            Self::Sentry => "sentry",
            Self::Slack => "slack",
            Self::Splunk => "splunk",
        }
    }

    /// The default human-readable bridge name (`GitLab`, `Jira`, `Sentry`, `Slack`, `Splunk`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Gitlab => "GitLab",
            Self::Jira => "Jira",
            Self::Sentry => "Sentry",
            Self::Slack => "Slack",
            Self::Splunk => "Splunk",
        }
    }

    /// Short description shown in the Add bridge picker.
    pub fn description(self) -> &'static str {
        match self {
            Self::Gitlab => "Merge requests, reviews, and pipelines",
            Self::Jira => "Jira Cloud issues, transitions, and comments",
            Self::Sentry => "Alerts, issues, and stack traces",
            Self::Slack => "Channels, DMs, and mentions via Claude Code",
            Self::Splunk => "Watched queries, count alerts, and log search",
        }
    }
}

impl fmt::Display for BuiltinBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for BuiltinBridge {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "gitlab" => Ok(Self::Gitlab),
            "jira" => Ok(Self::Jira),
            "sentry" => Ok(Self::Sentry),
            "slack" => Ok(Self::Slack),
            "splunk" => Ok(Self::Splunk),
            other => Err(format!(
                "unknown built-in bridge `{other}` (expected gitlab, jira, sentry, slack, or splunk)"
            )),
        }
    }
}

/// How a bridge runs (SPEC §7.1), as registered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Mode {
    /// The daemon starts and stops it (SPEC §7.2).
    Command(Command),
    /// It runs on its own (SPEC §7.3), serving at the address the person gave; the daemon
    /// refuses a hello from any other.
    Url { base_url: LoopbackUrl },
    /// A bridge shipped inside Armageddon; the daemon runs its sibling `armctl bridge run`.
    Builtin { builtin: BuiltinBridge },
}

impl Mode {
    /// Whether the daemon supervises the bridge's process (command or built-in).
    pub fn is_managed(&self) -> bool {
        matches!(self, Self::Command(_) | Self::Builtin { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// The program as the person entered it (`slack-bridge`, `~/bin/confluence-bridge`), shown
    /// as is and given back by the add flow's Back. The daemon runs the absolute path it
    /// resolved at registration or update, which it keeps beside this.
    pub program: String,
    #[serde(default, deserialize_with = "or_default")]
    pub args: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub env: Vec<EnvVar>,
    /// The working folder as the person entered it (`~/bridges/x`), shown as is. The daemon
    /// runs the bridge in the absolute folder it resolves; in its state folder when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// An extra environment variable. A secret one's value stays in the keyring, and comes back as
/// `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvVar {
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub secret: bool,
}

/// How a bridge is to run, supplied when registering or editing it. It is read
/// through a plain struct, so that a bad field is reported at its own path (`mode.args[1]`)
/// rather than at `mode`, as serde's tagged enums would.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", try_from = "NewModeWire")]
pub enum NewMode {
    Command(NewCommand),
    Url { base_url: LoopbackUrl },
    Builtin { builtin: BuiltinBridge },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ModeName {
    Command,
    Url,
    Builtin,
}

#[derive(Deserialize)]
struct NewModeWire {
    mode: ModeName,
    #[serde(default)]
    program: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    args: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    env: Vec<NewEnvVar>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    base_url: Option<LoopbackUrl>,
    #[serde(default)]
    builtin: Option<BuiltinBridge>,
}

impl TryFrom<NewModeWire> for NewMode {
    type Error = &'static str;

    fn try_from(wire: NewModeWire) -> Result<Self, &'static str> {
        match wire.mode {
            ModeName::Command => Ok(Self::Command(NewCommand {
                program: wire
                    .program
                    .ok_or("a command-mode bridge needs `program`")?,
                args: wire.args,
                env: wire.env,
                cwd: wire.cwd,
            })),
            ModeName::Url => Ok(Self::Url {
                base_url: wire.base_url.ok_or("a URL-mode bridge needs `base_url`")?,
            }),
            ModeName::Builtin => Ok(Self::Builtin {
                builtin: wire.builtin.ok_or("a built-in bridge needs `builtin`")?,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewCommand {
    /// The program as the person enters it: a name on `PATH`, `~/…` or a path. The daemon
    /// resolves it to an absolute path then, runs that, and keeps this form for display.
    pub program: String,
    #[serde(default, deserialize_with = "or_default")]
    pub args: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub env: Vec<NewEnvVar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// A variable as the person entered it. Every value prints as `Secret(***)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewEnvVar {
    pub name: String,
    /// Omit the value only when an edit keeps a secret under the same name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Secret>,
    /// Kept in the keyring, never shown again (frame bridge-add-1's lock).
    #[serde(default, skip_serializing_if = "is_default")]
    pub secret: bool,
}

/// Where a bridge stands: the daemon's own states (SPEC §7.4: starting, stopped, unreachable,
/// exited; and blocked, removing) or, once it has said hello, the bridge's (ok, degraded,
/// needs_settings, error). `message` is the bridge's own text, passed on as it came.
///
/// Why it can't run is beside the state: a `starting` or `exited` bridge whose latest hello the
/// daemon refused has `hello_refused`, and a `blocked` one that the keyring stops has
/// `keyring`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BridgeStatus {
    /// Started, or a URL bridge enabled, with no hello taken yet: none from its current process,
    /// or, for a URL bridge, none since its latest was refused.
    Starting {
        since: Timestamp,
        /// Its latest hello, refused: the bridge waits or tries again, and this says why. Only a
        /// refusal newer than the latest hello taken, and from its current process.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hello_refused: Option<HelloRefused>,
    },
    Ok {
        since: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Timestamp>,
    },
    /// Working partly: "Rate-limited until 11:40".
    Degraded {
        since: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Timestamp>,
    },
    NeedsSettings {
        since: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Timestamp>,
    },
    Error {
        since: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Timestamp>,
    },
    /// Disabled.
    Stopped { since: Timestamp },
    /// Its health calls failed `failures` times in a row, 3 or more (SPEC §9.1).
    Unreachable {
        since: Timestamp,
        failures: u32,
        /// How the latest of them failed: `unauthorized` is the bridge refusing the daemon's
        /// token ("Token refused"), the rest that it isn't answering. Left out by a daemon that
        /// doesn't say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<CallFailure>,
    },
    /// A command-mode bridge's process ended unasked (`since` is when).
    Exited {
        since: Timestamp,
        exit: Exit,
        /// When the process that ended had started: with `since`, "after 0.4 s".
        started_at: Timestamp,
        /// When it starts again; `None` after exit 78 or a failed spawn, which wait for the
        /// person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restart_at: Option<Timestamp>,
        /// Whether that process's hello was taken. `false` with no `hello_refused` is frame
        /// bridge-add-3-error's "stopped before it said hello".
        said_hello: bool,
        /// That process's latest hello, refused: it said hello, and this is why it was refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hello_refused: Option<HelloRefused>,
        /// The end of its log, oldest first.
        #[serde(default, deserialize_with = "or_default")]
        last_lines: Vec<LogLine>,
    },
    /// Not started, or its token not accepted, because its keyring item is gone or the keyring
    /// couldn't be used.
    Blocked {
        since: Timestamp,
        reason: BlockedReason,
        /// `keyring_unavailable`: what the keyring did, as an error's `keyring` says it.
        /// `absent` has nothing to unlock; `refused` and `no_answer` wait for an unlock.
        /// `incomplete` requires replacing or removing a missing command secret.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keyring: Option<KeyringFailure>,
    },
    /// A removal that couldn't finish (the keyring delete failed). It is stopped and its token
    /// refused; `bridges.remove` again finishes it.
    Removing { since: Timestamp },
}

impl BridgeStatus {
    /// The state's name on the wire.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Starting { .. } => "starting",
            Self::Ok { .. } => "ok",
            Self::Degraded { .. } => "degraded",
            Self::NeedsSettings { .. } => "needs_settings",
            Self::Error { .. } => "error",
            Self::Stopped { .. } => "stopped",
            Self::Unreachable { .. } => "unreachable",
            Self::Exited { .. } => "exited",
            Self::Blocked { .. } => "blocked",
            Self::Removing { .. } => "removing",
        }
    }

    /// Since when it has been in this state.
    pub fn since(&self) -> Timestamp {
        match self {
            Self::Starting { since, .. }
            | Self::Ok { since, .. }
            | Self::Degraded { since, .. }
            | Self::NeedsSettings { since, .. }
            | Self::Error { since, .. }
            | Self::Stopped { since }
            | Self::Unreachable { since, .. }
            | Self::Exited { since, .. }
            | Self::Blocked { since, .. }
            | Self::Removing { since } => *since,
        }
    }
}

/// The most problems a [`HelloRefused`] keeps: the first, in the order the daemon found them.
pub const MAX_REFUSED_PROBLEMS: usize = 5;

/// A hello the daemon refused (SPEC §8.1): when, and why. Kept in memory until a hello is taken
/// or the daemon restarts; the bridge's next hello says it again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloRefused {
    /// When the daemon answered it.
    pub at: Timestamp,
    /// The first [`MAX_REFUSED_PROBLEMS`] of the answer's problems, each path and message
    /// cleaned and cut to 300 characters: the bridge's words and its schemas' keys. A hello that
    /// didn't parse, or was too large, has one, at the error's field (empty for the whole).
    pub problems: Vec<Problem>,
}

impl HelloRefused {
    /// The refusal kept from an answer's `problems`: bounded and cleaned.
    pub fn new(at: Timestamp, problems: impl IntoIterator<Item = Problem>) -> Self {
        Self {
            at,
            problems: problems
                .into_iter()
                .take(MAX_REFUSED_PROBLEMS)
                .map(|p| {
                    Problem::new(
                        cleaned(&p.path, MAX_MESSAGE_CHARS),
                        cleaned(&p.message, MAX_MESSAGE_CHARS),
                    )
                })
                .collect(),
        }
    }
}

/// How a process ended: `{"kind": "code", "code": 2}`, `{"kind": "signal", "signal": 9}` or
/// `{"kind": "spawn_failed", "failure": "not_found"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Exit {
    Code {
        code: i32,
    },
    Signal {
        signal: i32,
    },
    /// It never started. The OS's own error is in the log, in a `spawn_failed` event.
    SpawnFailed {
        failure: SpawnFailure,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnFailure {
    /// No such program.
    NotFound,
    PermissionDenied,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedReason {
    /// Its token's keyring item is gone or malformed. Regeneration can replace it
    /// unless the command needs secret environment values from that item.
    TokenMissing,
    /// The keyring couldn't be used; the status's `keyring` says how. Locked, or not answering,
    /// it goes on when the keyring does.
    KeyringUnavailable,
}

/// What the bridge's latest accepted hello said (SPEC §8.1), without its schemas: the settings
/// schema comes with `bridges.settings_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloFacts {
    /// When the daemon accepted it.
    pub at: Timestamp,
    pub protocol: ProtocolVersion,
    /// The bridge's own name and version.
    pub name: String,
    pub version: String,
    /// Optional human-facing display name from `hello.bridge.display_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional Lucide icon slug from `hello.bridge.icon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub system: System,
    /// Who actions are performed as: "acts as @zzz".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    pub scopes: Vec<Scope>,
    pub event_kinds: Vec<EventKind>,
    pub action_kinds: Vec<ActionKindFacts>,
    pub request_kinds: Vec<RequestKindFacts>,
    /// Open preconditions this bridge declared in hello.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub preconditions: Vec<PreconditionDecl>,
    /// Whether it declared a settings schema: whether there is a form.
    pub has_settings: bool,
}

impl HelloFacts {
    /// The facts of `hello`, accepted `at`.
    pub fn from_hello(hello: &Hello, at: Timestamp) -> Self {
        Self {
            at,
            protocol: hello.protocol,
            name: hello.bridge.name.clone(),
            version: hello.bridge.version.clone(),
            display_name: hello.bridge.display_name.clone(),
            icon: hello.bridge.icon.clone(),
            system: hello.system.clone(),
            account: hello.account.clone(),
            scopes: hello.scopes.to_vec(),
            event_kinds: hello.event_kinds.to_vec(),
            action_kinds: hello
                .action_kinds
                .iter()
                .map(|decl| ActionKindFacts {
                    kind: decl.kind.clone(),
                    label: decl.label.clone(),
                    description: decl.description.clone(),
                    payload_schema: decl.payload_schema.clone(),
                    preconditions: decl.preconditions.to_vec(),
                })
                .collect(),
            request_kinds: hello
                .request_kinds
                .iter()
                .map(|decl| RequestKindFacts {
                    kind: decl.kind.clone(),
                    label: decl.label.clone(),
                    description: decl.description.clone(),
                    sensitive: decl.sensitive,
                    params_schema: decl.params_schema.clone(),
                })
                .collect(),
            preconditions: hello.preconditions.to_vec(),
            has_settings: hello.settings_schema.is_some(),
        }
    }
}

/// A request kind a bridge answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestKindFacts {
    pub kind: RequestKind,
    /// What the app shows for it: "Search pages".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_schema: Option<Value>,
}

/// An action kind a bridge performs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionKindFacts {
    pub kind: ActionKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_schema: Option<Value>,
    #[serde(default, deserialize_with = "or_default")]
    pub preconditions: Vec<PreconditionName>,
}

/// A bridge's scopes by health, for its row in the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeCoverage {
    pub fresh: u32,
    pub stale: u32,
    pub broken: u32,
    pub archived: u32,
    /// The earliest `complete_until` among its stale and broken scopes (or, for one with no
    /// complete report, when it was declared): "No complete scan for 25 min" is now minus this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind_since: Option<Timestamp>,
}

/// A bridge's secret, as `bridges.token` reveals it. It never prints (`Debug` and `Display`
/// show `armb_[redacted]`), and its buffer is wiped on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct BridgeToken(Zeroizing<String>);

impl BridgeToken {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// The token itself, for the clipboard and the reveal.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Zeroize for BridgeToken {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl ZeroizeOnDrop for BridgeToken {}

impl Serialize for BridgeToken {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BridgeToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

impl fmt::Debug for BridgeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("armb_[redacted]")
    }
}

impl fmt::Display for BridgeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("armb_[redacted]")
    }
}

/// One line of a command-mode bridge's log (SPEC §7.2): the bridge's own text, on stdout or
/// stderr, or the daemon's, which is an [`Event`] the app words, never text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stream", rename_all = "snake_case")]
pub enum LogLine {
    Stdout(BridgeLine),
    Stderr(BridgeLine),
    /// The daemon's own line about the bridge.
    Daemon(DaemonLine),
}

impl LogLine {
    /// Rises by one per line of this bridge, across restarts of the bridge.
    pub fn seq(&self) -> u64 {
        match self {
            Self::Stdout(line) | Self::Stderr(line) => line.seq,
            Self::Daemon(line) => line.seq,
        }
    }

    /// When the daemon captured it.
    pub fn at(&self) -> Timestamp {
        match self {
            Self::Stdout(line) | Self::Stderr(line) => line.at,
            Self::Daemon(line) => line.at,
        }
    }
}

/// A line the bridge wrote, as it wrote it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeLine {
    pub seq: u64,
    pub at: Timestamp,
    /// Read off the text: an optional leading RFC 3339 time, then a level word in any case
    /// (`WARNING` is warn), or `level=<word>`. `None` when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<LogLevel>,
    pub text: String,
    /// The line was longer than the daemon keeps; the rest is gone.
    #[serde(default, skip_serializing_if = "is_default")]
    pub cut: bool,
}

/// A line the daemon wrote about the bridge: an event, which the app words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonLine {
    pub seq: u64,
    pub at: Timestamp,
    pub event: Event,
}

/// What a daemon line says. A passed health check has none: at one a minute it would push the
/// bridge's own lines out of the log, and health shows in the status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Known(DaemonEvent),
    /// An event this build doesn't know, kept by its `kind`.
    Other(String),
}

/// The events this build knows, tagged by `kind`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonEvent {
    /// The process was started.
    Started,
    /// SIGTERM was sent, for `reason`.
    Stopping { reason: StopReason },
    /// It was still running `after_seconds` after SIGTERM, so it got SIGKILL.
    Killed { after_seconds: u32 },
    /// The process ended, having run `ran_ms`.
    Exited { exit: Exit, ran_ms: u64 },
    /// It starts again `at`.
    RestartScheduled { at: Timestamp },
    /// It couldn't be started. `os_error` is the OS's own words, the one free text in a daemon
    /// line.
    SpawnFailed {
        failure: SpawnFailure,
        os_error: String,
    },
    /// The daemon met something about an action of this bridge that shouldn't happen (core's
    /// `Effect::Anomaly`): a key the bridge lost, a final answer it changed. `what` can carry
    /// the bridge's words, so it is cleaned and cut as a status message is (SPEC §8.5), both
    /// when it is made ([`DaemonEvent::anomaly`]) and when it is read.
    Anomaly {
        key: IdempotencyKey,
        #[serde(deserialize_with = "crate::text::cleaned_line")]
        what: String,
    },
    /// The copy an earlier run of the daemon left running, process `pid`, was ended before this
    /// one started (SPEC §7.2).
    LeftoverEnded { pid: u32 },
    /// It exited 75: another copy holds its state folder, process `holder` when the folder's
    /// lock names it (SPEC §7.2).
    StateDirHeld {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder: Option<u32>,
    },
    /// The bridge's settings held a secret's value in `values`, against SPEC §9.2, and the
    /// daemon left it out of what it answered. Told once a hello. `fields` names the first
    /// [`MAX_NAMED`](crate::text::MAX_NAMED) by their dotted places (`server.token`), names the
    /// bridge's schema chose, so each is cleaned and cut to a label's length when made and when
    /// read; `more` counts the rest.
    SettingsSecretDropped {
        #[serde(deserialize_with = "crate::text::cleaned_names")]
        fields: Vec<String>,
        #[serde(default)]
        more: u32,
    },
}

impl DaemonEvent {
    /// Every known `kind`.
    pub const KINDS: [&'static str; 10] = [
        "started",
        "stopping",
        "killed",
        "exited",
        "restart_scheduled",
        "spawn_failed",
        "anomaly",
        "leftover_ended",
        "state_dir_held",
        "settings_secret_dropped",
    ];

    /// An anomaly, its `what` cleaned and cut to 300 characters.
    pub fn anomaly(key: IdempotencyKey, what: &str) -> Self {
        Self::Anomaly {
            key,
            what: crate::text::cleaned(what, crate::limits::MAX_MESSAGE_CHARS),
        }
    }

    /// The secrets' places left out of a bridge's settings: the first
    /// [`MAX_NAMED`](crate::text::MAX_NAMED) named, cleaned and cut, the rest counted.
    pub fn settings_secret_dropped(places: &[String]) -> Self {
        use crate::text::{MAX_NAMED, cleaned};
        Self::SettingsSecretDropped {
            fields: places
                .iter()
                .take(MAX_NAMED)
                .map(|place| cleaned(place, crate::limits::MAX_LABEL_CHARS))
                .collect(),
            more: u32::try_from(places.len().saturating_sub(MAX_NAMED)).unwrap_or(u32::MAX),
        }
    }

    /// How much it matters: an anomaly is an error, a secret left out of a bridge's settings a
    /// warning, and every other event is news.
    pub fn level(&self) -> LogLevel {
        match self {
            Self::Anomaly { .. } => LogLevel::Error,
            Self::SettingsSecretDropped { .. } => LogLevel::Warn,
            Self::Started
            | Self::Stopping { .. }
            | Self::Killed { .. }
            | Self::Exited { .. }
            | Self::RestartScheduled { .. }
            | Self::SpawnFailed { .. }
            | Self::LeftoverEnded { .. }
            | Self::StateDirHeld { .. } => LogLevel::Info,
        }
    }
}

impl Serialize for Event {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Known(event) => event.serialize(serializer),
            Self::Other(kind) => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("kind", kind)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Event {
    /// A known `kind` is read as its event, and a bad one is an error; an unknown `kind` is
    /// [`Event::Other`].
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let kind = value
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::missing_field("kind"))?
            .to_owned();
        if DaemonEvent::KINDS.contains(&kind.as_str()) {
            serde_json::from_value(value)
                .map(Self::Known)
                .map_err(serde::de::Error::custom)
        } else {
            Ok(Self::Other(kind))
        }
    }
}

/// Why the daemon stopped a bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Disabled,
    Restart,
    Update,
    /// Its token was regenerated.
    Regenerate,
    Removed,
    /// The daemon is shutting down.
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

/// `bridges.list`'s params: none. It answers every bridge in the order they were added, the
/// oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListBridges {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeList {
    pub bridges: Vec<Bridge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetBridge {
    pub id: BridgeId,
}

/// `bridges.register`: the daemon makes its token (SPEC §4) and, when enabled, starts it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterBridge {
    /// When `None`, the daemon makes one from `name` in SPEC §6.3's grammar, unique among the
    /// bridges: `confluence`, then `confluence-2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<BridgeId>,
    pub name: String,
    pub mode: NewMode,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// `bridges.update`: a new name and a new way to run, keeping the id and the token. A running
/// command-mode bridge restarts with them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateBridge {
    pub id: BridgeId,
    pub name: String,
    pub mode: NewMode,
}

/// `bridges.edit_connection` changes the connection the person reviewed in Settings.
/// Read `bridges.get` between two `autonomy.get` results with the same revision.
/// An absent revision or `unknown_method` leaves the connection read-only.
/// Never fall back to `bridges.update` or replay after a lost reply.
///
/// The daemon checks the revision before accessing credentials and again when
/// committing the edit. A mismatch is a conflict. The id, command or URL mode,
/// enabled state and bridge token stay fixed. A running command restarts.
/// An omitted secret value retains the existing secret under the same name.
/// On success the caller reloads the registration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditConnection {
    pub id: BridgeId,
    pub revision: AutonomyRevision,
    pub name: String,
    pub mode: NewMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetBridgeEnabled {
    pub id: BridgeId,
    pub enabled: bool,
}

/// On success, `bridges.regenerate_token` invalidates the old token at once. An enabled
/// command bridge restarts with the new one. A URL bridge waits for a new hello.
/// Even a disabled command needs all its secret environment values in the keyring.
/// Otherwise the call leaves it unchanged and returns `unavailable` with
/// [`regeneration_recovery`](super::ApiError::regeneration_recovery).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegenerateToken {
    pub id: BridgeId,
}

/// `bridges.remove`: stops it, and deletes its token, settings and state folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveBridge {
    pub id: BridgeId,
}

/// `bridges.token`: a URL-mode bridge's token. A command-mode bridge's token goes to its own
/// process and nowhere else: asked for one, the daemon answers `invalid_params` at `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealToken {
    pub id: BridgeId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenReveal {
    pub token: BridgeToken,
}

/// `bridges.test`: SPEC §9.1's health call, made now. A bridge that can't be called (no hello,
/// stopped) is `unavailable`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestBridge {
    pub id: BridgeId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum TestResult {
    Answered {
        at: Timestamp,
        took_ms: u64,
        health: Health,
    },
    Failed {
        at: Timestamp,
        failure: CallFailure,
    },
}

/// `bridges.scan_now`: SPEC §13.4's `scan` request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanNow {
    pub id: BridgeId,
    /// The scopes to scan; all of them when empty.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub scopes: Vec<ScopeId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanStarted {
    pub request_id: RequestId,
}

/// `bridges.restart`: a command-mode bridge only; asked for a URL-mode one, the daemon answers
/// `invalid_params` at `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartBridge {
    pub id: BridgeId,
}

/// How many lines `bridges.log` gives unless asked for another number, and the
/// `bridge_log:<id>` snapshot always.
pub const LOG_PAGE: u32 = 500;
/// The most `bridges.log` gives.
pub const MAX_LOG_PAGE: u32 = 1000;

/// `bridges.log`: the newest `limit` lines before `before`, oldest first. Newer lines come on
/// the `bridge_log:<id>` topic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetBridgeLog {
    pub id: BridgeId,
    /// A line's `seq`: only lines before it. `None`: the newest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    /// At most [`MAX_LOG_PAGE`]; [`LOG_PAGE`] when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl GetBridgeLog {
    /// The number of lines to give: `limit` within 1 to [`MAX_LOG_PAGE`].
    pub fn limit(&self) -> u32 {
        self.limit.unwrap_or(LOG_PAGE).clamp(1, MAX_LOG_PAGE)
    }
}

/// Log lines, oldest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogPage {
    pub lines: Vec<LogLine>,
    /// Older lines exist: the limit, or the 16 MiB line, stopped this page.
    pub more: bool,
}

/// `bridges.settings_get`: SPEC §9.2 through the daemon. A bridge that can't be called is
/// `unavailable`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSettings {
    pub id: BridgeId,
}

/// The values and the schema of the same moment: what the form is built from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub settings: SettingsGet,
    /// The latest hello's settings schema (SPEC §14); `None` when it declared none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

/// `bridges.settings_put`: SPEC §9.3 through the daemon. Answers SPEC's
/// `{revision, restart_required}`. The bridge's `409` is `conflict`, with the current revision
/// when the daemon could read it; its `422` is `invalid_settings` with its problems.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutSettings {
    pub id: BridgeId,
    pub put: SettingsPut,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn a_refused_hello_keeps_its_first_five_problems_cleaned_and_cut() {
        let at: Timestamp = "2026-12-15T10:41:01Z".parse().unwrap();
        let problems = (0..7).map(|i| Problem::new(format!("scopes[{i}].id"), "taken twice"));
        let kept = HelloRefused::new(at, problems);
        assert_eq!(kept.problems.len(), MAX_REFUSED_PROBLEMS);
        assert_eq!(kept.problems[4].path, "scopes[4].id");

        // A schema's key and a bridge's words: cut, and nothing that hides or reorders text.
        let long = HelloRefused::new(
            at,
            [Problem::new(
                format!("settings_schema.properties.{}", "k".repeat(400)),
                format!("bad \u{202e}gnp.exe\n{}", "m".repeat(400)),
            )],
        );
        let problem = &long.problems[0];
        assert_eq!(problem.path.chars().count(), 300);
        assert!(problem.path.ends_with("k…"), "{}", problem.path);
        assert_eq!(problem.message.chars().count(), 300);
        assert!(
            problem.message.starts_with("bad gnp.exe mmm"),
            "{}",
            problem.message
        );
    }

    #[test]
    fn what_stops_a_bridge_is_beside_its_state_and_absent_when_none() {
        let since: Timestamp = "2026-12-15T10:41:00Z".parse().unwrap();
        let plain = BridgeStatus::Starting {
            since,
            hello_refused: None,
        };
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({"state": "starting", "since": "2026-12-15T10:41:00Z"})
        );
        let refused = BridgeStatus::Starting {
            since,
            hello_refused: Some(HelloRefused::new(since, [Problem::new("", "not JSON")])),
        };
        let value = serde_json::to_value(&refused).unwrap();
        assert_eq!(
            value["hello_refused"],
            json!({"at": "2026-12-15T10:41:00Z", "problems": [{"path": "", "message": "not JSON"}]})
        );
        assert_eq!(
            serde_json::from_value::<BridgeStatus>(value).unwrap(),
            refused
        );

        let blocked = BridgeStatus::Blocked {
            since,
            reason: BlockedReason::KeyringUnavailable,
            keyring: Some(KeyringFailure::Absent),
        };
        let value = serde_json::to_value(&blocked).unwrap();
        assert_eq!(value["keyring"], "absent");
        assert_eq!(
            serde_json::from_value::<BridgeStatus>(value).unwrap(),
            blocked
        );
        // A daemon from before says no `keyring`: read as none.
        let older: BridgeStatus = serde_json::from_value(
            json!({"state": "blocked", "since": "2026-12-15T10:41:00Z", "reason": "keyring_unavailable"}),
        )
        .unwrap();
        assert!(matches!(older, BridgeStatus::Blocked { keyring: None, .. }));
    }

    #[test]
    fn bridge_token_zeroizes_and_implements_zeroize_on_drop() {
        fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
        assert_zeroize_on_drop::<BridgeToken>();
        let mut token = BridgeToken::new("armb_test_secret_token");
        assert_eq!(token.expose(), "armb_test_secret_token");
        assert_eq!(format!("{token:?}"), "armb_[redacted]");
        assert_eq!(format!("{token}"), "armb_[redacted]");
        let json = serde_json::to_value(&token).unwrap();
        assert_eq!(json, json!("armb_test_secret_token"));
        assert_eq!(serde_json::from_value::<BridgeToken>(json).unwrap(), token);
        token.zeroize();
        assert!(token.expose().is_empty());
    }
}
