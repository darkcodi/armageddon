//! The daemon owns the calendar. A topic snapshot is the authority to show
//! a sheet. A get alone could be yesterday's, even on the current socket.
use super::*;
use armageddon_proto::{
    BridgeId, Timestamp,
    local_api::{Capability, Topic, WorkstreamId, briefings::*},
};
use gpui_component::{WindowExt as _, dialog::DialogId};
use std::{collections::HashSet, time::Duration};

#[cfg(test)]
mod tests;
mod view;

/// Survives closing and reopening the main window. No contents go into the
/// cache, and dismissing locally is different from recording seen.
#[derive(Default)]
struct Opened(HashSet<(BriefingKind, Timestamp)>);
impl gpui::Global for Opened {}

#[derive(Clone, PartialEq, Eq)]
struct Review {
    connection: u64,
    epoch: u64,
    due: DueBriefing,
    decide: bool,
}

fn review(cx: &App) -> Option<Review> {
    let store = Store::global(cx)?;
    let client = store.read(cx).client();
    if !client.can(Capability::Read) {
        return None;
    }
    let (epoch, due) = client.due_briefing()?;
    Some(Review {
        connection: client.connection()?,
        epoch,
        due,
        decide: client.can(Capability::Decide),
    })
}

#[derive(Default)]
pub(super) struct State {
    reading: Option<Review>,
    failed: Option<Review>,
    sheet: Option<Sheet>,
    serial: u64,
    postponed: bool,
    /// Each time a control asked to act, so a test can see one press act once.
    #[cfg(test)]
    acts: usize,
}

struct Sheet {
    review: Review,
    dialog: DialogId,
    primary: FocusHandle,
    page: view::Page,
    coverage: Option<u64>,
    expanded: bool,
    error: Option<&'static str>,
    opening_bridge: bool,
    sending: bool,
    attempted: bool,
}

fn registered(store: &Store, id: &BridgeId, at: Timestamp) -> bool {
    let mut matches = store.bridges().iter().filter(|b| b.id == *id);
    store.has_bridges_snapshot()
        && matches.next().is_some_and(|b| b.registered_at == at)
        && matches.next().is_none()
}

#[derive(Clone)]
enum Action {
    Escape,
    Finish,
    Expand,
    Decision(crate::workstreams::Decision),
    Stream(WorkstreamId),
    Bridge(BridgeId, Timestamp),
}

impl Shell {
    /// Called once on creation of a main window, including a Dock reopen.
    pub fn watch_briefings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        cx.observe_in(&store, w, |s, _, w, cx| s.consider_briefing(w, cx))
            .detach();
        cx.observe_window_activation(w, |s, w, cx| {
            if w.is_window_active() {
                s.briefing.failed = None;
            }
            s.consider_briefing(w, cx);
        })
        .detach();
        cx.on_release(|_, cx| {
            if let Some(store) = Store::global(cx) {
                store.update(cx, |s, cx| s.unwatch(&Topic::Briefings, cx));
            }
        })
        .detach();
        store.update(cx, |s, cx| s.watch(Topic::Briefings, cx));
    }

    fn interruptible(&self, w: &mut Window, cx: &mut App) -> bool {
        // The terminal and workstream forms have their own focus and edits.
        matches!(self.place, Place::Inbox | Place::Activity | Place::Pins)
            && !crate::first_run::active(cx)
            && !self
                .activity
                .as_ref()
                .is_some_and(|a| a.read(cx).menu_open())
            && !self.overlay_open
            && !self.triage
            && !self.palette_open()
            && !self.ask_open()
            && !self.focus_menu_open()
            && !w.has_active_dialog(cx)
            && self.inbox.read(cx).can_interrupt(cx)
            && Store::global(cx).is_some_and(|s| s.read(cx).answering.is_empty())
    }

    fn consider_briefing(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let current = review(cx);
        if self.briefing.reading != current {
            self.briefing.reading = None;
        }
        if let Some(sheet) = &self.briefing.sheet
            && Some(&sheet.review) != current.as_ref()
        {
            self.dismiss_briefing(w, cx);
        }
        let Some(r) = current else { return };
        if !w.is_window_active()
            || self.briefing.reading.is_some()
            || self.briefing.failed.as_ref() == Some(&r)
        {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let coverage = store.read(cx).client().seq(&Topic::Coverage);
        if let Some(sheet) = &self.briefing.sheet {
            // Coverage can catch up after opening. Coalesce changes made
            // during a read, and refresh the same sheet in place.
            if sheet.attempted
                || sheet.coverage == coverage
                || coverage.is_none()
                || r.due.kind != BriefingKind::Morning
            {
                return;
            }
        } else {
            if cx
                .try_global::<Opened>()
                .is_some_and(|o| o.0.contains(&(r.due.kind, r.due.at)))
            {
                return;
            }
            if !self.interruptible(w, cx) {
                // A dialog closing or an edit ending need not change a topic.
                if !self.briefing.postponed {
                    self.briefing.postponed = true;
                    cx.spawn_in(w, async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        this.update_in(cx, |s, w, cx| {
                            s.briefing.postponed = false;
                            s.consider_briefing(w, cx);
                        })
                        .ok();
                    })
                    .detach();
                }
                return;
            }
        }
        self.briefing.reading = Some(r.clone());
        let get = store.update(cx, |s, _| s.call(&GetBriefing { kind: r.due.kind }));
        cx.spawn_in(w, async move |this, cx| {
            let result = get.await;
            this.update_in(cx, |s, w, cx| {
                if s.briefing.reading.as_ref() != Some(&r) || review(cx).as_ref() != Some(&r) {
                    return;
                }
                s.briefing.reading = None;
                if !w.is_window_active() || (s.briefing.sheet.is_none() && !s.interruptible(w, cx))
                {
                    s.consider_briefing(w, cx);
                    return;
                }
                // A historical answer cannot consume this occurrence. Do not
                // loop on failure: wait for reactivation or a new snapshot.
                let Ok(page) = result else {
                    s.briefing.failed = Some(r);
                    if let Some(sheet) = s.briefing.sheet.as_mut() {
                        sheet.error = Some("Couldn’t refresh this briefing.");
                        w.refresh();
                    }
                    return;
                };
                if page.kind != r.due.kind || page.at != r.due.at {
                    s.briefing.failed = Some(r);
                    s.dismiss_briefing(w, cx);
                    return;
                }
                let page = view::Page::build(page, cx);
                if let Some(sheet) = s.briefing.sheet.as_mut() {
                    if sheet.attempted {
                        return;
                    }
                    sheet.page = page;
                    sheet.error = None;
                    sheet.opening_bridge = false;
                    sheet.coverage = coverage;
                    s.briefing.serial += 1;
                    w.refresh();
                } else {
                    cx.default_global::<Opened>()
                        .0
                        .insert((r.due.kind, r.due.at));
                    s.open_sheet(r, page, coverage, w, cx);
                }
                s.consider_briefing(w, cx);
            })
            .ok();
        })
        .detach();
    }

    fn dismiss_briefing(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(sheet) = self.briefing.sheet.take() {
            self.briefing.reading = None;
            self.briefing.serial += 1;
            w.close_dialog_by_id(sheet.dialog, cx);
        }
    }

    fn act(&mut self, serial: u64, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.briefing.acts += 1;
        }
        if self.briefing.serial != serial || !w.is_window_active() {
            return;
        }
        let Some(sheet) = self.briefing.sheet.as_mut() else {
            return;
        };
        if matches!(action, Action::Escape) {
            self.dismiss_briefing(w, cx);
            return;
        }
        if sheet.sending || sheet.opening_bridge || Some(&sheet.review) != review(cx).as_ref() {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        match action {
            Action::Escape => (),
            Action::Finish => {
                if !sheet.review.decide || sheet.attempted {
                    self.dismiss_briefing(w, cx);
                    return;
                }
                sheet.attempted = true;
                sheet.sending = true;
                self.briefing.reading = None;
                self.briefing.serial += 1;
                let serial = self.briefing.serial;
                w.refresh();
                let due = &sheet.review.due;
                let seen = store.update(cx, |s, _| {
                    s.call(&SeenBriefing {
                        kind: due.kind,
                        at: due.at,
                    })
                });
                cx.spawn_in(w, async move |this, cx| {
                    let result = seen.await;
                    this.update_in(cx, |s, w, cx| {
                        if serial != s.briefing.serial {
                            return;
                        }
                        if result.is_ok() {
                            s.dismiss_briefing(w, cx);
                        } else if let Some(sheet) = s.briefing.sheet.as_mut() {
                            sheet.sending = false;
                            sheet.error = Some("Couldn’t confirm this briefing was marked seen.");
                            w.refresh();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Action::Expand => {
                sheet.expanded = true;
                self.briefing.serial += 1;
                w.refresh();
            }
            Action::Decision(d) => {
                if !self.inbox.read(cx).can_open_decision(&d, cx) {
                    sheet.error = Some("This item is no longer available in the Inbox.");
                    w.refresh();
                    return;
                }
                self.dismiss_briefing(w, cx);
                self.go(Place::Inbox, w, cx);
                self.inbox.update(cx, |v, cx| v.open_decision(d.id(), cx));
            }
            Action::Stream(id) => {
                if !store.read(cx).client().has_snapshot(&Topic::Workstreams)
                    || !self.inbox.read(cx).can_leave_for_stream(cx)
                {
                    sheet.error = Some("This workstream isn’t available right now.");
                    w.refresh();
                    return;
                }
                self.dismiss_briefing(w, cx);
                self.visit(self.place_for(&id), Some(id), w, cx);
            }
            Action::Bridge(id, at) => {
                if !registered(store.read(cx), &id, at) {
                    sheet.error = Some("This bridge is no longer available.");
                    w.refresh();
                    return;
                }
                let source = sheet.review.clone();
                let owner = cx.weak_entity();
                let Some(opened) = crate::app::guarded_bridge_settings(
                    id.clone(),
                    move |cx| {
                        review(cx).as_ref() == Some(&source)
                            && registered(store.read(cx), &id, at)
                            && owner
                                .upgrade()
                                .is_some_and(|s| s.read(cx).briefing.serial == serial)
                    },
                    cx,
                ) else {
                    sheet.error = Some("Finish what’s open in Settings, then try again.");
                    w.refresh();
                    return;
                };
                sheet.opening_bridge = true;
                cx.spawn_in(w, async move |this, cx| {
                    let shown = opened.await;
                    this.update_in(cx, |s, w, cx| {
                        if s.briefing.serial != serial {
                            return;
                        }
                        if shown {
                            s.dismiss_briefing(w, cx);
                        } else if let Some(sheet) = s.briefing.sheet.as_mut() {
                            sheet.opening_bridge = false;
                            sheet.error = Some("Couldn’t open this bridge in Settings.");
                            w.refresh();
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }
}
