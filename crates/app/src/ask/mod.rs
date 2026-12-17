//! The persistent assistant shares the Agents transcript slot. Only a visible
//! panel owns the subscription. The draft and any receipt in flight outlive it.
use super::*;
use crate::{agents::words::visible, api::client::CallError};
use armageddon_proto::local_api::{
    Capability, SessionId, Topic,
    agents::{
        AgentSession, SessionState, StopAgent,
        assistant::*,
        transcript::{EntryWhat, GetTranscript},
    },
    proposals::{AgentRole, What},
    wire::ApiErrorCode,
};
use gpui::{FollowMode, ListAlignment, ListState};
use gpui_component::input::{InputEvent, InputState};
mod compose;
mod deferrals;
mod routes;
mod session;
#[cfg(test)]
mod tests;
mod view;
mod walkthrough;

#[derive(Clone, PartialEq, Eq)]
struct Chip {
    selection: AskSelection,
    label: String,
}

pub(super) struct Panel {
    local: deferrals::Local,
    open: bool,
    // A stable home for the keyboard while the composer or Retry disappears.
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    input: Entity<InputState>,
    chip: Option<Chip>,
    held: bool,
    // Replaced on every visit and every connection change.
    visit: u64,
    read: session::Read,
    list: ListState,
    pending: Option<Ask>,
    walk: Option<crate::inbox::card::Investigation>,
    follow_up: bool,
    sending: bool,
    stopped: bool,
    unsupported: Option<u64>,
    error: Option<&'static str>,
    evidence: Option<String>,
    route: u64,
}

impl Panel {
    fn new(w: &mut Window, cx: &mut Context<Shell>) -> Self {
        let input = cx.new(|cx| InputState::new(w, cx).placeholder("Ask anything"));
        cx.subscribe_in(&input, w, |s, _, event, w, cx| match event {
            InputEvent::PressEnter { .. }
                if s.ask.as_ref().is_some_and(|p| {
                    p.open
                        && !p.held
                        && p.pending.is_none()
                        && p.input.focus_handle(cx).is_focused(w)
                }) =>
            {
                s.ask_send(false, w, cx)
            }
            InputEvent::Change => {
                if let Some(p) = &mut s.ask {
                    p.walk = None;
                }
                cx.notify()
            }
            _ => {}
        })
        .detach();
        let list = ListState::new(0, ListAlignment::Top, px(220.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            local: deferrals::Local::default(),
            open: false,
            focus: cx.focus_handle(),
            previous: None,
            input,
            chip: None,
            held: false,
            visit: 0,
            read: Default::default(),
            list,
            pending: None,
            walk: None,
            follow_up: false,
            sending: false,
            stopped: false,
            unsupported: None,
            error: None,
            evidence: None,
            route: 0,
        }
    }
    fn release(&mut self, cx: &mut App) {
        self.local.leave();
        self.visit += 1;
        self.walk = None;
        if let Some(id) = self.read.session.take()
            && let Some(store) = Store::global(cx)
        {
            store.update(cx, |s, cx| s.unwatch(&Topic::Agent(id), cx));
        }
        self.read = Default::default();
        self.list.reset(0);
        self.evidence = None;
        self.stopped = false;
    }
}

impl Shell {
    pub(super) fn watch_ask(&self, w: &mut Window, cx: &mut Context<Self>) {
        self.watch_walkthrough(w, cx);
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |s, _, cx| s.sync_deferral(cx)).detach();
        }
        cx.observe(&self.inbox, |s, _, cx| {
            if s.ask_open() {
                cx.notify()
            }
        })
        .detach();
        cx.on_release(|s, cx| {
            if let Some(p) = &mut s.ask {
                p.release(cx)
            }
        })
        .detach();
    }
    pub(crate) fn ask_open(&self) -> bool {
        self.ask.as_ref().is_some_and(|p| p.open)
    }

    fn can_ask(&self, w: &mut Window, cx: &mut App) -> bool {
        w.is_window_active()
            && !self.palette_open()
            && !focus::modal(w, cx)
            && self.can_offer_workstream(cx)
    }
    pub(super) fn hide_ask(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.ask
            && p.open
        {
            p.open = false;
            p.release(cx);
            cx.notify();
        }
    }
    fn toggle_ask(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !w.is_window_active()
            || self.palette_open()
            || self.focus_menu_open()
            || focus::modal(w, cx)
        {
            return;
        }
        if self.ask_open() {
            // A docked panel can stay open while the person starts an edit
            // elsewhere. Closing from the toolbar must leave that focus alone.
            let restore = w.context_stack().iter().any(|c| c.contains("AskPanel"));
            let previous = self.ask.as_mut().and_then(|p| p.previous.take());
            self.hide_ask(cx);
            if restore {
                previous
                    .unwrap_or_else(|| self.first_focus(cx))
                    .focus(w, cx);
            }
            return;
        }
        if !self.can_offer_workstream(cx) || !keys::new_workstream_allowed(w) {
            return;
        }
        self.open_ask(w, cx);
    }

    fn open_ask(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let chip = self.ask_context(cx);
        let panel = self.ask.get_or_insert_with(|| Panel::new(w, cx));
        panel.previous = w.focused(cx);
        panel.open = true;
        if panel.pending.is_none() && panel.input.read(cx).value().is_empty() {
            panel.chip = chip;
        }
        if !panel.sending && panel.pending.is_none() {
            panel.input.focus_handle(cx).focus(w, cx)
        } else {
            panel.focus.focus(w, cx)
        }
        self.sync_ask(cx);
        if let Some(panel) = &mut self.ask {
            panel.read.origin = self.inbox.read(cx).walkthrough_target(cx);
        }
        self.sync_deferral(cx);
        cx.notify();
    }

    /// Search hands over editable text only. Keep an existing visit's choice
    /// of context, including a chip the person explicitly removed.
    pub(super) fn prefill_ask(
        &mut self,
        text: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !w.is_window_active() || !self.can_offer_workstream(cx) {
            return Err("Finish the current edit before opening Ask.");
        }
        if let Some(p) = &self.ask {
            if p.local.blocks_turn() {
                return Err("Finish reviewing the suggestions in Ask first.");
            }
            if p.sending || p.pending.is_some() {
                return Err("Check the previous question in Ask first.");
            }
            if p.evidence.is_some() {
                return Err("Go back to the conversation in Ask first.");
            }
            if !p.input.read(cx).value().is_empty() {
                return Err("Finish or clear the draft in Ask first.");
            }
        }
        self.close_palette(w, cx);
        if !self.ask_open() {
            self.open_ask(w, cx);
        }
        if let Some(p) = &mut self.ask {
            p.route += 1;
            p.held = true;
            p.input.update(cx, |i, cx| i.set_value(text, w, cx));
            p.input.focus_handle(cx).focus(w, cx);
        }
        Ok(())
    }

    pub(super) fn ask_key(
        &mut self,
        e: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let k = &e.keystroke;
        if e.prefer_character_input || w.context_stack().iter().any(|c| c.contains("LivePanel")) {
            return;
        }
        if k.key == "." && k.modifiers == gpui::Modifiers::secondary_key(cx) {
            if !e.is_held {
                self.toggle_ask(w, cx)
            }
            cx.stop_propagation();
        } else if self.ask_open() && w.context_stack().iter().any(|c| c.contains("AskPanel")) {
            // The shell's Search binding excludes text editors. Ask can hand
            // focus back and forth with Search without giving up the draft.
            if k.key == "k"
                && k.modifiers == gpui::Modifiers::secondary_key(cx)
                && self
                    .ask
                    .as_ref()
                    .is_some_and(|p| p.input.focus_handle(cx).is_focused(w))
            {
                cx.stop_propagation();
                w.prevent_default();
                if !e.is_held && w.is_window_active() {
                    self.show_palette(&ShowPalette, w, cx);
                }
                return;
            }
            if let Some(p) = &mut self.ask {
                p.held = e.is_held;
            }
            if k.key == "escape" && !e.is_held && !self.palette_open() && !self.focus_menu_open() {
                if self.cancel_deferral(w, cx) {
                    cx.stop_propagation();
                    return;
                }
                if let Some(p) = &mut self.ask
                    && p.evidence.take().is_some()
                {
                    cx.notify()
                } else {
                    self.toggle_ask(w, cx)
                }
                cx.stop_propagation();
            }
            if e.is_held
                && matches!(k.key.as_str(), "enter" | "space")
                && !w
                    .context_stack()
                    .iter()
                    .any(|c| c.contains("Input") && k.key == "space")
            {
                cx.stop_propagation()
            }
        }
    }
    fn ask_context(&self, cx: &App) -> Option<Chip> {
        match self.place {
            Place::Inbox => {
                let i = self.inbox.read(cx);
                let card = i.card()?.read(cx);
                let proposal = card.proposal();
                let b = &proposal.brief;
                let What::Action(a) = &b.what else {
                    return None;
                };
                if a.revision == 0
                    || card.editing()
                    || i.selected()? != &b.id
                    || !i.can_open_decision(
                        &crate::workstreams::Decision::Proposal(Box::new(b.clone())),
                        cx,
                    )
                {
                    return None;
                }
                Some(Chip {
                    selection: AskSelection::Proposal {
                        id: b.id.clone(),
                        revision: a.revision,
                    },
                    label: visible(&crate::inbox::title::title(proposal, None)).replace('\n', " "),
                })
            }
            Place::Workstream(_) | Place::Workstreams => {
                let head = self.streams.as_ref()?.read(cx).current_head(cx)?;
                Some(Chip {
                    selection: AskSelection::Workstream {
                        id: head.id.clone(),
                    },
                    label: visible(&head.title).replace('\n', " "),
                })
            }
            _ => None,
        }
    }
}
