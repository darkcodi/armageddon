//! What a bridge's author writes: a [`Bridge`], which describes the bridge and configures it,
//! and what the SDK hands back to it, [`Ctx`].

use std::future::Future;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::Pacer;

use armageddon_proto::actions::ActionRequest;
use armageddon_proto::check::{CheckRequest, CheckResponse};
use armageddon_proto::error::Problem;
use armageddon_proto::hello::{
    Account, ActionKindDecl, BridgeInfo, PreconditionDecl, RequestKindDecl, Scope,
};
use armageddon_proto::limits::{DEFAULT_MAX_IN_FLIGHT, MAX_KINDS, MAX_PRECONDITIONS};
use armageddon_proto::requests::RequestCall;
use armageddon_proto::text::Bounded;
use armageddon_proto::vocab::{StandardActionKind, StandardRequestKind};
use armageddon_proto::{
    ActionKind, BridgeState, ErrorCode, Event, EventKind, IdempotencyKey, PreconditionName,
    RequestId, RequestKind, ScanReport, ScanStatus, StatusPush, System, Timestamp, Window,
};
use serde_json::Value;

use super::actions::{Acted, outcome_of};
use super::keys::SettleError;
use super::log::Level;
use super::outbox::{DEFAULT_CAP, PushError};
use super::requests::Answered;
use super::scans::{Past, Scanned};
use super::settings::{SecretStore, Settings};
use super::shared::{Described, Shared};

/// What [`Bridge::check_preconditions`] answered for `POST /v1/check` (SPEC §9.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    /// `200 OK` with the check result.
    Reply(CheckResponse),
    /// An HTTP error (e.g. `422`, `429`, `502`, `503`), never `200`.
    Error {
        code: ErrorCode,
        message: String,
        retry_after_seconds: Option<u64>,
    },
}

impl CheckOutcome {
    pub fn ok() -> Self {
        Self::Reply(CheckResponse::Ok)
    }

    pub fn failed(
        precondition: PreconditionName,
        found: impl Into<String>,
        message: Option<String>,
    ) -> Self {
        Self::Reply(CheckResponse::Failed {
            precondition,
            found: found.into(),
            message,
        })
    }

    pub fn unsupported(precondition: PreconditionName, message: impl Into<String>) -> Self {
        Self::Reply(CheckResponse::Unsupported {
            precondition,
            message: message.into(),
        })
    }

    pub fn error(
        code: ErrorCode,
        message: impl Into<String>,
        retry_after_seconds: Option<u64>,
    ) -> Self {
        Self::Error {
            code,
            message: message.into(),
            retry_after_seconds,
        }
    }
}

/// A bridge, as its author writes it. The SDK does the protocol: it serves SPEC §9, checks the
/// token, says hello, keeps the settings and secrets, and pushes through a durable outbox.
pub trait Bridge: Send + Sync + 'static {
    /// Who the bridge is and what it can do, fixed for the process.
    fn describe(&self) -> Describe;

    /// `PUT /v1/settings`: what is wrong with `settings`, each problem at its path. Any problem
    /// answers `422 invalid_settings`, and nothing changes.
    fn validate(&self, _settings: &Settings) -> Vec<Problem> {
        Vec::new()
    }

    /// Whether going from `old` to `new` takes a restart to take effect (SPEC §9.3).
    fn restart_required(&self, _old: &Settings, _new: &Settings) -> bool {
        false
    }

    /// At start, and after each accepted `PUT` or [`Ctx::reconfigure`]: the state, account and
    /// scopes hello announces. An unconfigured bridge answers [`Configured::needs_settings`].
    fn configure(&self, settings: &Settings, ctx: &Ctx) -> impl Future<Output = Configured> + Send;

    /// Performs an action the person approved, exactly as sent (SPEC §12.1): not reworded, not
    /// sent elsewhere, not split. The SDK calls it at most once per key, across restarts too,
    /// only for a kind [`Describe`] declared, with only the preconditions declared for it, and
    /// never after its deadline. Actions come one at a time, so a slow one holds up the rest:
    /// give the outside calls your own timeouts, and answer [`Acted::Unknown`] when one runs
    /// out. `test.echo` never comes here: the SDK performs it.
    ///
    /// Check every precondition the action carries before acting, and answer
    /// [`Acted::precondition_failed`] when one doesn't hold.
    fn act(&self, action: &ActionRequest, ctx: &Ctx) -> impl Future<Output = Acted> + Send {
        let _ = (action, ctx);
        async { Acted::failed(ErrorCode::Internal, "this bridge performs no actions") }
    }

    /// Problems with an action's payload, beyond what its kind's schema says: each one's path
    /// below `payload`. Any problem refuses the action with `422 invalid_payload` before it is
    /// taken (SPEC §9.4). A standard kind's payload is already read by its schema; a vendor
    /// kind's is checked only here. Never called for `test.echo`.
    fn check_payload(&self, _action: &ActionRequest) -> Vec<Problem> {
        Vec::new()
    }

    /// Scans one scope over one window, half-open by `occurred_at` (SPEC §11): every event in
    /// it, and the truth about it. Answer [`Scanned::complete`] only when nothing in the window
    /// can be missing; when unsure, [`Scanned::partial`] (SPEC §11.2).
    ///
    /// The SDK picks the windows: from where the scope's last complete window ended, less
    /// [`Options::scan_overlap`], to now, at most [`Options::scan_step`] long, so a bridge
    /// that slept catches up in steps (SPEC §21.6). Each scope with an interval is scanned on
    /// it while the bridge is `ok` or `degraded`; a `scan` request scans now. Up to
    /// [`Options::max_concurrent_scans`] distinct scopes run at once (never the same scope with
    /// itself), each for at most [`Options::scan_timeout`], and within a `scan` request's
    /// deadline. The events are pushed before the report, and a window comes again until it is
    /// complete. Only scopes with an interval are scanned, and `scan` is declared once one has.
    fn scan(
        &self,
        scope: &Scope,
        window: Window,
        ctx: &Ctx,
    ) -> impl Future<Output = Scanned> + Send {
        let _ = (scope, window, ctx);
        async { Scanned::failed(ErrorCode::Unavailable, "this bridge doesn't scan") }
    }

    /// Scans one past window of one scope, for an import that the person asked for (SPEC §11.5):
    /// up to [`Options::history_step`] long, and never in the way of the normal scans, which it
    /// can run beside. By default it is one [`scan`](Bridge::scan) of that window. A bridge
    /// whose source needs other queries that far back, or allows more of them, has its own.
    ///
    /// When the source keeps nothing older than some point in the window, answer what there is
    /// after it, with [`Past::since`]: the person is told which dates could be covered. When a
    /// window has too much in it, answer what was read as [`Scanned::partial`]: a shorter one is
    /// asked for next.
    ///
    /// One runs at a time, for at most [`Options::scan_timeout`] and until the request's
    /// deadline. It is dropped where it waits when the person cancels or the bridge stops.
    fn history(
        &self,
        scope: &Scope,
        window: Window,
        ctx: &Ctx,
    ) -> impl Future<Output = Past> + Send {
        async move { self.scan(scope, window, ctx).await.into() }
    }

    /// Answers a request of a kind [`Describe::request`] declared (SPEC §13): never `scan`,
    /// `history` or `test.ping`, which the SDK answers. Requests are read-only: change nothing
    /// outside to answer one. `thread` and `search` answer [`Answered::events`]; `object` and
    /// `change.diff` a result of their shape. Several may run at once, up to
    /// [`Options::max_in_flight`], each until its deadline: one still running then is cut off,
    /// and fails `expired`, as one that the daemon cancels does at once. The SDK sets each
    /// event's `request_id`, and pushes the events before the outcome.
    fn request(&self, call: &RequestCall, ctx: &Ctx) -> impl Future<Output = Answered> + Send {
        let _ = (call, ctx);
        async { Answered::failed(ErrorCode::Internal, "this bridge answers no requests") }
    }

    /// Problems with a request's params, beyond what its kind's schema says: each one's path
    /// below `params`. Any problem refuses the request with `422 invalid_params` (SPEC §9.6). A
    /// standard kind's params are already read by its schema; a vendor kind's are checked only
    /// here. Never called for `scan`, `history` or `test.ping`.
    fn check_params(&self, _call: &RequestCall) -> Vec<Problem> {
        Vec::new()
    }

    /// Evaluates named preconditions without performing any outside write (`POST /v1/check`,
    /// SPEC §9.7, §12.4). The default returns [`CheckResponse::Ok`] for empty preconditions and
    /// [`CheckResponse::Unsupported`] for any unhandled precondition name.
    fn check_preconditions(
        &self,
        req: &CheckRequest,
        ctx: &Ctx,
    ) -> impl Future<Output = CheckOutcome> + Send {
        let _ = ctx;
        let reply = match req.preconditions.names().next() {
            None => CheckResponse::Ok,
            Some(precondition) => CheckResponse::Unsupported {
                message: format!("this bridge does not evaluate precondition {precondition}"),
                precondition,
            },
        };
        async move { CheckOutcome::Reply(reply) }
    }

    /// How the SDK runs this bridge.
    fn options(&self) -> Options {
        Options::default()
    }

    /// Where secrets are kept: `secrets.json` in the state folder unless the bridge brings its
    /// own store, such as the OS keyring.
    fn secrets(&self) -> Option<Box<dyn SecretStore>> {
        None
    }
}

/// The upper bound on [`Options::max_concurrent_scans`].
const MAX_CONCURRENT_SCANS: usize = 16;

/// The bounds on [`Options::history_step`], which hello says in whole seconds.
const HISTORY_STEPS: RangeInclusive<Duration> =
    Duration::from_secs(1)..=Duration::from_secs(366 * 24 * 60 * 60);

/// How the SDK runs a bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// How many daemon calls it accepts at once, declared in hello (SPEC §8.1).
    pub max_in_flight: u32,
    /// How many bytes may wait in the outbox before events are refused.
    pub outbox_cap: u64,
    /// How far back each window starts before the last complete one ended, for events the
    /// source indexes late (SPEC §11.2).
    pub scan_overlap: Duration,
    /// The longest window: a scope far behind is caught up in steps this long.
    pub scan_step: Duration,
    /// How long one scan may run: past it, the scan is cut off, reported `failed`, and its
    /// window comes again.
    pub scan_timeout: Duration,
    /// How many distinct scopes may be scanned at once (1..=16, default 1). The same scope
    /// is never scanned concurrently with itself.
    pub max_concurrent_scans: usize,
    /// The longest window that [`Bridge::history`] is asked for at once (a second to 366 days,
    /// default a day), declared in hello (SPEC §8.1).
    pub history_step: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            outbox_cap: DEFAULT_CAP,
            scan_overlap: Duration::from_secs(5 * 60),
            scan_step: Duration::from_secs(60 * 60),
            scan_timeout: Duration::from_secs(10 * 60),
            max_concurrent_scans: 1,
            history_step: Duration::from_secs(24 * 60 * 60),
        }
    }
}

/// Who a bridge is and what it can do (SPEC §8.1). `test.echo` and `test.ping` are added by the
/// SDK, which answers them.
#[derive(Clone, Debug)]
pub struct Describe {
    name: String,
    version: String,
    display_name: Option<String>,
    icon: Option<String>,
    system: String,
    settings_schema: Option<Value>,
    event_kinds: Vec<String>,
    actions: Vec<DeclaredAction>,
    requests: Vec<Asked>,
    preconditions: Vec<PreconditionDecl>,
    precondition_problems: Vec<Problem>,
    starting: Option<Starting>,
}

/// An action kind as [`Describe`] was told it.
#[derive(Clone, Debug)]
struct DeclaredAction {
    kind: String,
    label: String,
    description: Option<String>,
    payload_schema: Option<Value>,
    preconditions: Vec<String>,
}

/// The settings a bridge starts with on a state folder that has none yet.
#[derive(Clone, Debug)]
pub(crate) struct Starting {
    pub(crate) revision: u64,
    pub(crate) values: serde_json::Map<String, Value>,
    pub(crate) secrets: std::collections::BTreeMap<String, armageddon_proto::Secret>,
}

/// A request kind as [`Describe`] was told it.
#[derive(Clone, Debug)]
struct Asked {
    kind: String,
    label: Option<String>,
    description: Option<String>,
    sensitive: bool,
    params_schema: Option<Value>,
    result_schema: Option<Value>,
}

impl Describe {
    /// `name` and `version` are shown to the person; `system` is the ref system the bridge
    /// speaks for (SPEC §6.1), such as `slack`.
    pub fn new(
        name: impl Into<String>,
        version: impl Into<String>,
        system: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            display_name: None,
            icon: None,
            system: system.into(),
            settings_schema: None,
            event_kinds: Vec::new(),
            actions: Vec::new(),
            requests: Vec::new(),
            preconditions: Vec::new(),
            precondition_problems: Vec::new(),
            starting: None,
        }
    }

    /// Optional human-facing display name (SPEC §8.1), such as `"GitLab"` or `"Slack"`.
    pub fn display_name(mut self, display_name: impl Into<String>) -> Self {
        self.display_name = Some(display_name.into());
        self
    }

    /// Optional Lucide icon slug (SPEC §8.1), such as `"git-merge"` or `"message-square"`.
    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// The settings it starts with on a state folder that has none yet, at revision
    /// `r<revision>` (at least 1): as though a `PUT` had set them, so [`Bridge::validate`]
    /// checks them, `values` holds no secret, and each of `secrets` is a secret field of the
    /// schema. They are written once; a `PUT` replaces them as any other.
    pub fn starting_settings(
        mut self,
        revision: u64,
        values: serde_json::Map<String, Value>,
        secrets: impl IntoIterator<Item = (String, armageddon_proto::Secret)>,
    ) -> Self {
        self.starting = Some(Starting {
            revision,
            values,
            secrets: secrets.into_iter().collect(),
        });
        self
    }

    /// The settings form (SPEC §14). Fields with `"format": "secret"` are kept as secrets.
    pub fn settings_schema(mut self, schema: Value) -> Self {
        self.settings_schema = Some(schema);
        self
    }

    /// The kinds of events it may push (SPEC §15.1).
    pub fn event_kinds<S: Into<String>>(mut self, kinds: impl IntoIterator<Item = S>) -> Self {
        self.event_kinds.extend(kinds.into_iter().map(Into::into));
        self
    }

    /// A standard action kind it performs, with the preconditions it checks (SPEC §12.4).
    pub fn action<S: Into<String>>(
        mut self,
        kind: impl Into<String>,
        label: impl Into<String>,
        preconditions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.actions.push(DeclaredAction {
            kind: kind.into(),
            label: label.into(),
            description: None,
            payload_schema: None,
            preconditions: preconditions.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// A standard action kind it performs, with a short description for agents and the UI.
    pub fn action_described<S: Into<String>>(
        mut self,
        kind: impl Into<String>,
        label: impl Into<String>,
        description: impl Into<String>,
        preconditions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.actions.push(DeclaredAction {
            kind: kind.into(),
            label: label.into(),
            description: Some(description.into()),
            payload_schema: None,
            preconditions: preconditions.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// A vendor action kind (`x.<system>.<name>`), with its payload's schema (SPEC §15.4).
    pub fn vendor_action<S: Into<String>>(
        mut self,
        kind: impl Into<String>,
        label: impl Into<String>,
        payload_schema: Value,
        preconditions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.actions.push(DeclaredAction {
            kind: kind.into(),
            label: label.into(),
            description: None,
            payload_schema: Some(payload_schema),
            preconditions: preconditions.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// A vendor action kind (`x.<system>.<name>`), with a short description for agents and the
    /// UI, and its payload's schema (SPEC §15.4).
    pub fn vendor_action_described<S: Into<String>>(
        mut self,
        kind: impl Into<String>,
        label: impl Into<String>,
        description: impl Into<String>,
        payload_schema: Value,
        preconditions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.actions.push(DeclaredAction {
            kind: kind.into(),
            label: label.into(),
            description: Some(description.into()),
            payload_schema: Some(payload_schema),
            preconditions: preconditions.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// A standard request kind it answers (SPEC §13.4). `scan`, `history` and `test.ping` are
    /// the SDK's: the first two are declared once a scope has an interval.
    pub fn request(mut self, kind: impl Into<String>) -> Self {
        self.requests.push(Asked {
            kind: kind.into(),
            label: None,
            description: None,
            sensitive: false,
            params_schema: None,
            result_schema: None,
        });
        self
    }

    /// A standard request kind it answers, with the few words the app shows for it: "Search
    /// pages" (SPEC §8.1).
    pub fn request_labelled(mut self, kind: impl Into<String>, label: impl Into<String>) -> Self {
        self.requests.push(Asked {
            kind: kind.into(),
            label: Some(label.into()),
            description: None,
            sensitive: false,
            params_schema: None,
            result_schema: None,
        });
        self
    }

    /// A standard request kind marked `sensitive`, with a label and description for agents.
    pub fn sensitive_request(
        mut self,
        kind: impl Into<String>,
        label: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        self.requests.push(Asked {
            kind: kind.into(),
            label: Some(label.into()),
            description: Some(description.into()),
            sensitive: true,
            params_schema: None,
            result_schema: None,
        });
        self
    }

    /// A request kind with full tool metadata: label, description, sensitivity flag, and optional
    /// params schema.
    pub fn request_described(
        mut self,
        kind: impl Into<String>,
        label: impl Into<String>,
        description: impl Into<String>,
        sensitive: bool,
        params_schema: Option<Value>,
    ) -> Self {
        self.requests.push(Asked {
            kind: kind.into(),
            label: Some(label.into()),
            description: Some(description.into()),
            sensitive,
            params_schema,
            result_schema: None,
        });
        self
    }

    /// A vendor request kind (`x.<system>.<name>`), with its label and the schemas of its params
    /// and result (SPEC §13.4).
    pub fn vendor_request(
        mut self,
        kind: impl Into<String>,
        label: impl Into<String>,
        params_schema: Value,
        result_schema: Value,
    ) -> Self {
        self.requests.push(Asked {
            kind: kind.into(),
            label: Some(label.into()),
            description: None,
            sensitive: false,
            params_schema: Some(params_schema),
            result_schema: Some(result_schema),
        });
        self
    }

    /// Declares an open precondition object that this bridge evaluates (SPEC §8.1, §12.4).
    pub fn precondition(mut self, decl: PreconditionDecl) -> Self {
        self.preconditions.push(decl);
        self
    }

    /// Convenience builder for declaring an open precondition object (SPEC §8.1, §12.4).
    /// Invalid names or action kinds are recorded and reported when [`Describe`] is checked.
    pub fn precondition_decl<S: Into<String>>(
        mut self,
        name: impl Into<String>,
        for_actions: impl IntoIterator<Item = S>,
        params: Option<Value>,
        about: impl Into<String>,
        is_default: bool,
    ) -> Self {
        let index = self.preconditions.len();
        let name_str = name.into();
        let name = match PreconditionName::try_from(name_str.as_str()) {
            Ok(name) => name,
            Err(e) => {
                self.precondition_problems.push(Problem::new(
                    format!("preconditions[{index}].name"),
                    e.to_string(),
                ));
                return self;
            }
        };
        let mut bounded: Bounded<ActionKind, MAX_KINDS> = Bounded::new();
        for (j, kind) in for_actions.into_iter().enumerate() {
            let kind_str = kind.into();
            match ActionKind::try_from(kind_str.as_str()) {
                Ok(kind) => {
                    if let Err(e) = bounded.try_push(kind) {
                        self.precondition_problems.push(Problem::new(
                            format!("preconditions[{index}].for"),
                            e.to_string(),
                        ));
                    }
                }
                Err(e) => {
                    self.precondition_problems.push(Problem::new(
                        format!("preconditions[{index}].for[{j}]"),
                        e.to_string(),
                    ));
                }
            }
        }
        self.preconditions.push(PreconditionDecl {
            name,
            for_actions: bounded,
            params,
            about: about.into(),
            default: is_default,
        });
        self
    }

    /// Checks every name, adds `test.echo` and `test.ping`, and checks the whole as hello
    /// would be checked (SPEC §8.1).
    pub(crate) fn check(self, options: &Options) -> Result<Described, Vec<Problem>> {
        let mut problems = Vec::new();
        let system = System::try_from(self.system.as_str());
        if let Err(e) = &system {
            problems.push(Problem::new("system", e.to_string()));
        }
        if self.starting.as_ref().is_some_and(|s| s.revision == 0) {
            problems.push(Problem::new(
                "starting_settings.revision",
                "at least 1: r0 is a state folder with no settings",
            ));
        }
        let mut event_kinds = Vec::new();
        for (i, kind) in self.event_kinds.iter().enumerate() {
            match EventKind::try_from(kind.as_str()) {
                Ok(kind) => event_kinds.push(kind),
                Err(e) => problems.push(Problem::new(format!("event_kinds[{i}]"), e.to_string())),
            }
        }
        let mut action_kinds = Vec::new();
        for (i, action) in self.actions.into_iter().enumerate() {
            let kind = match ActionKind::try_from(action.kind.as_str()) {
                Ok(kind) => kind,
                Err(e) => {
                    problems.push(Problem::new(
                        format!("action_kinds[{i}].kind"),
                        e.to_string(),
                    ));
                    continue;
                }
            };
            let mut names = Vec::new();
            for (j, name) in action.preconditions.iter().enumerate() {
                match PreconditionName::try_from(name.as_str()) {
                    Ok(name) => names.push(name),
                    Err(e) => problems.push(Problem::new(
                        format!("action_kinds[{i}].preconditions[{j}]"),
                        e.to_string(),
                    )),
                }
            }
            let count = names.len();
            let Ok(preconditions) = names.try_into() else {
                problems.push(Problem::new(
                    format!("action_kinds[{i}].preconditions"),
                    format!(
                        "{count} declared; an action kind declares at most {MAX_PRECONDITIONS} \
                         (SPEC §8.1)"
                    ),
                ));
                continue;
            };
            action_kinds.push(ActionKindDecl {
                kind,
                label: action.label,
                description: action.description,
                payload_schema: action.payload_schema,
                preconditions,
            });
        }
        if !action_kinds
            .iter()
            .any(|a| a.kind == StandardActionKind::TestEcho)
        {
            action_kinds.push(ActionKindDecl {
                kind: StandardActionKind::TestEcho.into(),
                label: "Test".to_owned(),
                description: None,
                payload_schema: None,
                preconditions: Bounded::new(),
            });
        }
        let mut request_kinds = Vec::new();
        for (i, asked) in self.requests.into_iter().enumerate() {
            match RequestKind::try_from(asked.kind.as_str()) {
                Ok(kind) => request_kinds.push(RequestKindDecl {
                    kind,
                    label: asked.label,
                    description: asked.description,
                    sensitive: asked.sensitive,
                    params_schema: asked.params_schema,
                    result_schema: asked.result_schema,
                }),
                Err(e) => problems.push(Problem::new(format!("request_kinds[{i}]"), e.to_string())),
            }
        }
        if !request_kinds
            .iter()
            .any(|r| r.kind == StandardRequestKind::TestPing)
        {
            request_kinds.push(RequestKindDecl {
                kind: StandardRequestKind::TestPing.into(),
                label: None,
                description: None,
                sensitive: false,
                params_schema: None,
                result_schema: None,
            });
        }
        if options.max_in_flight == 0 {
            problems.push(Problem::new("limits.max_in_flight", "at least 1"));
        }
        if options.scan_timeout.is_zero() {
            problems.push(Problem::new("options.scan_timeout", "longer than zero"));
        }
        if options.scan_step <= options.scan_overlap {
            problems.push(Problem::new(
                "options.scan_step",
                "longer than options.scan_overlap, or scans never catch up",
            ));
        }
        if options.max_concurrent_scans == 0 || options.max_concurrent_scans > MAX_CONCURRENT_SCANS
        {
            problems.push(Problem::new(
                "options.max_concurrent_scans",
                format!("between 1 and {MAX_CONCURRENT_SCANS}"),
            ));
        }
        if !HISTORY_STEPS.contains(&options.history_step) {
            problems.push(Problem::new(
                "options.history_step",
                "between a second and 366 days",
            ));
        }
        problems.extend(self.precondition_problems);
        if self.preconditions.len() > MAX_KINDS {
            problems.push(Problem::new(
                "preconditions",
                format!(
                    "{} declared; a bridge declares at most {MAX_KINDS} (SPEC §8.1)",
                    self.preconditions.len()
                ),
            ));
        }
        let info = BridgeInfo {
            name: self.name,
            version: self.version,
            display_name: self.display_name,
            icon: self.icon,
        };
        problems.extend(info.check());
        let Ok(system) = system else {
            return Err(problems);
        };
        if !problems.is_empty() {
            return Err(problems);
        }
        Ok(Described {
            info,
            system,
            settings_schema: self.settings_schema,
            starting: self.starting,
            faults: super::faults::Faults::default(),
            event_kinds,
            action_kinds,
            request_kinds,
            preconditions: self.preconditions,
            max_in_flight: options.max_in_flight,
            scan_overlap: options.scan_overlap,
            scan_step: options.scan_step,
            scan_timeout: options.scan_timeout,
            max_concurrent_scans: options.max_concurrent_scans,
            history_step: options.history_step,
        })
    }
}

/// What configure found: the state hello announces, who actions are performed as, and the
/// scopes watched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configured {
    pub(crate) state: BridgeState,
    pub(crate) message: Option<String>,
    pub(crate) until: Option<Timestamp>,
    pub(crate) account: Option<Account>,
    pub(crate) scopes: Vec<Scope>,
}

impl Configured {
    fn with(state: BridgeState, message: Option<String>) -> Self {
        Self {
            state,
            message,
            until: None,
            account: None,
            scopes: Vec::new(),
        }
    }

    /// Working.
    pub fn ok() -> Self {
        Self::with(BridgeState::Ok, None)
    }

    /// Working partly; `message` says what (SPEC §7.4).
    pub fn degraded(message: impl Into<String>) -> Self {
        Self::with(BridgeState::Degraded, Some(message.into()))
    }

    /// Can't work until the person sets something; `message` says what. Nothing is scanned.
    pub fn needs_settings(message: impl Into<String>) -> Self {
        Self::with(BridgeState::NeedsSettings, Some(message.into()))
    }

    /// Can't work; `message` says why.
    pub fn error(message: impl Into<String>) -> Self {
        Self::with(BridgeState::Error, Some(message.into()))
    }

    /// When the state is expected to end, e.g. a rate limit's: "Rate-limited until 11:40"
    /// (SPEC §8.5). Configure runs again only when asked, so a bridge calls
    /// [`Ctx::reconfigure`] once it has passed.
    pub fn until(mut self, at: Timestamp) -> Self {
        self.until = Some(at);
        self
    }

    /// Who actions are performed as (SPEC §8.1).
    pub fn account(mut self, account: Account) -> Self {
        self.account = Some(account);
        self
    }

    /// A scope it watches.
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scopes.push(scope);
        self
    }

    pub fn state(&self) -> BridgeState {
        self.state
    }

    pub fn scopes(&self) -> &[Scope] {
        &self.scopes
    }
}

/// The SDK, as a bridge's own code sees it.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub(crate) shared: Arc<Shared>,
    /// The `history` request it was made for. What the bridge pushes through it carries the
    /// request's id, and moves no scope's point to resume from.
    past: Option<RequestId>,
}

impl Ctx {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self { shared, past: None }
    }

    /// For [`Bridge::history`].
    pub(crate) fn past(shared: Arc<Shared>, request: RequestId) -> Self {
        Self {
            shared,
            past: Some(request),
        }
    }

    /// The wall clock the SDK runs on.
    pub fn now(&self) -> Timestamp {
        self.shared.clock.now()
    }

    /// The bridge's own folder (SPEC §7.2).
    pub fn state_dir(&self) -> &Path {
        &self.shared.state_dir
    }

    /// One line in the bridge's log. Never put a secret in one (SPEC §19).
    pub fn log(&self, level: Level, text: impl AsRef<str>) {
        self.shared.log.line(level, text);
    }

    /// The bridge's state, as health shows it and the daemon is told (SPEC §8.5). The latest
    /// wins; the next configure replaces it.
    pub fn set_status(
        &self,
        state: BridgeState,
        message: Option<String>,
        until: Option<Timestamp>,
    ) {
        self.shared.set_status(StatusPush {
            state,
            message,
            until,
        });
    }

    /// Something hello announces has changed (scopes, the account): configure runs again, and
    /// hello follows (SPEC §7.5).
    pub fn reconfigure(&self) {
        self.shared.request_configure();
    }

    /// Settles an action whose outcome was `unknown`, once the bridge finds out what happened
    /// (SPEC §12.5). `acted` is [`Acted::Succeeded`] or [`Acted::Failed`]. The settled outcome
    /// replaces the `unknown` for good: it is kept and delivered as an outcome is, durably and
    /// at least once, the same bytes each time, and `GET /v1/actions/{key}` answers it.
    ///
    /// Refused, with nothing kept or sent: any other `acted`, a key never received or still
    /// running, an outcome that isn't `unknown`, and a second settle.
    pub async fn settle(&self, key: &IdempotencyKey, acted: Acted) -> Result<(), SettleError> {
        if !matches!(acted, Acted::Succeeded(_) | Acted::Failed(_)) {
            return Err(SettleError::NotAnOutcome);
        }
        let outcome = outcome_of(key, acted, self.now());
        let keys = self.shared.keys.clone();
        let key = key.clone();
        tokio::task::spawn_blocking(move || keys.settle(&key, &outcome))
            .await
            .map_err(|e| SettleError::Io(std::io::Error::other(e)))??;
        self.shared.wake.notify_one();
        Ok(())
    }

    /// Pushes events that belong to no scan, such as a webhook's. When it returns `Ok`, they
    /// are on disk and will be delivered at least once. When it returns [`PushError::Io`], part
    /// of the call may still be delivered after a restart: pushing the same ids again is safe.
    pub async fn push_events(&self, mut events: Vec<Event>) -> Result<(), PushError> {
        self.stamp(&mut events);
        self.shared.push(Shared::event_items(&events, None)?).await
    }

    fn stamp(&self, events: &mut [Event]) {
        if let Some(request) = &self.past {
            for event in events {
                event.request_id = Some(request.clone());
            }
        }
    }

    /// Pushes a scan's events and its report together: the events are delivered first, and
    /// the report is sent only after all of them are (SPEC §8.2, §11.2). If the daemon rejects
    /// one of the events, the report goes as `partial`. An event without a `scan_id` is sent
    /// with the report's.
    ///
    /// A `complete` report moves where the SDK's scans of its scope resume to the end of its
    /// window, by the rule the SDK's own scans follow: once it is in the outbox. A bridge that
    /// backfills or scans its own way isn't scanned over again. One pushed from
    /// [`Bridge::history`] is about the past, and moves nothing.
    ///
    /// At the outbox's cap the call is refused whole ([`PushError::Full`]) and nothing of it is
    /// kept: report the scan `failed` instead (a call with no events is always taken), and
    /// scan the window again later. After [`PushError::Io`], part of the call may still be
    /// delivered after a restart, so scanning the window again with the same ids is safe.
    pub async fn push_scan(
        &self,
        mut events: Vec<Event>,
        mut report: ScanReport,
    ) -> Result<(), PushError> {
        self.stamp(&mut events);
        if let Some(request) = &self.past {
            report.request_id = Some(request.clone());
        }
        self.shared
            .push(self.shared.scan_items(&events, &report)?)
            .await?;
        if report.status == ScanStatus::Complete && self.past.is_none() {
            self.shared.scans.queued(&report.scope, report.window.to());
        }
        Ok(())
    }

    /// Waits `duration` on the SDK's clock, so a test's clock moves it.
    pub async fn sleep(&self, duration: Duration) {
        self.shared.clock.sleep(duration).await;
    }

    /// Whether events are being refused at the outbox's cap.
    pub fn outbox_full(&self) -> bool {
        self.shared.outbox_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_echo_and_test_ping_are_always_declared() {
        let described = Describe::new("Echoes", "0.1.0", "echo")
            .event_kinds(["message.channel"])
            .check(&Options::default())
            .unwrap();
        assert!(
            described
                .action_kinds
                .iter()
                .any(|a| a.kind == StandardActionKind::TestEcho)
        );
        assert!(
            described
                .request_kinds
                .iter()
                .any(|r| r.kind == StandardRequestKind::TestPing)
        );
    }

    #[test]
    fn every_bad_name_is_a_problem_at_its_path() {
        let problems = Describe::new("Bad", "0", "Not A System")
            .event_kinds(["message.dm", "Bad Kind"])
            .action("message.reply", "Reply", ["bad\nname"])
            .request("Bad Request")
            .check(&Options {
                max_in_flight: 0,
                scan_step: Duration::from_secs(300),
                scan_timeout: Duration::ZERO,
                ..Options::default()
            })
            .unwrap_err();
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "system",
                "event_kinds[1]",
                "action_kinds[0].preconditions[0]",
                "request_kinds[0]",
                "limits.max_in_flight",
                "options.scan_timeout",
                "options.scan_step"
            ]
        );
    }

    #[test]
    fn display_name_and_icon_are_populated_and_checked() {
        let described = Describe::new("GitLab", "0.1.0", "gitlab")
            .display_name("GitLab")
            .icon("git-merge")
            .check(&Options::default())
            .unwrap();
        assert_eq!(described.info.display_name.as_deref(), Some("GitLab"));
        assert_eq!(described.info.icon.as_deref(), Some("git-merge"));

        let problems = Describe::new("Bad", "0.1.0", "bad")
            .display_name("   ")
            .icon("Not_A_Slug")
            .check(&Options::default())
            .unwrap_err();
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["bridge.display_name", "bridge.icon"]);
    }

    #[test]
    fn sensitive_and_described_tools_populate_declarations() {
        let described = Describe::new("Logs", "0.1.0", "logs")
            .action_described("message.send", "Send", "Post a status update", ["exists"])
            .sensitive_request("search", "Search logs", "Run a log search")
            .request_described(
                "object",
                "Read object",
                "Fetch one item by ref",
                false,
                Some(serde_json::json!({"type": "object"})),
            )
            .check(&Options::default())
            .unwrap();

        let action = described
            .action_kinds
            .iter()
            .find(|a| a.kind.as_str() == "message.send")
            .unwrap();
        assert_eq!(action.description.as_deref(), Some("Post a status update"));

        let search = described
            .request_kinds
            .iter()
            .find(|r| r.kind.as_str() == "search")
            .unwrap();
        assert!(search.sensitive);
        assert_eq!(search.description.as_deref(), Some("Run a log search"));

        let object = described
            .request_kinds
            .iter()
            .find(|r| r.kind.as_str() == "object")
            .unwrap();
        assert!(!object.sensitive);
        assert_eq!(object.description.as_deref(), Some("Fetch one item by ref"));
        assert_eq!(
            object.params_schema,
            Some(serde_json::json!({"type": "object"}))
        );
    }

    #[test]
    fn max_concurrent_scans_must_be_in_range() {
        for bad in [0, MAX_CONCURRENT_SCANS + 1] {
            let problems = Describe::new("Echoes", "0.1.0", "echo")
                .check(&Options {
                    max_concurrent_scans: bad,
                    ..Options::default()
                })
                .unwrap_err();
            let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
            assert_eq!(paths, ["options.max_concurrent_scans"], "value {bad}");
        }
        for good in [1, 4, MAX_CONCURRENT_SCANS] {
            let described = Describe::new("Echoes", "0.1.0", "echo")
                .check(&Options {
                    max_concurrent_scans: good,
                    ..Options::default()
                })
                .unwrap();
            assert_eq!(described.max_concurrent_scans, good);
        }
    }

    #[test]
    fn history_step_must_be_in_range() {
        let check = |history_step| {
            Describe::new("Echoes", "0.1.0", "echo").check(&Options {
                history_step,
                ..Options::default()
            })
        };
        let day = Duration::from_secs(24 * 60 * 60);
        for bad in [
            Duration::ZERO,
            Duration::from_millis(999),
            day * 366 + Duration::from_secs(1),
        ] {
            let problems = check(bad).unwrap_err();
            let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
            assert_eq!(paths, ["options.history_step"], "{bad:?}");
        }
        for good in [Duration::from_secs(1), day, day * 366] {
            assert_eq!(check(good).unwrap().history_step, good);
        }
    }
}
