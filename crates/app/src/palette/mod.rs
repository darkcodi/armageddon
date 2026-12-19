//! A palette visit belongs to the current Shell. Opening it leaves the
//! existing view and its fields mounted. Only a verified press can leave it.
mod query;
mod results;
mod routes;
mod rows;

use super::*;
use crate::{
    agents::words::visible,
    clock::Clock,
    inbox::{
        list,
        triage_audit::{AuditEvent, EventTriageInspector},
        words,
    },
};
use armageddon_proto::{
    BridgeId,
    local_api::{
        Bridge, Capability, Cursor, ProposalBrief,
        search::{RefHit, SearchHits, SearchQuery, Section},
        workstreams::WorkstreamHead,
    },
};
use gpui::{MouseButton, Task};
use gpui_component::input::{Input, InputEvent, InputState};
use query::{Filters, Source};
use rows::{Item, Target};

// Neither a previous visit nor a replaced page owns a current press.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp(gpui::EntityId, u64);

impl Palette {
    fn stamp(&self) -> Stamp {
        Stamp(self.input.entity_id(), self.generation)
    }
}

pub(super) struct Palette {
    input: Entity<InputState>,
    previous: Option<FocusHandle>,
    source: Source,
    filters: Filters,
    text: String,
    items: Vec<Item>,
    selected: Option<usize>,
    control: Option<Control>,
    detail: Option<usize>,
    triage_inspector: Option<Entity<EventTriageInspector>>,
    _triage_sub: Option<Subscription>,
    message: Option<&'static str>,
    ask_problem: Option<&'static str>,
    task: Option<Task<()>>,
    next: Option<Cursor>,
    scroll: ScrollHandle,
    held: bool,
    generation: u64,
    _events: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Section,
    Bridge,
    Date,
    Results,
    Ask,
    Source,
}

impl Shell {
    pub(crate) fn palette_open(&self) -> bool {
        self.palette.is_some()
    }

    #[cfg(test)]
    pub(crate) fn search_focused(&self, w: &Window) -> bool {
        self.search.is_focused(w)
    }

    #[cfg(test)]
    pub(crate) fn palette_labels(&self) -> Vec<String> {
        self.palette
            .iter()
            .flat_map(|p| p.items.iter().map(|i| i.title.clone()))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn palette_event_index(&self) -> Option<usize> {
        self.palette
            .as_ref()?
            .items
            .iter()
            .position(|i| i.event.is_some())
    }

    pub(super) fn watch_palette(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        cx.observe_window_activation(w, |s, w, cx| {
            if !w.is_window_active() {
                s.close_palette(w, cx);
            }
        })
        .detach();
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, w, |s, _, w, cx| {
                if let Some(p) = &s.palette {
                    if focus::modal(w, cx) || !p.input.focus_handle(cx).is_focused(w) {
                        s.close_palette(w, cx);
                    } else if p.source != Source::current(s, cx) {
                        s.refresh_search(false, cx);
                    }
                }
            })
            .detach();
        }
    }

    pub(super) fn search_button(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        let t = cx.theme();
        // With the sidebar hidden, the tools follow the toggle before
        // the content. Tab from the list then wraps to the toggle.
        let index = if self.sidebar_visible(w) { 5 } else { 2 };
        let focus = self.search.clone().tab_index(index).tab_stop(true);
        h_flex()
            .id("search-tool")
            .debug_selector(|| "search-tool".into())
            .size(px(28.))
            .justify_center()
            .rounded(px(8.))
            .cursor_pointer()
            .track_focus(&focus)
            .focus_ring(cx)
            .hover(|b| b.bg(t.secondary_hover))
            .child(icon("search", 16, t.muted_foreground))
            .on_mouse_down(MouseButton::Left, |_, w, cx| {
                w.prevent_default();
                cx.stop_propagation()
            })
            .on_click(cx.listener(|s, _, w, cx| s.show_palette(&ShowPalette, w, cx)))
            .into_any_element()
    }

    pub(super) fn show_palette(&mut self, _: &ShowPalette, w: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open()
            || crate::first_run::active(cx)
            || self.overlay_open
            || self.focus_menu_open()
            || focus::modal(w, cx)
            || self.inbox.read(cx).palette_blocked(cx)
        {
            return;
        }
        let previous = w.focused(cx);
        let input = cx.new(|cx| InputState::new(w, cx).placeholder("Search and commands"));
        let events = cx.subscribe_in(&input, w, |s, field, event, w, cx| {
            let Some(p) = &s.palette else { return };
            if p.input != *field {
                return;
            }
            match event {
                InputEvent::Change => s.refresh_search(false, cx),
                InputEvent::PressEnter { .. } if !p.held => {
                    let generation = p.stamp();
                    if let Some(c) = p.control {
                        s.filter_press(c, generation, w, cx)
                    } else if let Some(i) = p.selected
                        && p.detail.is_none()
                    {
                        s.activate(i, generation, w, cx);
                    }
                }
                InputEvent::Blur => s.close_palette(w, cx),
                _ => {}
            }
        });
        input.update(cx, |i, cx| i.focus(w, cx));
        self.palette = Some(Palette {
            input,
            previous,
            source: Source::current(self, cx),
            filters: Filters::default(),
            text: String::new(),
            items: vec![],
            selected: None,
            detail: None,
            triage_inspector: None,
            _triage_sub: None,
            control: None,
            message: None,
            ask_problem: None,
            task: None,
            next: None,
            scroll: ScrollHandle::new(),
            held: false,
            generation: 0,
            _events: events,
        });
        self.refresh_search(false, cx);
    }

    pub(super) fn close_palette(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.palette.take() {
            if p.input.focus_handle(cx).is_focused(w) && !focus::modal(w, cx) {
                p.previous
                    .unwrap_or_else(|| self.first_focus(cx))
                    .focus(w, cx);
            }
            cx.notify();
        }
    }

    fn escape_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        if p.detail.take().is_some() {
            p.triage_inspector = None;
            p._triage_sub = None;
            p.control = None;
            p.message = None;
            p.generation += 1;
            cx.notify();
        } else if p.filters.section.is_some() {
            p.filters = Filters::default();
            self.refresh_search(false, cx);
        } else {
            self.close_palette(w, cx);
        }
    }

    fn move_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        if p.detail.is_some() || p.items.is_empty() {
            return;
        }
        p.control = None;
        let last = p.items.len() - 1;
        let index = match (forward, p.selected) {
            (true, None) => 0,
            (false, None) => last,
            (true, Some(i)) => (i + 1).min(last),
            (false, Some(i)) => i.saturating_sub(1),
        };
        p.selected = Some(index);
        p.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn tab_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        let order = p.controls();
        let n = order.len() + 1;
        let i = order
            .iter()
            .position(|&c| Some(c) == p.control)
            .map_or(0, |i| i + 1);
        let next = (i + if forward { 1 } else { n - 1 }) % n;
        p.control = next.checked_sub(1).map(|k| order[k]);
        cx.notify();
    }
}
