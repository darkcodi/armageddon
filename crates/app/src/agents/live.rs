//! The authenticated app connection owns live handovers. Navigating the
//! window can drop a Session, but must never drop the PID reply or the reap.
use super::session::Session;
use crate::api::{client::CallError, store::Store};
use armageddon_proto::local_api::{
    ApiErrorCode, Capability, LiveId, SessionId, Topic,
    agents::{
        AgentList, GetAgent, MAX_CURRENT, SessionBrief, SessionState,
        live::{HandBack, LiveHandover, LiveStarted, OpenLive},
    },
};
use armageddon_term::{Appearance, Palette, Style, Terminal};
use gpui::{App, AppContext as _, Context, Entity, Focusable as _, Global, Window, WindowId, px};
use gpui_component::ActiveTheme as _;
use std::collections::{HashMap, HashSet};

struct Owner(Entity<Live>);
impl Global for Owner {}

pub(crate) fn install(cx: &mut App) {
    let Some(store) = Store::global(cx) else {
        return;
    };
    store.update(cx, |s, cx| s.watch(Topic::Agents, cx));
    let owner = cx.new(|cx| {
        cx.observe(&store, |this: &mut Live, _, cx| this.sync(cx))
            .detach();
        cx.on_app_quit(|this, cx| {
            this.quitting = true;
            this.close(cx);
            async {}
        })
        .detach();
        Live::default()
    });
    let weak = owner.downgrade();
    cx.on_window_closed(move |cx, id| {
        let _ = weak.update(cx, |this, cx| {
            if this.child.as_ref().is_some_and(|c| c.window == id) {
                this.close(cx);
            }
        });
    })
    .detach();
    owner.update(cx, |this, cx| this.sync(cx));
    cx.set_global(Owner(owner));
}

pub(super) fn owner(cx: &App) -> Option<Entity<Live>> {
    cx.try_global::<Owner>().map(|o| o.0.clone())
}

pub(super) fn blocked(id: &SessionId, cx: &App) -> bool {
    owner(cx).is_some_and(|o| o.read(cx).busy(id))
}

fn socket(cx: &App) -> Option<u64> {
    let store = Store::global(cx)?;
    let s = store.read(cx);
    s.can(Capability::Decide)
        .then(|| s.client().connection())
        .flatten()
}

pub(super) fn style(cx: &App) -> Style {
    Style {
        family: crate::assets::MONO.into(),
        emoji: cfg!(target_os = "linux").then(|| crate::emoji::FAMILY.into()),
        size: px(12.),
        line: px(20.),
        palette: Palette::new(if cx.theme().mode.is_dark() {
            Appearance::Dark
        } else {
            Appearance::Light
        }),
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub session: SessionId,
    pub live: LiveId,
}

impl Key {
    fn in_session(&self, cx: &App) -> Option<bool> {
        if !super::ready(&self.session, Capability::Decide, cx) {
            return None;
        }
        let page = super::session::get(&self.session, cx)?;
        Some(matches!(&page.head.state, SessionState::Live { live, .. } if *live == self.live))
    }

    fn in_list(&self, list: &AgentList) -> Option<bool> {
        let row = list
            .current
            .iter()
            .chain(&list.earlier)
            .find(|r| r.id == self.session)?;
        Some(matches!(&row.state, SessionState::Live { live, .. } if *live == self.live))
    }
}

/// A truncated first snapshot cannot identify every terminal inherited
/// by this socket. The count says nothing about which sessions they are.
/// Only the daemon can confirm ownership; another app's live is refused.
#[derive(Default)]
struct Omitted {
    initial: HashSet<SessionId>,
    attempted: HashSet<Key>,
}

// Keep the visible heads and room for a page of absences. A long-lived
// connection can see arbitrarily many foreign handovers.
const RECENT: usize = 2 * (MAX_CURRENT + 1);

struct Return {
    failed: bool,
    // A stale Working row can still be visible when an early exit hands
    // back. Only a transition *from this live ID* proves it has ended.
    listed: bool,
    in_session: bool,
}

#[derive(PartialEq)]
enum Process {
    Running,
    Closing,
    Reaped,
    WaitFailed,
}

struct Child {
    key: Key,
    window: WindowId,
    terminal: Entity<Terminal>,
    /// Only a new authenticated connection with the same live ID can adopt it.
    connection: u64,
    registering: bool,
    recovered: bool,
    process: Process,
    superseded: bool,
}

#[derive(Default)]
pub(super) struct Live {
    opening: Option<(SessionId, u64)>,
    child: Option<Child>,
    /// The connection whose first list we have seen.
    scanned: Option<u64>,
    omitted: Option<Omitted>,
    checking: Option<u64>,
    returns: HashMap<Key, Return>,
    issue: Option<(SessionId, &'static str)>,
    quitting: bool,
}

pub(super) struct Panel {
    pub key: Key,
    pub terminal: Option<Entity<Terminal>>,
    pub note: Option<&'static str>,
    pub closing: bool,
}

impl Live {
    pub fn opening(&self, id: &SessionId) -> bool {
        self.opening.as_ref().is_some_and(|(s, _)| s == id)
    }

    fn busy(&self, id: &SessionId) -> bool {
        self.opening(id)
            || self.child.as_ref().is_some_and(|c| &c.key.session == id)
            || self.returns.keys().any(|k| &k.session == id)
    }

    pub fn can_open(&self, id: &SessionId, cx: &App) -> bool {
        !self.quitting
            && self.opening.is_none()
            && self.child.is_none()
            && !self.busy(id)
            && !super::automatic_review(id, cx)
            && socket(cx).is_some()
            && self.scanned == socket(cx)
    }

    pub fn issue(&self, id: &SessionId) -> Option<&'static str> {
        if self.retry(id).is_some() {
            return Some("Couldn’t hand back the session. Try again.");
        }
        self.issue
            .as_ref()
            .filter(|(s, _)| s == id)
            .map(|(_, text)| *text)
    }

    pub fn retry(&self, id: &SessionId) -> Option<Key> {
        self.returns
            .iter()
            .find(|(k, r)| &k.session == id && r.failed)
            .map(|(k, _)| k.clone())
    }

    pub fn panel(&self, id: &SessionId, cx: &App) -> Option<Panel> {
        let c = self.child.as_ref().filter(|c| &c.key.session == id)?;
        let online = Some(c.connection) == socket(cx);
        let closing = c.process != Process::Running;
        let note = if c.process == Process::WaitFailed {
            Some("Couldn’t confirm the terminal exited. The agent is still paused.")
        } else if c.process == Process::Closing {
            Some("Waiting for the terminal to close…")
        } else if !online && self.scanned.is_some() && self.checking.is_none() {
            Some("Couldn’t confirm the live session. Hand back to close the terminal.")
        } else if !online {
            Some("Waiting for Armageddon to reconnect…")
        } else if c.process == Process::Reaped {
            Some("Waiting for Armageddon to confirm the terminal…")
        } else if c.recovered {
            Some("Agent tools may be unavailable until you hand back.")
        } else {
            None
        };
        Some(Panel {
            key: c.key.clone(),
            terminal: (online && !closing).then(|| c.terminal.clone()),
            note,
            closing,
        })
    }

    pub fn open(
        &mut self,
        id: SessionId,
        view: gpui::WeakEntity<Session>,
        w: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open(&id, cx) {
            return;
        }
        let (Some(store), Some(connection)) = (Store::global(cx), socket(cx)) else {
            return;
        };
        self.opening = Some((id.clone(), connection));
        self.issue = None;
        cx.notify();
        let call = store.update(cx, |s, _| {
            s.call(&OpenLive {
                session: id.clone(),
            })
        });
        let window = w.window_handle();
        cx.spawn(async move |this, cx| {
            let reply = call.await;
            // Keep the offer only until this update. A closed window or an
            // obsolete view releases it without ever starting the program.
            let complete = |state: &mut Live, w: Option<&mut Window>, cx: &mut Context<Live>| {
                if state.opening.as_ref() != Some(&(id.clone(), connection))
                    || socket(cx) != Some(connection)
                {
                    return;
                }
                state.opening = None;
                cx.notify();
                if super::automatic_review(&id, cx) {
                    return;
                }
                match &reply {
                    Ok(offer) => {
                        let key = Key {
                            session: id.clone(),
                            live: offer.live.clone(),
                        };
                        if let Some(w) = w
                            && view.upgrade().is_some()
                            && super::ready(&id, Capability::Decide, cx)
                            && super::session::get(&id, cx).is_some_and(|s|
                                !matches!(&s.head.state, SessionState::Live {live,..} if live != &key.live)
                            )
                            && !state.quitting
                        {
                            state.launch(key, connection, offer, w, cx);
                        } else {
                            state.give_back(key, cx);
                        }
                    }
                    Err(e) => {
                        let why = match e {
                            CallError::Api(e) if e.code == ApiErrorCode::Conflict => {
                                "This session can’t be opened live right now."
                            }
                            _ => "Couldn’t open the live terminal. Try again.",
                        };
                        state.issue = Some((id.clone(), why));
                    }
                }
            };
            if window
                .update(cx, |_, w, cx| {
                    this.update(cx, |s, cx| complete(s, Some(w), cx))
                })
                .is_err()
            {
                let _ = this.update(cx, |s, cx| complete(s, None, cx));
            }
        })
        .detach();
    }

    fn launch(
        &mut self,
        key: Key,
        connection: u64,
        offer: &LiveHandover,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let spawned = offer
            .check()
            .ok()
            .and_then(|()| Terminal::spawn_live(offer, style(cx), w, cx).ok());
        let Some((terminal, process)) = spawned else {
            self.issue = Some((
                key.session.clone(),
                "Couldn’t start the terminal. Check the agent installation.",
            ));
            self.give_back(key, cx);
            return;
        };
        // Enqueue now, before yielding even if the child exited during exec.
        let report = store.update(cx, |s, _| {
            s.call(&LiveStarted {
                session: key.session.clone(),
                live: key.live.clone(),
                pid: process.pid(),
            })
        });
        w.focus(&terminal.focus_handle(cx), cx);
        self.child = Some(Child {
            key: key.clone(),
            window: w.window_handle().window_id(),
            terminal,
            connection,
            registering: true,
            recovered: false,
            process: Process::Running,
            superseded: false,
        });
        let reported = key.clone();
        cx.spawn(async move |this, cx| {
            let ok = report.await.is_ok();
            let _ = this.update(cx, |s, cx| {
                let Some(c) = s.child.as_mut().filter(|c| c.key == reported) else {
                    return;
                };
                c.registering = false;
                if !ok || socket(cx) != Some(connection) {
                    s.issue = Some((
                        reported.session,
                        "Couldn’t register the terminal with Armageddon.",
                    ));
                    s.close(cx);
                }
                s.finish(cx);
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = process.wait().await;
            let _ = this.update(cx, |s, cx| {
                let Some(c) = s.child.as_mut().filter(|c| c.key == key) else {
                    return;
                };
                match result {
                    Ok(code) => {
                        if c.process == Process::Running && code != Some(0) {
                            s.issue = Some((key.session, "The terminal closed unexpectedly."));
                        }
                        c.process = Process::Reaped;
                    }
                    Err(_) => {
                        if c.process == Process::Running {
                            c.terminal.update(cx, |t, cx| t.close(cx));
                        }
                        c.process = Process::WaitFailed;
                    }
                }
                s.finish(cx);
            });
        })
        .detach();
    }

    pub fn hand_back(&mut self, key: &Key, cx: &mut Context<Self>) {
        if super::automatic_review(&key.session, cx) {
            return;
        }
        if self.child.as_ref().is_some_and(|c| &c.key == key) {
            self.close(cx);
        } else if self.returns.get(key).is_some_and(|r| r.failed) && socket(cx).is_some() {
            self.returns.remove(key);
            self.issue = None;
            self.give_back(key.clone(), cx);
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.child.as_mut()
            && c.process == Process::Running
        {
            c.process = Process::Closing;
            c.terminal.update(cx, |t, cx| t.close(cx));
            cx.notify();
        }
    }

    // A short-lived child can be reaped before agents.live_started
    // replies. Hand back only after both, never on TerminalEvent::Exited.
    fn finish(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if let Some(c) = &self.child
            && c.process == Process::Reaped
            && !c.registering
            && (Some(c.connection) == socket(cx)
                || (self.scanned.is_some()
                    && self.scanned == socket(cx)
                    && self.checking.is_none()))
        {
            let key = (!c.superseded).then(|| c.key.clone());
            self.child = None;
            if let Some(key) = key {
                self.give_back(key, cx);
            }
        }
    }

    fn give_back(&mut self, key: Key, cx: &mut Context<Self>) {
        let (Some(store), Some(connection)) = (Store::global(cx), socket(cx)) else {
            return;
        };
        if self.quitting
            || self.returns.contains_key(&key)
            || super::automatic_review(&key.session, cx)
        {
            return;
        }
        // A local hand-back can succeed before this live ID has even
        // appeared on either topic. Never recover it from a late push.
        if let Some(o) = &mut self.omitted {
            o.attempted.insert(key.clone());
        }
        let listed = store
            .read(cx)
            .client()
            .sessions
            .list
            .as_ref()
            .is_some_and(|list| key.in_list(list) == Some(true));
        self.returns.insert(
            key.clone(),
            Return {
                failed: false,
                listed,
                in_session: key.in_session(cx) == Some(true),
            },
        );
        cx.notify();
        let call = store.update(cx, |s, _| {
            s.call(&HandBack {
                session: key.session.clone(),
                live: key.live.clone(),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |s, cx| {
                if socket(cx) != Some(connection) {
                    return;
                }
                let Some(attempt) = s.returns.get_mut(&key) else {
                    return;
                };
                let ok = result.is_ok_and(|head| {
                    head.id == key.session && !matches!(head.state, SessionState::Live { .. })
                });
                if ok {
                    s.returns.remove(&key);
                } else {
                    attempt.failed = true;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn recoveries(
        &mut self,
        first: bool,
        list: &AgentList,
        detail: Option<&SessionBrief>,
    ) -> Vec<Key> {
        if first {
            // A later handover of a session already visible at startup
            // belongs to its opener, never to this recovery scan.
            self.omitted = (list.current_more > 0).then(|| Omitted {
                initial: list
                    .current
                    .iter()
                    .chain(&list.earlier)
                    .map(|r| r.id.clone())
                    .chain(self.child.as_ref().map(|c| c.key.session.clone()))
                    .collect(),
                attempted: HashSet::new(),
            });
        } else if self.omitted.is_none() {
            return Vec::new();
        }

        let mut missing = Vec::new();
        let mut consider = |row: &SessionBrief, initial: bool| {
            if row.automatic_review {
                return;
            }
            let SessionState::Live { live, .. } = &row.state else {
                return;
            };
            let key = Key {
                session: row.id.clone(),
                live: live.clone(),
            };
            if !initial
                && self
                    .omitted
                    .as_ref()
                    .is_none_or(|o| o.initial.contains(&row.id) || o.attempted.contains(&key))
            {
                return;
            }
            if !self.opening(&row.id) && self.child.as_ref().is_none_or(|c| c.key.session != row.id)
            {
                missing.push(key);
            }
        };
        for row in &list.current {
            consider(row, first);
        }
        if let Some(row) = detail {
            consider(row, false);
        }
        if list.current_more == 0 {
            self.omitted = None;
        }
        missing
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        let connection = socket(cx);
        if self.scanned != connection {
            self.returns.clear();
            self.omitted = None;
            self.checking = None;
            if let Some((id, _)) = self.opening.take_if(|(_, n)| Some(*n) != connection) {
                self.issue = Some((id, "The connection closed before the terminal opened."));
            }
            if self
                .child
                .as_ref()
                .is_some_and(|c| c.registering && Some(c.connection) != connection)
            {
                self.close(cx);
            }
            self.scanned = None;
            cx.notify();
        }
        let (Some(connection), Some(store)) = (connection, Store::global(cx)) else {
            return;
        };
        let client = store.read(cx).client();
        if !client.has_snapshot(&Topic::Agents) {
            return;
        }
        let Some(list) = &client.sessions.list else {
            return;
        };

        let first = self.scanned != Some(connection);
        let held = self.child.as_ref().map(|c| c.key.clone());
        // A session subscription can expose a head missing from the
        // bounded list. Ignore cached detail and initial agents.get.
        let detail = client
            .sessions
            .open
            .as_ref()
            .filter(|s| client.has_snapshot(&Topic::Agent(s.head.id.clone())))
            .map(|s| &s.head);
        let missing = self.recoveries(first, list, detail);
        let visible =
            |key: &Key| key.in_list(list) == Some(true) || key.in_session(cx) == Some(true);
        if let Some(o) = &mut self.omitted
            && o.attempted.len() > RECENT
        {
            o.attempted.retain(&visible);
        }
        let matched = held.as_ref().and_then(|key| key.in_list(list));
        let before = self.returns.len();
        self.returns.retain(|key, attempt| {
            if before > RECENT && attempt.failed && !visible(key) {
                return false;
            }
            match key.in_list(list) {
                Some(true) => attempt.listed = true,
                Some(false) if attempt.listed => return false,
                _ => {}
            }
            match key.in_session(cx) {
                Some(true) => attempt.in_session = true,
                Some(false) if attempt.in_session => return false,
                _ => {}
            }
            true
        });
        for key in missing {
            self.give_back(key, cx);
        }
        if !first {
            // If a fresh push resolves an ambiguous adoption first, the
            // outstanding lookup must not undo that resolution.
            if let Some(c) = &self.child
                && c.connection != connection
                && let Some(keep) = matched
            {
                self.reconcile(connection, keep, cx);
            } else if before != self.returns.len() {
                cx.notify();
            }
            return;
        }
        self.scanned = Some(connection);
        cx.notify();
        let Some(key) = held else { return };
        if let Some(keep) = matched {
            self.reconcile(connection, keep, cx);
            return;
        }
        // The current list can be bounded by count *or bytes*. Absence
        // never means that the local child should be stopped.
        self.checking = Some(connection);
        let read = store.update(cx, |s, _| {
            s.call(&GetAgent {
                session: key.session.clone(),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |s, cx| {
                if s.checking != Some(connection) || socket(cx) != Some(connection)
                    || s.child.as_ref().is_none_or(|c| c.key != key || c.connection == connection) {
                    return;
                }
                match result {
                    Ok(page) if page.head.id == key.session => {
                        let keep = matches!(&page.head.state, SessionState::Live { live, .. } if *live == key.live);
                        s.reconcile(connection, keep, cx);
                    }
                    Err(CallError::Api(e)) if e.code == ApiErrorCode::NotFound => s.reconcile(connection, false, cx),
                    _ => {
                        // No proof either way. Keep the child and allow
                        // manual close, never launch a replacement.
                        s.checking = None;
                        s.finish(cx);
                    }
                }
            });
        }).detach();
    }

    fn reconcile(&mut self, connection: u64, keep: bool, cx: &mut Context<Self>) {
        self.checking = None;
        let Some(c) = &mut self.child else { return };
        c.connection = connection;
        c.recovered = true;
        if !keep {
            // Authoritative mismatch. Close only our own child and never
            // hand the old live id to a different owner.
            c.superseded = true;
            self.close(cx);
        }
        self.finish(cx);
    }
}

#[cfg(test)]
impl Live {
    pub(super) fn returning(&self) -> usize {
        self.returns.len()
    }

    pub(super) fn registered(&self) -> bool {
        self.child
            .as_ref()
            .is_some_and(|c| !c.registering && c.process == Process::Running)
    }
}
