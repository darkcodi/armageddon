//! What the SDK's server and tasks share: the stores, the daemon, and the bridge's own state.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use armageddon_proto::hello::{
    ActionKindDecl, BridgeInfo, HelloLimits, PreconditionDecl, RequestKindDecl, Scope,
};
use armageddon_proto::limits::{MAX_MESSAGE_CHARS, MAX_SCOPES};
use armageddon_proto::text::Bounded;
use armageddon_proto::vocab::StandardRequestKind;
use armageddon_proto::{
    BridgeState, Event, EventKind, Hello, LoopbackUrl, ProtocolVersion, RequestId, RequestKind,
    ScanReport, StatusPush, System,
};
use serde_json::Value;
use tokio::sync::{Notify, watch};

use super::bridge::Configured;
use super::clock::SharedClock;
use super::daemon::Daemon;
use super::keys::KeyStore;
use super::log::Log;
use super::outbox::{Kind, NewItem, Outbox, PushError};
use super::points::Points;
use super::requests::RequestStore;
use super::scans::Scans;
use super::settings::SettingsStore;

/// The request kinds that the SDK answers for a bridge that scans.
const SCANNING: [StandardRequestKind; 2] =
    [StandardRequestKind::Scan, StandardRequestKind::History];

/// What the announcer has been asked to do: configure again (then hello), or hello alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Trigger {
    pub(crate) configure: u64,
    pub(crate) hello: u64,
}

/// The bridge as described, checked.
#[derive(Clone, Debug)]
pub(crate) struct Described {
    pub(crate) info: BridgeInfo,
    pub(crate) system: System,
    pub(crate) settings_schema: Option<Value>,
    pub(crate) starting: Option<super::bridge::Starting>,
    /// The rules it is to break: none but in the mock (`super::faults`).
    pub(crate) faults: super::faults::Faults,
    pub(crate) event_kinds: Vec<EventKind>,
    pub(crate) action_kinds: Vec<ActionKindDecl>,
    pub(crate) request_kinds: Vec<RequestKindDecl>,
    pub(crate) preconditions: Vec<PreconditionDecl>,
    pub(crate) max_in_flight: u32,
    pub(crate) scan_overlap: std::time::Duration,
    pub(crate) scan_step: std::time::Duration,
    pub(crate) scan_timeout: std::time::Duration,
    pub(crate) max_concurrent_scans: usize,
    pub(crate) history_step: std::time::Duration,
}

/// The bridge's own state, as health, hello and status show it.
#[derive(Debug, Default)]
struct Own {
    /// What the last configure said; `None` until the first one finishes.
    configured: Option<Configured>,
    /// The bridge's latest `Ctx::set_status`, until the next configure.
    status: Option<StatusPush>,
    /// The daemon refused the token (SPEC §17.1).
    auth_failed: bool,
    /// The daemon refused hello, with its first problem.
    hello_refused: Option<String>,
    /// Events were refused at the outbox's cap.
    outbox_full: bool,
    /// An action is still running past its deadline.
    act_overdue: bool,
    /// The daemon couldn't read a batch this bridge sent (`400 invalid_json`), and none has been
    /// taken since.
    sent_unreadable: bool,
    /// Items the outbox accepted and then lost, unreadable on disk, since the bridge started.
    outbox_lost: u64,
    /// What the daemon last heard: hello's state, or the last status push.
    told: Option<StatusPush>,
}

pub(crate) struct Shared {
    pub(crate) clock: SharedClock,
    pub(crate) log: Log,
    pub(crate) state_dir: PathBuf,
    pub(crate) outbox: Arc<Outbox>,
    pub(crate) daemon: Daemon,
    pub(crate) settings: SettingsStore,
    pub(crate) keys: Arc<KeyStore>,
    pub(crate) requests: Arc<RequestStore>,
    pub(crate) scans: Scans,
    pub(crate) points: Points,
    pub(crate) described: Described,
    pub(crate) base_url: LoopbackUrl,
    own: Mutex<Own>,
    /// Bumped whenever the state health shows may have changed.
    pub(crate) status_changed: watch::Sender<u64>,
    /// `true` while an accepted hello stands: nothing is pushed otherwise (SPEC §7.4).
    pub(crate) gate: watch::Sender<bool>,
    pub(crate) trigger: watch::Sender<Trigger>,
    /// Set once the bridge begins to stop.
    pub(crate) stopping: watch::Sender<bool>,
    /// Something was pushed to the outbox.
    pub(crate) wake: Notify,
    /// `true` while the pusher waits to try again after a push that didn't go through: nothing
    /// is on its way, so a stopping bridge has nothing to wait for.
    pub(crate) push_stalled: AtomicBool,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// `status` with its message as the daemon keeps it: often an outside system's error text, so
/// it is cleaned and cut rather than refused (SPEC §8.5).
fn cleaned(mut status: StatusPush) -> StatusPush {
    status.message = status
        .message
        .map(|m| armageddon_proto::text::cleaned(&m, MAX_MESSAGE_CHARS));
    status
}

fn status(state: BridgeState, message: impl Into<String>) -> StatusPush {
    StatusPush {
        state,
        message: Some(message.into()),
        until: None,
    }
}

impl Shared {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        clock: SharedClock,
        log: Log,
        state_dir: PathBuf,
        outbox: Arc<Outbox>,
        daemon: Daemon,
        settings: SettingsStore,
        keys: Arc<KeyStore>,
        requests: Arc<RequestStore>,
        scans: Scans,
        points: Points,
        described: Described,
        base_url: LoopbackUrl,
    ) -> Self {
        Self {
            clock,
            log,
            state_dir,
            outbox,
            daemon,
            settings,
            keys,
            requests,
            scans,
            points,
            described,
            base_url,
            own: Mutex::new(Own {
                configured: None,
                status: None,
                auth_failed: false,
                hello_refused: None,
                outbox_full: false,
                act_overdue: false,
                sent_unreadable: false,
                outbox_lost: 0,
                told: None,
            }),
            status_changed: watch::Sender::new(0),
            gate: watch::Sender::new(false),
            trigger: watch::Sender::new(Trigger::default()),
            stopping: watch::Sender::new(false),
            wake: Notify::new(),
            push_stalled: AtomicBool::new(false),
        }
    }

    fn own(&self) -> MutexGuard<'_, Own> {
        self.own.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.status_changed.send_modify(|n| *n += 1);
    }

    /// The bridge's state as the bridge itself sees it: what configure or the bridge's last
    /// status said, `degraded` while the outbox is full, or once it has lost an item.
    fn own_status(own: &Own) -> StatusPush {
        let mut current = own.status.clone().unwrap_or_else(|| match &own.configured {
            Some(configured) => StatusPush {
                state: configured.state,
                message: configured.message.clone(),
                until: configured.until,
            },
            None => status(BridgeState::Degraded, "Starting"),
        });
        if own.act_overdue && current.state == BridgeState::Ok {
            current = status(BridgeState::Degraded, "An action has run past its deadline");
        }
        if own.outbox_lost > 0 && current.state == BridgeState::Ok {
            let items = match own.outbox_lost {
                1 => "1 item".to_owned(),
                n => format!("{n} items"),
            };
            current = status(
                BridgeState::Degraded,
                format!(
                    "This bridge lost {items} it had accepted, before sending them; its log names them"
                ),
            );
        }
        if own.sent_unreadable && current.state == BridgeState::Ok {
            current = status(
                BridgeState::Degraded,
                "The daemon can't read what this bridge sends",
            );
        }
        if own.outbox_full && current.state == BridgeState::Ok {
            current = status(
                BridgeState::Degraded,
                "Events are waiting to be sent: the outbox is full",
            );
        }
        cleaned(current)
    }

    /// The state health answers: `error` while the daemon refuses the token or hello, else the
    /// bridge's own.
    pub(crate) fn effective_status(&self) -> StatusPush {
        let own = self.own();
        if own.auth_failed {
            return status(BridgeState::Error, "The daemon refused this bridge's token");
        }
        if let Some(why) = &own.hello_refused {
            return cleaned(status(
                BridgeState::Error,
                format!("The daemon refused this bridge's hello: {why}"),
            ));
        }
        Self::own_status(&own)
    }

    /// What the status push should say next, if the daemon hasn't heard it: the bridge's own
    /// state (the daemon knows about the token and hello itself).
    pub(crate) fn status_to_tell(&self) -> Option<StatusPush> {
        let own = self.own();
        if own.auth_failed || own.hello_refused.is_some() {
            return None;
        }
        let current = Self::own_status(&own);
        (own.told.as_ref() != Some(&current)).then_some(current)
    }

    pub(crate) fn told(&self, status: StatusPush) {
        self.own().told = Some(status);
    }

    /// What configure found, its remote's texts cleaned (each cleaning logged once, here) so
    /// the hello it makes isn't refused for a channel's name.
    pub(crate) fn set_configured(&self, mut configured: Configured) {
        for line in super::remote_text::clean(&mut configured) {
            self.log.warn(line);
        }
        {
            let mut own = self.own();
            own.configured = Some(configured);
            own.status = None;
        }
        self.changed();
    }

    pub(crate) fn set_status(&self, status: StatusPush) {
        self.own().status = Some(status);
        self.changed();
    }

    pub(crate) fn set_act_overdue(&self, overdue: bool) {
        self.own().act_overdue = overdue;
        self.changed();
    }

    pub(crate) fn set_auth_failed(&self, failed: bool) {
        let was = std::mem::replace(&mut self.own().auth_failed, failed);
        if was != failed {
            if failed {
                self.log.error(
                    "the daemon refused this bridge's token: pushing stops, and is tried again \
                     every 60 s",
                );
            } else {
                self.log
                    .info("the daemon accepts this bridge's token again");
            }
            self.changed();
        }
    }

    pub(crate) fn set_hello_refused(&self, why: Option<String>) {
        self.own().hello_refused = why;
        self.changed();
    }

    pub(crate) fn set_outbox_full(&self, full: bool) {
        let was = std::mem::replace(&mut self.own().outbox_full, full);
        if was != full {
            if full {
                self.log
                    .warn("the outbox is full: events are refused until it drains");
            } else {
                self.log
                    .info("the outbox has drained: events are taken again");
            }
            self.changed();
        }
    }

    /// The daemon couldn't read a batch (`true`), or took one (`false`).
    /// How many items the outbox has lost since the bridge started: `degraded` from the first.
    pub(crate) fn set_outbox_lost(&self, lost: u64) {
        let was = std::mem::replace(&mut self.own().outbox_lost, lost);
        if was != lost {
            self.changed();
        }
    }

    pub(crate) fn set_sent_unreadable(&self, unreadable: bool) {
        let was = std::mem::replace(&mut self.own().sent_unreadable, unreadable);
        if was != unreadable {
            if !unreadable {
                self.log
                    .info("the daemon reads what this bridge sends again");
            }
            self.changed();
        }
    }

    pub(crate) fn outbox_full(&self) -> bool {
        self.own().outbox_full
    }

    /// The scopes the last configure declared.
    pub(crate) fn scopes(&self) -> Vec<Scope> {
        self.own()
            .configured
            .as_ref()
            .map(|c| c.scopes.clone())
            .unwrap_or_default()
    }

    /// Whether scopes are scanned on their intervals: configured, and `ok` or `degraded`.
    pub(crate) fn scans_now(&self) -> bool {
        let own = self.own();
        own.configured.is_some()
            && matches!(
                Self::own_status(&own).state,
                BridgeState::Ok | BridgeState::Degraded
            )
    }

    /// The scopes scanned: those with an interval.
    pub(crate) fn scanned_scopes(&self) -> Vec<Scope> {
        let mut scopes = self.scopes();
        scopes.retain(|s| s.interval_seconds.is_some());
        scopes
    }

    /// Whether hello declares `kind`: one the bridge described, `test.ping`, or `scan` and
    /// `history` once a scope has an interval.
    pub(crate) fn declares_request(&self, kind: &RequestKind) -> bool {
        if SCANNING.iter().any(|scanning| kind == scanning) {
            return !self.scanned_scopes().is_empty();
        }
        self.described.request_kinds.iter().any(|d| &d.kind == kind)
    }

    /// Run configure again, then hello.
    pub(crate) fn request_configure(&self) {
        self.trigger.send_modify(|t| t.configure += 1);
    }

    /// The daemon wants hello first (`409 hello_required`): stop pushing until it is accepted.
    pub(crate) fn request_hello(&self) {
        self.gate.send_replace(false);
        self.trigger.send_modify(|t| t.hello += 1);
    }

    /// The hello to send now, or the problems that keep it from being valid.
    pub(crate) fn hello(&self) -> Result<Hello, Vec<armageddon_proto::Problem>> {
        let (configured, state) = {
            let own = self.own();
            (own.configured.clone(), Self::own_status(&own))
        };
        let configured = configured.unwrap_or_else(Configured::ok);
        // `scan` and `history` are the SDK's: declared when the bridge scans, whatever the
        // bridge described, and first, as SPEC §8.1's example has it.
        let mut request_kinds = self.described.request_kinds.clone();
        request_kinds.retain(|d| !SCANNING.iter().any(|kind| d.kind == *kind));
        let scans = configured
            .scopes
            .iter()
            .any(|s| s.interval_seconds.is_some());
        if scans {
            let declared = SCANNING.map(|kind| RequestKindDecl {
                kind: kind.into(),
                label: None,
                description: None,
                sensitive: false,
                params_schema: None,
                result_schema: None,
            });
            request_kinds.splice(0..0, declared);
        }
        let mut scopes = Bounded::new();
        for scope in configured.scopes {
            if scopes.try_push(scope).is_err() {
                return Err(vec![armageddon_proto::Problem::new(
                    "scopes",
                    format!("a bridge declares at most {MAX_SCOPES} scopes"),
                )]);
            }
        }
        let d = &self.described;
        let hello = Hello {
            protocol: ProtocolVersion::CURRENT,
            bridge: d.info.clone(),
            base_url: self.base_url.clone(),
            system: d.system.clone(),
            state: state.state,
            message: state.message,
            account: configured.account,
            scopes,
            event_kinds: bounded(d.event_kinds.clone(), "event_kinds")?,
            action_kinds: bounded(d.action_kinds.clone(), "action_kinds")?,
            request_kinds: bounded(request_kinds, "request_kinds")?,
            preconditions: bounded(d.preconditions.clone(), "preconditions")?,
            settings_schema: d.settings_schema.clone(),
            limits: Some(HelloLimits {
                max_in_flight: Some(d.max_in_flight),
                history_seconds: scans
                    .then(|| u32::try_from(d.history_step.as_secs()).unwrap_or(u32::MAX)),
            }),
        };
        let problems = hello.check();
        if problems.is_empty() {
            Ok(hello)
        } else {
            Err(problems)
        }
    }

    /// Puts `items` in the outbox, durably, and wakes the pusher.
    pub(crate) async fn push(&self, items: Vec<NewItem>) -> Result<(), PushError> {
        let outbox = self.outbox.clone();
        self.pushed(move || outbox.push(items)).await
    }

    /// [`push`](Self::push) for what the request `id` brought. `false`, with nothing kept, when
    /// it was cancelled meanwhile.
    pub(crate) async fn push_answer(
        &self,
        id: &RequestId,
        items: Vec<NewItem>,
    ) -> Result<bool, PushError> {
        let (requests, id) = (self.requests.clone(), id.clone());
        self.pushed(move || requests.push(&id, items)).await
    }

    async fn pushed<T: Send + 'static>(
        &self,
        push: impl FnOnce() -> Result<T, PushError> + Send + 'static,
    ) -> Result<T, PushError> {
        let pushed = tokio::task::spawn_blocking(push)
            .await
            .map_err(|e| PushError::Io(std::io::Error::other(e)))?;
        match &pushed {
            Ok(_) => self.wake.notify_one(),
            Err(PushError::Full) => self.set_outbox_full(true),
            Err(_) => {}
        }
        pushed
    }

    /// A scan's events, then its report, as one push carries them.
    pub(crate) fn scan_items(
        &self,
        events: &[Event],
        report: &ScanReport,
    ) -> Result<Vec<NewItem>, PushError> {
        if let Some(problem) = report.check().first() {
            return Err(PushError::Encode(format!(
                "{}: {}",
                problem.path, problem.message
            )));
        }
        let mut items = Self::event_items(events, Some(report))?;
        let report_item = NewItem {
            kind: Kind::Scan,
            scan: Some(report.scan_id.clone()),
            body: serde_json::to_vec(report).map_err(|e| PushError::Encode(e.to_string()))?,
        };
        if self.described.faults.report_before_events {
            items.insert(0, report_item);
        } else {
            items.push(report_item);
        }
        Ok(items)
    }

    pub(crate) fn event_items(
        events: &[Event],
        scan: Option<&ScanReport>,
    ) -> Result<Vec<NewItem>, PushError> {
        events
            .iter()
            .map(|event| {
                let body = match scan {
                    // The scan run that found it (SPEC §10), unless the bridge said otherwise.
                    Some(report) if event.scan_id.is_none() => serde_json::to_vec(&Event {
                        scan_id: Some(report.scan_id.clone()),
                        ..event.clone()
                    }),
                    _ => serde_json::to_vec(event),
                };
                Ok(NewItem {
                    kind: Kind::Event,
                    scan: scan.map(|s| s.scan_id.clone()),
                    body: body.map_err(|e| PushError::Encode(e.to_string()))?,
                })
            })
            .collect()
    }
}

/// `items` as a hello's list, or the problem at `path` when there are too many.
fn bounded<T, const MAX: usize>(
    items: Vec<T>,
    path: &str,
) -> Result<Bounded<T, MAX>, Vec<armageddon_proto::Problem>> {
    let count = items.len();
    Bounded::try_from(items).map_err(|_| {
        vec![armageddon_proto::Problem::new(
            path,
            format!("{count} declared; a bridge declares at most {MAX} (SPEC §8.1)"),
        )]
    })
}

#[cfg(test)]
mod lost_tests {
    use super::*;

    /// The status says how many items the outbox lost in all, over `ok` only.
    #[test]
    fn the_status_says_every_item_lost() {
        let said = |lost: u64, state: BridgeState| {
            Shared::own_status(&Own {
                status: Some(status(state, "fine")),
                outbox_lost: lost,
                ..Own::default()
            })
        };
        assert_eq!(said(0, BridgeState::Ok).state, BridgeState::Ok);
        let one = said(1, BridgeState::Ok);
        assert_eq!(one.state, BridgeState::Degraded);
        assert_eq!(
            one.message.as_deref(),
            Some(
                "This bridge lost 1 item it had accepted, before sending them; its log names them"
            )
        );
        assert_eq!(
            said(5, BridgeState::Ok).message.as_deref(),
            Some(
                "This bridge lost 5 items it had accepted, before sending them; its log names them"
            )
        );
        let error = said(5, BridgeState::Error);
        assert_eq!(
            (error.state, error.message.as_deref()),
            (BridgeState::Error, Some("fine"))
        );
    }
}
