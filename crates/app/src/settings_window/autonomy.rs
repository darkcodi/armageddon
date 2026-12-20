//! Settings → Autonomy. A choice belongs to one socket, one bracketed read
//! and one editor. A confirmation is consumed before any asynchronous work.
mod model;
#[cfg(test)]
mod tests;
mod view;

use crate::api::{client::CallError, store::Store};
use armageddon_proto::local_api::{
    ApiErrorCode, Bridge, Capability, autonomy::*, bridges::ListBridges,
};
use gpui::{App, Context, Entity, ScrollHandle, Window, prelude::*};
use gpui_component::{
    WindowExt as _,
    input::{InputEvent, InputState},
};
use model::{RequestTarget, Snapshot, Target, same_bridges};

/// First run uses the same registration comparison and unambiguous rule
/// names as Settings. It has no editor or write path.
pub(crate) fn same_setup_bridges(left: &[Bridge], right: &[Bridge]) -> bool {
    same_bridges(left, right)
}

pub(crate) fn setup_rows(rules: &Autonomy, bridges: &[Bridge]) -> Vec<(String, String, String)> {
    let snapshot = Snapshot {
        rules: rules.clone(),
        bridges: bridges.to_vec(),
    };
    rules
        .kinds
        .iter()
        .map(|r| {
            let names = snapshot.names(&Target::base(r));
            (names.title, names.subtitle, model::level_name(r.level))
        })
        .collect()
}

#[derive(Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Idle,
    Read,
    Check,
    Write,
}

enum Editor {
    Action(Target, Level),
    Request(RequestTarget, RequestLevel),
}

#[derive(Default)]
pub(super) struct Page {
    active: bool,
    connection: Option<u64>,
    decide: bool,
    // A daemon that lacks apply stays read-only for this connection.
    unsupported: Option<u64>,
    observed: Vec<Bridge>,
    snapshot: Option<Snapshot>,
    epoch: u64,
    pending: Pending,
    editor: Option<Editor>,
    input: Option<Entity<InputState>>,
    confirming: bool,
    error: Option<&'static str>,
    scroll: ScrollHandle,
    reveal: std::rc::Rc<std::cell::RefCell<Option<gpui::FocusHandle>>>,
    focus: std::cell::RefCell<std::collections::HashMap<String, gpui::FocusHandle>>,
}

const CHANGED: &str = "Autonomy or a bridge changed. Reload and review the current settings.";
const UNKNOWN: &str = "Couldn’t confirm the change. Reload to check what’s in effect.";
const LEGACY: &str = "Read only. Update the daemon to change Autonomy.";

fn connection(store: &Store) -> Option<u64> {
    if store.can(Capability::Read) && store.has_bridges_snapshot() {
        store.client().connection()
    } else {
        None
    }
}

impl Page {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = Self::default();
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, window, |this, s, window, cx| {
                if this.active && !this.matches(s.read(cx)) {
                    this.refresh(window, cx);
                }
            })
            .detach();
        }
        page.open(window, cx);
        page
    }

    fn matches(&self, s: &Store) -> bool {
        self.connection == connection(s)
            && self.decide == s.can(Capability::Decide)
            && same_bridges(&self.observed, s.bridges())
    }

    fn live(&self, cx: &App) -> bool {
        self.active
            && self.connection.is_some()
            && Store::global(cx).is_some_and(|s| self.matches(s.read(cx)))
    }

    fn editable(&self, cx: &App) -> bool {
        self.live(cx)
            && self.decide
            && self.unsupported != self.connection
            && self.pending == Pending::Idle
            && self.error.is_none()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.rules.revision.is_some())
    }

    pub(super) fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active = false;
        self.reset(window, cx);
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active = true;
        self.refresh(window, cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.epoch = self.epoch.wrapping_add(1);
        self.editor = None;
        self.input = None;
        if std::mem::take(&mut self.confirming) && window.has_active_dialog(cx) {
            window.close_dialog(cx);
        }
        self.snapshot = None;
        if self.pending != Pending::Write {
            self.pending = Pending::Idle;
        }
        cx.notify();
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(window, cx);
        let Some(s) = Store::global(cx) else { return };
        let store = s.read(cx);
        self.connection = connection(store);
        self.decide = store.can(Capability::Decide);
        self.observed = store.bridges().to_vec();
        if self.pending == Pending::Write || self.connection.is_none() {
            return;
        }
        // An uncertain outcome remains visible on reconnect until explicit Reload.
        if self.error != Some(UNKNOWN) {
            self.error = None;
        }
        self.read(None, window, cx);
    }

    // Read the labels between two equal rule snapshots, both when opening and
    // before dispatch. The store's conditional write closes the final race.
    fn read(&mut self, apply: Option<ApplyAutonomy>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        self.pending = if apply.is_some() {
            Pending::Check
        } else {
            Pending::Read
        };
        let epoch = self.epoch;
        let first = store.update(cx, |s, _| s.call(&GetAutonomy {}));
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let first = first.await.map_err(|_| "Couldn’t read Autonomy.")?;
                let list = this
                    .update_in(cx, |p, _, cx| {
                        (p.epoch == epoch && p.live(cx))
                            .then(|| store.update(cx, |s, _| s.call(&ListBridges {})))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?;
                let list = list.await.map_err(|_| "Couldn’t read the bridges.")?;
                let last = this
                    .update_in(cx, |p, _, cx| {
                        (p.epoch == epoch && p.live(cx))
                            .then(|| store.update(cx, |s, _| s.call(&GetAutonomy {})))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?;
                if first != last.await.map_err(|_| "Couldn’t check Autonomy.")? {
                    return Err(CHANGED);
                }
                Ok(Snapshot {
                    rules: first,
                    bridges: list.bridges,
                })
            }
            .await;
            this.update_in(cx, |p, window, cx| {
                if p.epoch != epoch {
                    return;
                }
                p.pending = Pending::Idle;
                match result {
                    Ok(fresh) if p.live(cx) && same_bridges(&fresh.bridges, &p.observed) => {
                        if let Some(call) = apply {
                            if p.editable(cx)
                                && p.snapshot
                                    .as_ref()
                                    .is_some_and(|old| old.rules == fresh.rules)
                                && call.check_against(&fresh.rules).is_ok()
                            {
                                p.write(call, window, cx);
                            } else {
                                p.error = Some(CHANGED);
                            }
                        } else {
                            if fresh.rules.revision.is_none() {
                                p.unsupported = p.connection;
                            }
                            p.snapshot = Some(fresh);
                        }
                    }
                    Ok(_) => p.error = Some(CHANGED),
                    Err(e) => p.error = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn write(&mut self, call: ApplyAutonomy, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let connection = self.connection;
        let epoch = self.epoch;
        self.pending = Pending::Write;
        let answer = store.update(cx, |s, _| s.call(&call));
        cx.spawn_in(window, async move |this, cx| {
            let result = answer.await;
            this.update_in(cx, |p, window, cx| {
                p.pending = Pending::Idle;
                if matches!(&result, Err(CallError::Api(e)) if e.code == ApiErrorCode::UnknownMethod) {
                    p.unsupported = connection;
                }
                if p.epoch != epoch || !p.live(cx) {
                    p.error = Some(UNKNOWN);
                    if p.active {
                        p.refresh(window, cx);
                    }
                } else {
                    match result {
                        Ok(reply)
                            if reply.revision != call.revision
                                && model::applied(&reply, &call.change) =>
                        {
                            p.refresh(window, cx);
                        }
                        Err(CallError::Api(e)) if e.code == ApiErrorCode::UnknownMethod => {
                            p.error = Some(LEGACY)
                        }
                        Err(CallError::Api(e)) if e.code == ApiErrorCode::Conflict => {
                            p.error = Some(CHANGED)
                        }
                        Err(CallError::Api(e))
                            if matches!(
                                e.code,
                                ApiErrorCode::InvalidParams
                                    | ApiErrorCode::Forbidden
                                    | ApiErrorCode::NotFound
                            ) =>
                        {
                            p.error =
                                Some("Change refused. Reload and review the current settings.");
                        }
                        _ => p.error = Some(UNKNOWN),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn edit(&mut self, t: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &self.snapshot else { return };
        if !s.declared(&t) {
            return;
        }
        let level = s.level(&t).unwrap_or(Level::Ask);
        // The old timer is visible only if the person chooses Countdown.
        let seconds = match (level, s.previous(&t)) {
            (Level::Countdown { seconds }, _) | (_, Some(Level::Countdown { seconds })) => seconds,
            _ => 30,
        };
        let input = cx.new(|cx| {
            let mut i = InputState::new(window, cx);
            i.set_value(seconds.to_string(), window, cx);
            i
        });
        cx.subscribe(&input, |_, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify()
            }
        })
        .detach();
        self.input = Some(input);
        self.editor = Some(Editor::Action(t, level));
    }

    fn edit_request(&mut self, t: RequestTarget) {
        let Some(s) = &self.snapshot else { return };
        if !s.request_declared(&t) {
            return;
        }
        let level = s.request_level(&t).unwrap_or(RequestLevel::Auto);
        self.input = None;
        self.editor = Some(Editor::Request(t, level));
    }

    fn submit(&mut self, change: AutonomyChange, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable(cx) {
            return;
        }
        let Some(s) = &self.snapshot else { return };
        let Some(revision) = s.rules.revision.clone() else {
            return;
        };
        let call = ApplyAutonomy { revision, change };
        if call.check_against(&s.rules).is_err() {
            return;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.editor = None;
        self.input = None;
        self.scroll.set_offset(Default::default());
        self.read(Some(call), window, cx);
    }
}
