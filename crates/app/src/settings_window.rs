//! The Settings window (frames `bridges`, `bridges-empty`, `bridge-overview`, `bridge-coverage`,
//! and the nav of `settings-*`): its own window, with the same sidebar as the main one carrying
//! Settings' pages. Bridges lists the daemon's bridges, each with a page of its own
//! ([`bridge_pages`]). Agents and Attention each keep one form for the window.

pub mod add_dialog;
mod agents;
mod appearance;
mod attention;
pub(crate) mod autonomy;
mod bridge_pages;
pub mod form_view;
mod general;
pub mod log_view;
mod playbooks;
mod recent;
mod rules;
mod secret_input;
pub(crate) mod tools;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::{Bridge, BuiltinBridge, ScopeSummary};
use gpui::{
    AnyElement, App, AppContext as _, Axis, Context, DragMoveEvent, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, InteractiveElementExt as _, h_flex, resize_handle, v_flex};

use crate::api::store::Store;
use crate::bridges::token::Token;
use crate::bridges::words::Line;
use crate::keys::{self, Choose, NextRow, PreviousRow};
use crate::shell::BAR_HEIGHT;
#[cfg(test)]
use crate::shell::SIDEBAR_WIDTH;
use crate::sidebars::{self, SettingsSidebarDrag, Sidebars};
use crate::theme::States;
use crate::ui::{self, StyledExt as _, icon, text};
use crate::{chrome, offline};

/// A page of Settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Page {
    Bridges,
    /// One bridge, by its id: it keeps its page while others come and go.
    Bridge(BridgeId),
    /// A native bridge that is not yet registered in the daemon (off by default).
    NativeBridge(BuiltinBridge),
    Autonomy,
    Rules,
    Attention,
    Agents,
    Tools,
    Playbooks,
    Appearance,
    General,
}

impl Page {
    /// The pages after Bridges, in the nav's order, with their titles.
    const REST: [(Page, &'static str); 8] = [
        (Page::Autonomy, "Autonomy"),
        (Page::Rules, "Rules and memory"),
        (Page::Attention, "Attention"),
        (Page::Agents, "Agents"),
        (Page::Tools, "Tools"),
        (Page::Playbooks, "Playbooks"),
        (Page::Appearance, "Appearance"),
        (Page::General, "General"),
    ];

    /// The page in the words `--settings` takes and Restart's file keeps: `bridges`,
    /// `bridge:ID`, `autonomy`, `rules`, `attention`, `agents`, `playbooks`, `appearance`,
    /// `general`.
    pub fn words(&self) -> String {
        match self {
            Page::Bridges => "bridges".into(),
            Page::Bridge(id) => format!("bridge:{id}"),
            Page::NativeBridge(builtin) => format!("native:{}", builtin.as_str()),
            Page::Autonomy => "autonomy".into(),
            Page::Rules => "rules".into(),
            Page::Attention => "attention".into(),
            Page::Agents => "agents".into(),
            Page::Tools => "tools".into(),
            Page::Playbooks => "playbooks".into(),
            Page::Appearance => "appearance".into(),
            Page::General => "general".into(),
        }
    }

    /// The page [`Page::words`] names, if any.
    pub fn from_words(words: &str) -> Option<Page> {
        if let Some(id) = words.strip_prefix("bridge:") {
            return BridgeId::try_from(id).ok().map(Page::Bridge);
        }
        if let Some(kind) = words.strip_prefix("native:") {
            return kind.parse::<BuiltinBridge>().ok().map(Page::NativeBridge);
        }
        [Page::Bridges]
            .into_iter()
            .chain(Page::REST.map(|(p, ..)| p))
            .find(|p| p.words() == words)
    }

    fn nav_title(&self, bridges: &[Bridge]) -> SharedString {
        let title = self.title(bridges);
        if let Page::Bridge(id) = self
            && BuiltinBridge::ALL.into_iter().any(|kind| {
                title.eq_ignore_ascii_case(kind.label())
                    && bridge_pages::primary_native_bridge(bridges, kind)
                        .is_none_or(|(_, b)| b.id != *id)
            })
        {
            return format!("{title} ({id})").into();
        }
        title
    }

    pub fn title(&self, bridges: &[Bridge]) -> SharedString {
        match self {
            Page::Bridges => "Bridges".into(),
            Page::Bridge(id) => bridges
                .iter()
                .find(|b| b.id == *id)
                .map(crate::identity::bridge_display_name)
                .unwrap_or_default()
                .into(),
            Page::NativeBridge(builtin) => builtin.label().into(),
            other => Page::REST
                .iter()
                .find(|(p, ..)| p == other)
                .map(|(.., t)| *t)
                .unwrap_or_default()
                .into(),
        }
    }
}

/// How long Test's result, or why an action failed, stays on the head line.
pub const NOTE_SHOWN: Duration = Duration::from_secs(10);

/// How often the pages draw again on their own, for the words that count time ("No complete
/// scan for 25 min").
pub const TICK: Duration = Duration::from_secs(30);

pub struct SettingsWindow {
    recent: recent::Recent,
    edit_connection: Option<gpui::WeakEntity<add_dialog::AddDialog>>,
    unsupported_edit: Option<u64>,
    autonomy: Option<Entity<autonomy::Page>>,
    attention: Option<Entity<attention::Page>>,
    agents: Option<Entity<agents::Agents>>,
    tools: Option<Entity<tools::Tools>>,
    playbooks: Option<Entity<playbooks::Playbooks>>,
    rules: Option<Entity<rules::Rules>>,
    appearance: Option<Entity<appearance::Page>>,
    general: Option<Entity<general::Page>>,
    /// The daemon's bridges, as the store last had them.
    bridges: Vec<Bridge>,
    page: Page,
    /// A bridge's page asked for before the daemon's bridges came: shown once they come, unless
    /// the person has moved since.
    wanted: Option<Page>,
    focus: FocusHandle,
    /// One per nav row, in `pages()` order.
    row_focus: Vec<FocusHandle>,
    /// The nav's scrolled rows.
    scroll: ScrollHandle,
    /// The page's scrolled column.
    page_scroll: ScrollHandle,
    /// The row last scrolled into view because it took the focus.
    revealed: Option<usize>,
    /// Each bridge's switch, in the list and on its page.
    switch_focus: HashMap<(BridgeId, bool), FocusHandle>,
    /// Each unregistered native bridge's switch, in the list and on its page.
    native_switch_focus: HashMap<(BuiltinBridge, bool), FocusHandle>,
    /// Buttons waiting for the daemon's answer, by bridge and button id.
    busy: HashSet<(BridgeId, &'static str)>,
    /// Unregistered native bridges currently being registered.
    busy_native: HashSet<BuiltinBridge>,
    /// A switch's new position, until the daemon answers.
    enabling: HashMap<BridgeId, bool>,
    /// Unregistered native bridges optimistically toggled on until the daemon publishes them.
    enabling_native: HashSet<BuiltinBridge>,
    /// Test's result, or why an action failed, on that bridge's head line for [`NOTE_SHOWN`].
    note: Option<(BridgeId, Line)>,
    _note_ends: Option<Task<()>>,
    /// Why enabling an unregistered native bridge failed, shown for [`NOTE_SHOWN`].
    native_note: Option<(BuiltinBridge, Line)>,
    _native_note_ends: Option<Task<()>>,
    restart: Option<bridge_pages::Restart>,
    /// The bridge whose coverage was last fetched, the summaries it had then, and when.
    coverage_for: Option<BridgeId>,
    coverage_seen: Vec<ScopeSummary>,
    fetched_at: Option<std::time::Instant>,
    /// The next fetch: in [`bridge_pages::COVERAGE_EVERY`], or sooner after a change.
    _coverage_due: Option<Task<()>>,
    /// A URL bridge's token, while its row shows it: it goes, wiped, when the row hides it or
    /// the page shows another (see [`crate::bridges::token`]).
    token: Option<(BridgeId, Token)>,
    /// The bridge whose token was just copied: its Copy shows a check for [`COPIED_SHOWN`].
    copied: Option<BridgeId>,
    _copied_ends: Option<Task<()>>,
    /// The token row's Reveal and Copy.
    token_focus: [FocusHandle; 2],
    /// Each bridge's Settings, once its page showed: kept, edits and all, while the window is
    /// open.
    forms: HashMap<BridgeId, Entity<form_view::FormView>>,
    /// The form state the command line asked for (`--form`), for the next form built.
    form_frame: Option<form_view::FormFrame>,
    /// Where the Settings part's top was last drawn, in the window, so the page can scroll to
    /// it (`--form restart-problem`).
    settings_top: std::rc::Rc<std::cell::Cell<Option<gpui::Pixels>>>,
    /// The coverage stretch under the pointer, and where its bar was drawn.
    coverage_hover: bridge_pages::Hover,
    scroll_to_settings: bool,
    /// Pointer offset from the nav sidebar's seam when a resize press begins.
    drag_offset: f32,
    /// Whether the Settings sidebar's resize handle is actively being dragged.
    dragging_sidebar: bool,
    _ticking: Task<()>,
}

/// What a bridge's page asks to confirm (frame `dialogs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirming {
    Remove,
    Regenerate,
}

/// How long Copy shows its check.
pub const COPIED_SHOWN: Duration = Duration::from_secs(2);

/// ⌘S and ⌘L act on the Settings window's current page wherever its focus is, as a menu's
/// shortcut would: on the sidebar, on nothing, in a dialog's field (QA 86b5b95/02). They are
/// the app's, so they reach here with nothing focused too.
pub fn actions(cx: &mut App) {
    cx.on_action(|_: &keys::Save, cx| on_page(cx, SettingsWindow::save_page));
    cx.on_action(|_: &keys::ShowLog, cx| on_page(cx, SettingsWindow::show_page_log));
}

/// Runs `what` on the active window's Settings, once the action's window is back.
fn on_page(cx: &mut App, what: fn(&mut SettingsWindow, &mut Window, &mut Context<SettingsWindow>)) {
    let Some(active) = cx.active_window() else {
        return;
    };
    cx.defer(move |cx| {
        active
            .update(cx, |_, window, cx| {
                let Some(root) = window.root::<gpui_component::Root>().flatten() else {
                    return;
                };
                let view = root.read(cx).view().clone();
                if let Ok(settings) = view.downcast::<SettingsWindow>() {
                    settings.update(cx, |settings, cx| what(settings, window, cx));
                }
            })
            .ok();
    });
}

impl SettingsWindow {
    /// ⌘S saves the current page's form.
    pub fn save_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The modal owns Save. Never submit the bridge settings underneath it.
        if self
            .edit_connection
            .as_ref()
            .and_then(|e| e.upgrade())
            .is_some()
        {
            return;
        }
        if self.page == Page::Attention
            && let Some(form) = &self.attention
        {
            form.update(cx, |form, cx| form.save(window, cx));
        }
        if self.page == Page::Agents
            && let Some(form) = &self.agents
        {
            form.update(cx, |form, cx| form.save(window, cx));
        }
        if self.page == Page::Tools
            && let Some(form) = &self.tools
        {
            form.update(cx, |form, cx| form.save(window, cx));
        }
        if self.page == Page::Playbooks
            && let Some(form) = &self.playbooks
        {
            form.update(cx, |form, cx| form.save(window, cx));
        }
        if let Page::Bridge(id) = &self.page
            && let Some(form) = self.forms.get(id).cloned()
        {
            form.update(cx, |form, cx| form.save(window, cx));
        }
    }

    /// ⌘L: the bridge page's Show log, if a command bridge's page is shown and the log can
    /// be read.
    pub fn show_page_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Page::Bridge(id) = &self.page else {
            return;
        };
        let command = self
            .bridges
            .iter()
            .any(|b| &b.id == id && b.mode.is_managed());
        if command && crate::api::store::acting("show-log", cx) == crate::ui::ButtonState::Ready {
            self.open_log(id.clone(), window, cx);
        }
    }

    pub fn new(page: Page, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = Store::global(cx);
        if let Some(store) = &store {
            cx.observe_in(store, window, |this, store, window, cx| {
                let bridges = store.read(cx).bridges().to_vec();
                let settled = store.read(cx).has_bridges_snapshot();
                this.set_bridges(bridges, window, cx);
                this.show_wanted(settled, cx);
                this.want_coverage(cx);
                this.sync_recent(false, cx);
            })
            .detach();
        }
        let bridges = store
            .map(|store| store.read(cx).bridges().to_vec())
            .unwrap_or_default();
        let ticking = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this
                    .update(cx, |this, cx| {
                        this.sync_recent(true, cx);
                        cx.notify()
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        let mut this = Self {
            recent: Default::default(),
            edit_connection: None,
            unsupported_edit: None,
            autonomy: None,
            attention: None,
            agents: None,
            tools: None,
            playbooks: None,
            rules: None,
            appearance: None,
            general: None,
            bridges,
            page,
            wanted: None,
            focus: cx.focus_handle(),
            row_focus: Vec::new(),
            scroll: ScrollHandle::new(),
            page_scroll: ScrollHandle::new(),
            revealed: None,
            switch_focus: HashMap::new(),
            native_switch_focus: HashMap::new(),
            busy: HashSet::new(),
            busy_native: HashSet::new(),
            enabling: HashMap::new(),
            enabling_native: HashSet::new(),
            note: None,
            _note_ends: None,
            native_note: None,
            _native_note_ends: None,
            restart: None,
            coverage_for: None,
            coverage_seen: Vec::new(),
            fetched_at: None,
            _coverage_due: None,
            token: None,
            copied: None,
            _copied_ends: None,
            token_focus: [cx.focus_handle(), cx.focus_handle()],
            forms: HashMap::new(),
            form_frame: None,
            settings_top: Default::default(),
            coverage_hover: Default::default(),
            scroll_to_settings: false,
            drag_offset: 0.,
            dragging_sidebar: false,
            _ticking: ticking,
        };
        this.row_focus = this.pages().iter().map(|_| cx.focus_handle()).collect();
        if let Page::Bridge(id) = &this.page
            && !this.bridges.iter().any(|b| b.id == *id)
        {
            let settled = Store::global(cx).is_some_and(|s| s.read(cx).has_bridges_snapshot());
            let page = std::mem::replace(&mut this.page, Page::Bridges);
            this.wanted = (!settled).then_some(page);
        }
        this.want_coverage(cx);
        this.sync_recent(false, cx);
        this
    }

    pub fn page(&self) -> &Page {
        &self.page
    }

    /// Current clamped width of the Settings navigation sidebar for `window`.
    pub fn sidebar_width(&self, window: &Window, cx: &App) -> f32 {
        sidebars::settings_width(window, cx)
    }

    fn resize_sidebar_to(&mut self, pointer_x: Pixels, window: &Window, cx: &mut Context<Self>) {
        let viewport = f32::from(window.viewport_size().width);
        let requested = f32::from(pointer_x) - self.drag_offset;
        let clamped = sidebars::clamp_settings(Some(requested), viewport);
        Sidebars::set_settings(Some(clamped), false, cx);
        if let Some(playbooks) = &self.playbooks {
            playbooks.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn on_sidebar_drag_move(
        &mut self,
        event: &DragMoveEvent<SettingsSidebarDrag>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dragging_sidebar = true;
        self.resize_sidebar_to(event.event.position.x, window, cx);
    }

    fn finish_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if self.dragging_sidebar {
            self.dragging_sidebar = false;
            Sidebars::flush(cx);
        }
    }

    fn reset_sidebar_width(&mut self, cx: &mut Context<Self>) {
        self.dragging_sidebar = false;
        Sidebars::set_settings(None, true, cx);
        if let Some(playbooks) = &self.playbooks {
            playbooks.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn sidebar_resize_handle(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(width - 1.))
            .w(px(0.))
            .child(
                resize_handle("settings-sidebar-resize", Axis::Horizontal)
                    .debug_selector(|| "settings-sidebar-resize".into())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, _| {
                            this.drag_offset = sidebars::grab_offset(e.position.x, width);
                        }),
                    )
                    .on_drag(SettingsSidebarDrag, {
                        let entity = cx.entity();
                        move |drag, _, window, cx| {
                            let pointer_x = window.mouse_position().x;
                            entity.update(cx, |this, cx| {
                                this.dragging_sidebar = true;
                                this.resize_sidebar_to(pointer_x, window, cx);
                            });
                            cx.new(|_| *drag)
                        }
                    })
                    .on_double_click(cx.listener(|this, _, _, cx| {
                        this.reset_sidebar_width(cx);
                    })),
            )
            .into_any_element()
    }

    /// Shows `bridges`. Each nav row keeps its focus handle by its page; a bridge's page that is
    /// gone shows Bridges, and the focus on a row that is gone moves to Bridges' row.
    pub fn set_bridges(
        &mut self,
        bridges: Vec<Bridge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before: HashMap<Page, FocusHandle> = self
            .pages()
            .into_iter()
            .zip(self.row_focus.drain(..))
            .collect();
        let focused = before
            .iter()
            .find(|(_, f)| f.is_focused(window))
            .map(|(p, _)| p.clone());
        self.bridges = bridges;
        let pages = self.pages();
        self.row_focus = pages
            .iter()
            .map(|p| before.get(p).cloned().unwrap_or_else(|| cx.focus_handle()))
            .collect();
        if let Some(gone) = focused
            && !pages.contains(&gone)
        {
            self.row_focus[0].focus(window, cx);
        }
        if let Page::NativeBridge(builtin) = self.page {
            if let Some((_, bridge)) = bridge_pages::primary_native_bridge(&self.bridges, builtin) {
                self.page = Page::Bridge(bridge.id.clone());
                if self
                    .native_note
                    .as_ref()
                    .is_some_and(|(kind, _)| *kind == builtin)
                {
                    self.native_note = None;
                }
            }
        } else if !pages.contains(&self.page) {
            self.page = Page::Bridges;
        }
        self.enabling_native.retain(|builtin| {
            bridge_pages::primary_native_bridge(&self.bridges, *builtin).is_none()
        });
        self.keep_token_on_its_page();
        self.follow_restart(cx);
        let ids: HashSet<&BridgeId> = self.bridges.iter().map(|b| &b.id).collect();
        self.switch_focus.retain(|(id, _), _| ids.contains(id));
        self.forms.retain(|id, _| ids.contains(id));
        for bridge in &self.bridges {
            if let Some(form) = self.forms.get(&bridge.id) {
                form.update(cx, |form, cx| form.bridge_changed(bridge, window, cx));
            }
        }
        cx.notify();
    }

    /// The bridge's Settings, made the first time its page shows it.
    fn form_of(
        &mut self,
        bridge: &Bridge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<form_view::FormView> {
        if let Some(form) = self.forms.get(&bridge.id) {
            return form.clone();
        }
        let frame = self.form_frame.take();
        let form = cx.new(|cx| form_view::FormView::new(bridge.clone(), frame, window, cx));
        cx.observe(&form, |_, _, cx| cx.notify()).detach();
        // Something new at the form's top, scrolled past: the page goes back to it.
        cx.subscribe(&form, |this, _, _: &form_view::ToTop, cx| {
            let hidden = this
                .settings_top
                .get()
                .is_some_and(|top| top < this.page_scroll.bounds().top());
            if hidden {
                this.scroll_to_settings = true;
                cx.notify();
            }
        })
        .detach();
        // A refusal ⌘S found, or Save as a Save starts, out of view: the page goes to it.
        cx.subscribe(&form, |this, _, reveal: &form_view::Reveal, cx| {
            let page = this.page_scroll.bounds();
            match reveal {
                // A row's least height: its top this far up the page's bottom is out of view.
                form_view::Reveal::Problem(top)
                    if *top < page.top() || *top > page.bottom() - px(44.) =>
                {
                    this.put_under_the_bar(*top)
                }
                form_view::Reveal::Save(save) if save.top() < page.top() => {
                    this.put_under_the_bar(save.top())
                }
                form_view::Reveal::Save(save) if save.bottom() > page.bottom() => {
                    let offset = this.page_scroll.offset();
                    let want = offset.y - (save.bottom() - (page.bottom() - px(16.)));
                    this.page_scroll.set_offset(gpui::point(offset.x, want));
                }
                _ => return,
            }
            cx.notify();
        })
        .detach();
        self.forms.insert(bridge.id.clone(), form.clone());
        form
    }

    /// The bridge's Settings, with its first empty field that needs a value focused (Add
    /// bridge's Open settings).
    pub fn fill_in(&mut self, id: &BridgeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = self.bridges.iter().find(|b| b.id == *id).cloned() else {
            return;
        };
        let form = self.form_of(&bridge, window, cx);
        form.update(cx, |form, cx| form.focus_first_empty(window, cx));
    }

    /// The command line's form state (`--form`) on the shown bridge's Settings, for a frame's
    /// picture; `restart-problem` shows the page scrolled to them, as frame `bridge-settings`.
    pub fn show_form_frame(
        &mut self,
        frame: form_view::FormFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Page::Bridge(id) = &self.page
            && let Some(form) = self.forms.get(id)
        {
            form.update(cx, |form, cx| form.ask_frame(frame, window, cx));
        } else {
            self.form_frame = Some(frame);
        }
        self.scroll_to_settings = frame == form_view::FormFrame::RestartProblem;
        cx.notify();
    }

    /// Scrolls the page so its Settings start 16 under the bar, once they have been drawn.
    fn scroll_settings_into_view(&mut self, cx: &mut Context<Self>) {
        if !self.scroll_to_settings {
            return;
        }
        // Once the form is built: before, the page is too short to scroll that far.
        let built = match &self.page {
            Page::Bridge(id) => self
                .forms
                .get(id)
                .is_some_and(|form| form.read(cx).form().is_some()),
            _ => false,
        };
        if !built {
            return;
        }
        let Some(top) = self.settings_top.get() else {
            cx.notify();
            return;
        };
        if self.page_scroll.bounds().top() == px(0.) {
            cx.notify();
            return;
        }
        self.put_under_the_bar(top);
        self.scroll_to_settings = false;
        cx.notify();
    }

    /// Scrolls the page so what is drawn at `top` (in the window) sits 16 under the bar.
    fn put_under_the_bar(&mut self, top: gpui::Pixels) {
        let page_top = self.page_scroll.bounds().top();
        let offset = self.page_scroll.offset();
        let want = offset.y - (top - (page_top + px(16.)));
        self.page_scroll.set_offset(gpui::point(offset.x, want));
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.wanted = None;
        if let Some(ix) = self.pages().iter().position(|p| *p == page) {
            self.row_focus[ix].focus(window, cx);
        }
        if page != self.page {
            if let Some(edit) = self.edit_connection.take().and_then(|e| e.upgrade()) {
                edit.update(cx, |d, cx| d.leave_edit(window, cx));
            }
            if let Some(form) = &self.autonomy {
                if self.page == Page::Autonomy {
                    form.update(cx, |p, cx| p.leave(window, cx));
                } else if page == Page::Autonomy {
                    form.update(cx, |p, cx| p.open(window, cx));
                }
            }
            if let Some(form) = &self.attention {
                if self.page == Page::Attention {
                    form.update(cx, |form, _| form.leave());
                } else if page == Page::Attention {
                    form.update(cx, |form, cx| form.open(window, cx));
                }
            }
            if page == Page::Agents
                && let Some(form) = &self.agents
            {
                form.update(cx, |form, cx| form.open(window, cx));
            }
            if page == Page::Tools
                && let Some(form) = &self.tools
            {
                form.update(cx, |form, cx| form.open(window, cx));
            }
            if page == Page::Playbooks
                && let Some(form) = &self.playbooks
            {
                form.update(cx, |form, cx| form.open(window, cx));
            }
            if page == Page::Rules
                && let Some(rules) = &self.rules
            {
                rules.update(cx, |rules, cx| rules.open(cx));
            }
            self.restart = None;
            self.page_scroll.set_offset(gpui::point(px(0.), px(0.)));
        }
        // A form that couldn't be read asks again as its page opens (QA 1b10f83/02).
        if let Page::Bridge(id) = &page
            && let Some(form) = self.forms.get(id).cloned()
        {
            form.update(cx, |form, cx| form.ask_again(window, cx));
        }
        self.page = page;
        self.keep_token_on_its_page();
        self.want_coverage(cx);
        self.sync_recent(false, cx);
        cx.notify();
    }

    /// The page asked for before the bridges came, once its bridge is here; given up once the
    /// daemon's bridges have come without it.
    fn show_wanted(&mut self, settled: bool, cx: &mut Context<Self>) {
        let Some(Page::Bridge(id)) = &self.wanted else {
            return;
        };
        if self.bridges.iter().any(|b| b.id == *id) {
            if let Some(page) = self.wanted.take() {
                self.page = page;
                cx.notify();
            }
        } else if settled {
            self.wanted = None;
        }
    }

    /// Drops (and so wipes) a token that isn't the page's bridge's.
    fn keep_token_on_its_page(&mut self) {
        if let Some((id, _)) = &self.token
            && self.page != Page::Bridge(id.clone())
        {
            self.token = None;
        }
    }

    /// The nav's pages, top to bottom.
    pub fn pages(&self) -> Vec<Page> {
        let mut pages = vec![Page::Bridges];
        let mut claimed = HashSet::new();
        for builtin in BuiltinBridge::ALL {
            if let Some((i, bridge)) = bridge_pages::primary_native_bridge(&self.bridges, builtin) {
                pages.push(Page::Bridge(bridge.id.clone()));
                claimed.insert(i);
            } else {
                pages.push(Page::NativeBridge(builtin));
            }
        }
        pages.extend(
            self.bridges
                .iter()
                .enumerate()
                .filter(|(i, _)| !claimed.contains(i))
                .map(|(_, b)| Page::Bridge(b.id.clone())),
        );
        pages.extend(Page::REST.iter().map(|(p, ..)| p.clone()));
        pages
    }

    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.row_focus.iter().position(|f| f.is_focused(window)) else {
            return;
        };
        let to = at.saturating_add_signed(by).min(self.row_focus.len() - 1);
        self.row_focus[to].focus(window, cx);
    }

    fn choose_focused(&mut self, _: &Choose, window: &mut Window, cx: &mut Context<Self>) {
        let pages = self.pages();
        if let Some(ix) = self.row_focus.iter().position(|f| f.is_focused(window)) {
            self.show(pages[ix].clone(), window, cx);
        }
    }

    fn nav(&self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drag = chrome::drag_area("settings-sidebar-bar", window, cx);
        let cx: &Context<Self> = cx;
        let states = States::current(cx);
        let chrome_bg = states.chrome.0;
        let pages = self.pages();
        let rest_from = pages
            .iter()
            .position(|p| *p == Page::Autonomy)
            .unwrap_or(pages.len());
        // The head (the bar's 52 px) stays put; every row below it scrolls, each a child of the
        // scrolled list at its index in `pages()`.
        let list = v_flex()
            .id("settings-rows")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .size_full()
            .px(px(10.))
            .gap(px(2.))
            .pb(px(12.))
            .children(pages.into_iter().enumerate().map(|(ix, page)| {
                let row = self.row(ix, page, window, cx);
                if ix == rest_from {
                    div().mt(px(12.)).child(row).into_any_element()
                } else if ix + 1 == rest_from {
                    let ready =
                        crate::api::store::acting("add-bridge", cx) == ui::ButtonState::Ready;
                    v_flex()
                        .gap(px(2.))
                        .child(row)
                        .child(
                            h_flex()
                                .id("settings-nav-add")
                                .h(px(32.))
                                .gap(px(8.))
                                .pl(px(20.))
                                .rounded(px(7.))
                                .child(h_flex().w(px(16.)).justify_center().child(icon(
                                    "plus",
                                    14,
                                    cx.theme().muted_foreground,
                                )))
                                .child(
                                    text(13., 400, cx.theme().sidebar_foreground, "Add bridge…")
                                        .min_w_0()
                                        .truncate(),
                                )
                                .when(!ready, |r| r.opacity(0.55))
                                .when(ready, |r| {
                                    r.cursor_pointer()
                                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            this.open_add(w, cx);
                                        }))
                                }),
                        )
                        .into_any_element()
                } else {
                    row
                }
            }));
        v_flex()
            .id("settings-nav")
            .debug_selector(|| "settings-nav".into())
            // In the window's tab order: the nav, then the page.
            .tab_group()
            .tab_index(0)
            .tab_stop(false)
            .key_context(keys::ROWS)
            .on_action(cx.listener(|this, _: &NextRow, window, cx| this.step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousRow, window, cx| this.step(-1, window, cx)))
            .on_action(cx.listener(Self::choose_focused))
            .relative()
            .w(px(width))
            .pr(px(1.))
            .h_full()
            .flex_none()
            .bg(chrome_bg)
            .pt(px(BAR_HEIGHT))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(BAR_HEIGHT))
                    .child(drag)
                    .child(
                        text(14., 600, cx.theme().foreground, "Settings")
                            .ml(px(if cfg!(target_os = "macos") { 86. } else { 18. }))
                            .mt(px(18.)),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }

    /// A row that takes the focus scrolls into view, only when the focus moves to it.
    fn reveal_focus(&mut self, window: &Window) {
        let focused = self.row_focus.iter().position(|f| f.is_focused(window));
        if focused != self.revealed {
            if let Some(ix) = focused {
                self.scroll.scroll_to_item(ix);
            }
            self.revealed = focused;
        }
    }

    fn row(&self, ix: usize, page: Page, window: &Window, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let selected = page == self.page;
        let focus = self.row_focus[ix]
            .clone()
            .tab_index(ix as isize)
            .tab_stop(true);
        let title = page.nav_title(&self.bridges);
        let bridge = match &page {
            Page::Bridge(id) => self.bridges.iter().find(|b| b.id == *id),
            _ => None,
        };
        let (badge, off, status) = match &page {
            Page::Bridge(id) => {
                let (badge, off) = match bridge {
                    Some(b) => {
                        let off = !self.enabled(b)
                            && !matches!(
                                b.status,
                                armageddon_proto::local_api::BridgeStatus::Removing { .. }
                            );
                        let dim = if off { 0.55 } else { 1. };
                        (ui::bridge_badge(b, 16., cx).opacity(dim), off)
                    }
                    None => (ui::source_badge(id.as_str(), 16., cx).opacity(0.55), true),
                };
                (Some(badge), off, bridge_pages::nav_mark(bridge, cx))
            }
            Page::NativeBridge(builtin) => {
                let starting = self.enabling_native.contains(builtin);
                let off = !starting;
                let dim = if off { 0.55 } else { 1. };
                let status = if starting {
                    bridge_pages::NavStatus::Working(States::current(cx).working.solid.0)
                } else {
                    bridge_pages::NavStatus::None
                };
                (
                    Some(ui::builtin_logo(*builtin, 16., cx).opacity(dim)),
                    off,
                    status,
                )
            }
            _ => (None, false, bridge_pages::NavStatus::None),
        };
        let label_opacity = if off && !selected { 0.55 } else { 1. };
        let row = ui::nav_row(("settings-row", ix), &focus, selected, 7., window, cx)
            .debug_selector(move || format!("settings-row-{ix}"))
            .when_some(badge, |s, badge| {
                s.ml(px(12.)).gap(px(8.)).child(
                    div()
                        .debug_selector(move || format!("settings-row-icon-{ix}"))
                        .child(badge),
                )
            })
            .child(
                text(
                    13.,
                    if selected { 500 } else { 400 },
                    if selected {
                        theme.foreground
                    } else {
                        theme.sidebar_foreground
                    },
                    title,
                )
                .opacity(label_opacity)
                .flex_1()
                .min_w_0()
                .truncate()
                .debug_selector(move || format!("settings-row-label-{ix}")),
            );
        let row = match status {
            bridge_pages::NavStatus::Problem(label, color) => {
                row.child(text(12., 400, color, label).flex_none())
            }
            bridge_pages::NavStatus::Working(color) => {
                row.child(ui::dot(color).size(px(6.)).flex_none())
            }
            bridge_pages::NavStatus::None => row,
        };
        row.on_click(cx.listener(move |this, _, w, cx| this.show(page.clone(), w, cx)))
            .into_any_element()
    }
    fn content(
        &mut self,
        sidebar_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let drag = chrome::drag_area("settings-content-bar", window, cx);
        let width = f32::from(window.viewport_size().width);
        let left = column_left_at(width, sidebar_width, &self.page);
        let detail = matches!(self.page, Page::Bridge(_) | Page::NativeBridge(_));
        // The title ends with an ellipsis before the pill, 16 short of it.
        let room = offline::pill_width(window, cx).map_or(width, |pill| {
            sidebar_width + (width - sidebar_width) / 2. - pill / 2. - TITLE_GAP
        });
        let title_max = (room - sidebar_width - left).max(0.);
        let body = match self.page.clone() {
            Page::Autonomy => {
                let form = self
                    .autonomy
                    .get_or_insert_with(|| cx.new(|cx| autonomy::Page::new(window, cx)));
                Some(form.clone().into_any_element())
            }
            Page::Attention => {
                let form = self
                    .attention
                    .get_or_insert_with(|| cx.new(|cx| attention::Page::new(window, cx)));
                Some(form.clone().into_any_element())
            }
            Page::Agents => {
                let form = self
                    .agents
                    .get_or_insert_with(|| cx.new(|cx| agents::Agents::new(window, cx)));
                Some(form.clone().into_any_element())
            }
            Page::Tools => {
                let form = self
                    .tools
                    .get_or_insert_with(|| cx.new(|cx| tools::Tools::new(window, cx)));
                Some(form.clone().into_any_element())
            }
            Page::Playbooks => {
                let page = self
                    .playbooks
                    .get_or_insert_with(|| cx.new(|cx| playbooks::Playbooks::new(window, cx)));
                Some(page.clone().into_any_element())
            }
            Page::Rules => {
                let rules = self
                    .rules
                    .get_or_insert_with(|| cx.new(|cx| rules::Rules::new(window, cx)));
                Some(rules.clone().into_any_element())
            }
            Page::Appearance => {
                let page = self
                    .appearance
                    .get_or_insert_with(|| cx.new(appearance::Page::new));
                Some(page.clone().into_any_element())
            }
            Page::General => {
                let page = self
                    .general
                    .get_or_insert_with(|| cx.new(|cx| general::Page::new(window, cx)));
                Some(page.clone().into_any_element())
            }
            Page::Bridges
                if !self.bridges.is_empty()
                    || Store::global(cx).is_none_or(|store| store.read(cx).knows_bridges()) =>
            {
                Some(self.list(window, cx).into_any_element())
            }
            Page::NativeBridge(builtin) => {
                if let Some((_, bridge)) =
                    bridge_pages::primary_native_bridge(&self.bridges, builtin)
                {
                    let bridge = bridge.clone();
                    Some(self.bridge_page(&bridge, window, cx).into_any_element())
                } else {
                    Some(
                        self.native_bridge_page(builtin, window, cx)
                            .into_any_element(),
                    )
                }
            }
            Page::Bridge(id) => self
                .bridges
                .iter()
                .find(|b| b.id == id)
                .cloned()
                .map(|bridge| self.bridge_page(&bridge, window, cx).into_any_element()),
            _ => None,
        };
        let scrolled = self.page_scroll.offset().y < px(0.);
        let show_title = !detail
            || (scrolled && chrome::draws_controls(window))
            || offline::pill_width(window, cx).is_some();
        let bar_height = if !detail {
            72.
        } else if show_title || chrome::draws_controls(window) {
            BAR_HEIGHT
        } else {
            8.
        };
        let theme = cx.theme();
        let border = theme.border;
        v_flex()
            .id("settings-content")
            .relative()
            .tab_group()
            .tab_index(1)
            .tab_stop(false)
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme.background)
            .child(
                h_flex()
                    .relative()
                    .h(px(bar_height))
                    .when(!detail, |r| r.pt(px(20.)))
                    .flex_none()
                    .pl(px(left))
                    .pr(px(140.))
                    .child(drag)
                    .when(show_title, |row| {
                        row.child(
                            text(
                                if detail { 15. } else { 22. },
                                600,
                                theme.foreground,
                                self.page.title(&self.bridges),
                            )
                            .debug_selector(|| "settings-title".into())
                            .min_w_0()
                            .max_w(px(title_max))
                            .truncate(),
                        )
                    }),
            )
            .child(
                if matches!(
                    self.page,
                    Page::Agents | Page::Tools | Page::Attention | Page::Autonomy
                ) {
                    // These pages manage their own scrolling rows.
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .children(body)
                        .into_any_element()
                } else {
                    div()
                        .id("settings-page")
                        .flex_1()
                        .min_h_0()
                        .track_scroll(&self.page_scroll)
                        .overflow_y_scroll()
                        .children(body)
                        .into_any_element()
                },
            )
            // The mock's `.bar.scrolled`: a line under the bar once the page is scrolled.
            .when(scrolled, |s| {
                s.child(
                    div()
                        .debug_selector(|| "settings-bar-line".into())
                        .absolute()
                        .top(px(bar_height))
                        .left_0()
                        .right_0()
                        .h(px(1.))
                        .bg(border),
                )
            })
            .children(offline::pill(cx, offline::In::Settings))
    }
}

/// The least room between the title's end and the pill.
pub const TITLE_GAP: f32 = 16.;

/// Content width of the bridge and agent pages, excluding the two 32 px gutters.
pub const COLUMN_WIDTH: f32 = 736.;
fn column_left_at(window_width: f32, sidebar_width: f32, page: &Page) -> f32 {
    let column = match page {
        Page::Playbooks => return 32.,
        Page::General | Page::Appearance => 696.,
        Page::Rules => 796.,
        Page::Attention | Page::Autonomy => 756.,
        _ => COLUMN_WIDTH,
    };
    ((window_width - sidebar_width - column) / 2.).max(32.)
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reveal_focus(window);
        self.scroll_settings_into_view(cx);
        let sidebar_width = self.sidebar_width(window, cx);
        let nav = self.nav(sidebar_width, window, cx).into_any_element();
        let content = self.content(sidebar_width, window, cx).into_any_element();
        let controls = chrome::draws_controls(window).then(|| {
            div()
                .absolute()
                .top(px(12.))
                .right(px(12.))
                .child(chrome::window_controls(window, cx))
        });
        keys::tab_order(h_flex().id("settings"))
            .track_focus(&self.focus)
            .on_drag_move(cx.listener(Self::on_sidebar_drag_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_sidebar_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_sidebar_drag(cx)),
            )
            .relative()
            .size_full()
            .window_text(cx)
            .bg(cx.theme().background)
            .child(nav)
            .child(content)
            .child(self.sidebar_resize_handle(sidebar_width, cx))
            .children(controls)
            .children(crate::notifications::overlay(window, cx, 0.))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, TestAppContext, VisualTestContext};

    use super::*;
    use crate::bridges::words::{self, At, Glyph};

    #[test]
    fn a_page_reads_back_from_its_words() {
        let pages = [Page::Bridges, Page::Bridge(id("slack"))]
            .into_iter()
            .chain(Page::REST.map(|(p, ..)| p));
        for page in pages {
            assert_eq!(
                Page::from_words(&page.words()),
                Some(page.clone()),
                "{page:?}"
            );
        }
        for bad in ["", "bridge:", "bridge:Not An Id", "Bridges", "settings"] {
            assert_eq!(Page::from_words(bad), None, "{bad:?}");
        }
    }
    use crate::model::BridgeHealth;

    pub(super) fn id(s: &str) -> BridgeId {
        s.try_into().unwrap()
    }

    fn open<'a>(
        bridges: &[(&str, BridgeHealth)],
        cx: &'a mut TestAppContext,
    ) -> (Entity<SettingsWindow>, &'a mut VisualTestContext) {
        let api: Vec<_> = bridges
            .iter()
            .map(|(n, h)| crate::bridges::sample(n, *h))
            .collect();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            keys::bind(cx);
            // As the app draws a fixture: everything acts, no daemon.
            let api = crate::fixture::Api {
                bridges: api,
                ..Default::default()
            };
            let now = "2026-12-15T11:24:00Z".parse().unwrap();
            let store = cx.new(|_| Store::fixture(api, now));
            cx.set_global(crate::api::store::StoreHandle(store));
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| SettingsWindow::new(Page::Bridges, window, cx));
        cx.update(|window, cx| view.read(cx).focus.clone().focus(window, cx));
        cx.run_until_parked();
        (view, cx)
    }

    fn row_bounds(cx: &mut VisualTestContext, ix: usize) -> gpui::Bounds<gpui::Pixels> {
        cx.debug_bounds(format!("settings-row-{ix}").leak())
            .expect("the row is drawn")
    }

    /// 27 bridges in a 1440 × 900 window: the nav runs past the bottom.
    fn crowded(cx: &mut TestAppContext) -> (Entity<SettingsWindow>, &mut VisualTestContext) {
        let names: Vec<String> = (0..27).map(|i| format!("bridge{i}")).collect();
        let bridges: Vec<(&str, BridgeHealth)> = names
            .iter()
            .map(|n| (n.as_str(), BridgeHealth::Ok))
            .collect();
        let (view, cx) = open(&bridges, cx);
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn with_many_bridges_the_nav_scrolls_to_general(cx: &mut TestAppContext) {
        let (view, cx) = crowded(cx);
        let general = cx.update(|_, cx| view.read(cx).pages().len() - 1);
        assert_eq!(
            cx.update(|_, cx| view.read(cx).pages()[general].clone()),
            Page::General
        );
        assert!(row_bounds(cx, general).top() >= px(900.), "below the fold");
        let at = row_bounds(cx, 3).center();
        cx.simulate_event(gpui::ScrollEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-2000.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let shown = row_bounds(cx, general);
        assert_eq!(shown.bottom(), px(900. - 12.));
    }

    #[gpui::test]
    fn a_nav_row_that_takes_the_focus_scrolls_into_view(cx: &mut TestAppContext) {
        let (view, cx) = crowded(cx);
        let general = cx.update(|_, cx| view.read(cx).pages().len() - 1);
        cx.update(|window, cx| view.read(cx).row_focus[general].clone().focus(window, cx));
        cx.run_until_parked();
        let shown = row_bounds(cx, general);
        assert!(
            shown.top() >= px(BAR_HEIGHT) && shown.bottom() <= px(900.),
            "{shown:?}"
        );
    }

    #[gpui::test]
    fn the_nav_lists_bridges_under_bridges_then_the_rest(cx: &mut TestAppContext) {
        let (view, cx) = open(
            &[
                ("Slack", BridgeHealth::Ok),
                ("GitLab", BridgeHealth::Behind),
            ],
            cx,
        );
        let pages = cx.update(|_, cx| view.read(cx).pages());
        use Page::*;
        assert_eq!(
            pages,
            [
                Bridges,
                NativeBridge(BuiltinBridge::Gitlab),
                NativeBridge(BuiltinBridge::Jira),
                NativeBridge(BuiltinBridge::Sentry),
                NativeBridge(BuiltinBridge::Slack),
                NativeBridge(BuiltinBridge::Splunk),
                Bridge(id("slack")),
                Bridge(id("gitlab")),
                Autonomy,
                Rules,
                Attention,
                Agents,
                Playbooks,
                Appearance,
                General
            ]
        );
        let bridges = cx.update(|_, cx| view.read(cx).bridges.clone());
        assert_eq!(pages[4].nav_title(&bridges).as_ref(), "Slack");
        assert_eq!(pages[6].nav_title(&bridges).as_ref(), "Slack (slack)");
        let titles: Vec<_> = pages
            .iter()
            .map(|p| p.title(&bridges).to_string())
            .collect();
        assert_eq!(
            titles,
            [
                "Bridges",
                "GitLab",
                "Jira",
                "Sentry",
                "Slack",
                "Splunk",
                "Slack",
                "GitLab",
                "Autonomy",
                "Rules and memory",
                "Attention",
                "Agents",
                "Playbooks",
                "Appearance",
                "General"
            ]
        );
        let bridges_icon = cx.debug_bounds("settings-row-label-0").unwrap();
        let first_bridge_icon = cx.debug_bounds("settings-row-icon-1").unwrap();
        assert!(
            first_bridge_icon.left() > bridges_icon.left(),
            "bridge sub-row icon ({:?}) must be indented right of Bridges ({:?})",
            first_bridge_icon.left(),
            bridges_icon.left()
        );
        // Every native and custom bridge sub-row renders a 16 px bridge icon, not a small dot.
        for selector in [
            "settings-row-icon-1",
            "settings-row-icon-2",
            "settings-row-icon-3",
            "settings-row-icon-4",
            "settings-row-icon-5",
            "settings-row-icon-6",
            "settings-row-icon-7",
        ] {
            let icon_bounds = cx.debug_bounds(selector).unwrap();
            assert_eq!(
                icon_bounds.size,
                gpui::size(px(16.), px(16.)),
                "{selector} should be a 16 px bridge icon"
            );
        }
    }

    #[gpui::test]
    fn tab_then_arrows_and_enter_choose_a_page(cx: &mut TestAppContext) {
        let (view, cx) = open(&[], cx);
        cx.simulate_keystrokes("tab");
        let focused = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.read(cx)
                    .row_focus
                    .iter()
                    .position(|f| f.is_focused(window))
            })
        };
        assert_eq!(focused(cx), Some(0), "Bridges first");
        cx.simulate_keystrokes("down down down down down down down enter");
        assert_eq!(cx.update(|_, cx| view.read(cx).page().clone()), Page::Rules);
        cx.simulate_keystrokes("tab tab");
        assert_eq!(focused(cx), Some(9));
        cx.simulate_keystrokes("up space");
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page().clone()),
            Page::Attention
        );
    }

    #[gpui::test]
    fn a_bridge_that_goes_takes_its_row_and_leaves_the_focus_on_bridges(cx: &mut TestAppContext) {
        let (view, cx) = open(
            &[("slack", BridgeHealth::Ok), ("jira", BridgeHealth::Behind)],
            cx,
        );
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.show(Page::Bridge(id("jira")), window, cx))
        });
        let autonomy = cx.update(|_, cx| view.read(cx).row_focus[8].clone());
        let slack_only = vec![crate::bridges::sample("slack", BridgeHealth::Ok)];
        cx.update(|window, cx| view.update(cx, |v, cx| v.set_bridges(slack_only, window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(*view.page(), Page::Bridges);
            assert_eq!(view.row_focus.len(), view.pages().len());
            assert!(
                view.row_focus[0].is_focused(window),
                "Bridges' row has the focus"
            );
            assert_eq!(
                view.row_focus[7], autonomy,
                "the rows after keep their handles"
            );
        });
        // The keys still work: down goes to GitLab's row.
        cx.simulate_keystrokes("down");
        cx.update(|window, cx| assert!(view.read(cx).row_focus[1].is_focused(window)));
    }

    #[gpui::test]
    fn after_the_nav_tab_reaches_the_page_then_wraps(cx: &mut TestAppContext) {
        let (view, cx) = open(&[], cx);
        let focused = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.read(cx)
                    .row_focus
                    .iter()
                    .position(|f| f.is_focused(window))
            })
        };
        let last = cx.update(|_, cx| view.read(cx).row_focus.len() - 1);
        cx.update(|window, cx| view.read(cx).row_focus[last].clone().focus(window, cx));
        // Bridges with no registered bridges shows the five native switches and Add bridge….
        for _ in 0..(BuiltinBridge::ALL.len() + 1) {
            cx.simulate_keystrokes("tab");
            assert_eq!(focused(cx), None);
        }
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), Some(0));
    }

    /// Settings at `page` in a window of its own under a `Root`, as the app opens it: the
    /// dialogs' layer is the Root's.
    pub(super) fn rooted(
        page: Page,
        cx: &mut TestAppContext,
    ) -> (Entity<SettingsWindow>, &mut VisualTestContext) {
        let made = std::rc::Rc::new(std::cell::RefCell::new(None));
        let keep = made.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let view = cx.new(|cx| SettingsWindow::new(page, window, cx));
            *keep.borrow_mut() = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let view = made.borrow_mut().take().expect("the window was made");
        // The app's own keys, on the active window, as the app has them.
        cx.update(|window, cx| {
            actions(cx);
            window.activate_window();
        });
        cx.run_until_parked();
        (view, cx)
    }

    /// A bridge whose removal didn't finish comes disabled: it reads DESIGN's removing row, not
    /// Off, in the list, the nav and its head, and its Remove has no ellipsis, as no dialog comes.
    #[test]
    fn a_removal_that_didnt_finish_reads_as_one_disabled_or_not() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let fixture = crate::fixture::load(&dir.join("bridge-states.json")).unwrap();
        let tz = jiff::tz::TimeZone::UTC;
        let at = || At {
            now: fixture.now,
            tz: &tz,
        };
        let mut removing = fixture
            .api
            .bridges
            .iter()
            .find(|b| b.id == id("removing"))
            .unwrap()
            .clone();
        assert!(
            !removing.enabled,
            "the fixture's is disabled, as the daemon's would be"
        );
        for enabled in [false, true] {
            removing.enabled = enabled;
            let list = words::list_line(&removing, at());
            assert_eq!(
                (list.glyph, list.words.as_str()),
                (Glyph::Failed, "Removal didn't finish")
            );
            let head = words::head_line(&removing, at());
            assert_eq!(
                (head.glyph, head.words.as_str(), head.after.as_str()),
                (
                    Glyph::Failed,
                    "Removing it didn't finish",
                    " · acts as @zzz"
                )
            );
            assert_eq!(
                bridge_pages::nav_glyph(&removing, at()),
                Some(Glyph::Failed)
            );
            assert_eq!(words::remove_label(&removing), "Remove");
        }
        let off = fixture
            .api
            .bridges
            .iter()
            .find(|b| b.id == id("off"))
            .unwrap();
        assert_eq!(words::list_line(off, at()).words, "Off");
        assert_eq!(words::remove_label(off), "Remove bridge…");
    }

    /// The nav took its glyph from the sidebar's health, where a failing scope is only behind,
    /// while the list said it fails. Both now say what the list's line says.
    #[test]
    fn the_nav_and_the_list_give_a_bridge_one_glyph() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let fixture = crate::fixture::load(&dir.join("bridge-states.json")).unwrap();
        let tz = jiff::tz::TimeZone::UTC;
        let at = || At {
            now: fixture.now,
            tz: &tz,
        };
        for bridge in &fixture.api.bridges {
            let list = words::list_line(bridge, at()).glyph;
            let nav = bridge_pages::nav_glyph(bridge, at());
            match list {
                Glyph::Good | Glyph::None => assert_eq!(nav, None, "{}", bridge.id),
                g => assert_eq!(nav, Some(g), "{}", bridge.id),
            }
        }
        let failing = fixture
            .api
            .bridges
            .iter()
            .find(|b| b.id == id("failing"))
            .unwrap();
        assert_eq!(bridge_pages::nav_glyph(failing, at()), Some(Glyph::Failed));
    }

    /// A live store on the fake daemon listening in `dir`, as the app makes one.
    pub(super) fn live(dir: &std::path::Path, cx: &mut TestAppContext) -> Entity<Store> {
        let cache = dir.join("cache").join(crate::api::cache::FILE);
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            keys::bind(cx);
            cx.set_global(crate::clock::Clock::Fixed(
                "2026-12-15T11:24:00Z".parse().unwrap(),
            ));
            let config = crate::api::store::Config {
                socket: Ok(dir.join("api.sock")),
                cache: Some(cache),
                backoff: vec![Duration::from_millis(250)],
                start_patience: crate::api::store::START_PATIENCE,
                starter: std::sync::Arc::new(|| Err(std::io::Error::other("no daemon here"))),
                binary: None,
            };
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(crate::api::store::StoreHandle(store.clone()));
            store
        })
    }

    /// A bridge's page on a live store, once it has what it asked the daemon for: its coverage,
    /// and its settings if it has some. Those come on the connection's threads whenever they
    /// come, each moving what is below it, so a click before then can land where a button
    /// was (under load the token test's Reveal did, 1 run in 210, and waited for ever).
    pub(super) async fn rooted_live<'a>(
        bridge: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<SettingsWindow>, &'a mut VisualTestContext) {
        let bridge = id(bridge);
        let (view, cx) = rooted(Page::Bridge(bridge.clone()), cx);
        let store = cx.update(|_, cx| Store::global(cx)).expect("a store");
        until(&store, cx, |s| s.coverage(&bridge).is_some()).await;
        let form = view.read_with(cx, |v, _| v.forms.get(&bridge).cloned());
        if let Some(form) = form {
            until(&form, cx, |f| f.answered()).await;
        }
        cx.run_until_parked();
        (view, cx)
    }

    /// A dialog asks whether its action can run each time it draws: once the daemon has gone,
    /// Remove is disabled, and a click on it neither closes the dialog nor acts.
    #[gpui::test]
    async fn a_dialogs_action_is_disabled_once_the_daemon_goes(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (_view, cx) = rooted_live("slack", cx).await;
        click(cx, "bridge-remove");
        assert!(has_dialog(cx));
        drop(daemon);
        until(&store, cx, |s| !s.client().live()).await;
        cx.run_until_parked();
        click(cx, "dialog-action");
        assert!(has_dialog(cx), "a disabled Remove leaves the dialog open");
    }

    /// The app in fixture mode with `file`'s bridges, Settings open at `page`.
    pub(super) fn states<'a>(
        file: &str,
        page: Page,
        cx: &'a mut TestAppContext,
    ) -> (Entity<SettingsWindow>, &'a mut VisualTestContext) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        states_from(&dir.join(file), page, cx)
    }

    /// As [`states`], from a fixture anywhere.
    pub(super) fn states_from<'a>(
        file: &std::path::Path,
        page: Page,
        cx: &'a mut TestAppContext,
    ) -> (Entity<SettingsWindow>, &'a mut VisualTestContext) {
        let fixture = crate::fixture::load(file).unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            keys::bind(cx);
            cx.set_global(crate::clock::Clock::Fixed(fixture.now));
            let store = cx.new(|_| Store::fixture(fixture.api, fixture.now));
            cx.set_global(crate::api::store::StoreHandle(store));
        });
        let (view, cx) = rooted(page, cx);
        cx.simulate_resize(gpui::size(px(1440.), px(2400.)));
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn the_list_has_a_row_per_bridge_and_a_click_opens_its_page(cx: &mut TestAppContext) {
        let (view, cx) = states("bridge-states.json", Page::Bridges, cx);
        let count = cx.update(|_, cx| view.read(cx).bridges.len());
        assert_eq!(count, 30);
        for ix in 0..count {
            assert!(
                cx.debug_bounds(format!("bridge-row-{ix}").leak()).is_some(),
                "{ix}"
            );
        }
        // A good bridge's row has its words and no glyph; the others have both.
        assert!(cx.debug_bounds("bridge-line-2").is_some());
        let row = cx.debug_bounds("bridge-row-4").unwrap();
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page().clone()),
            Page::Bridge(id("failing"))
        );
    }

    #[gpui::test]
    fn a_click_on_a_rows_switch_doesnt_open_the_page(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridges, cx);
        let switch = cx.debug_bounds("list-switch-slack").unwrap();
        cx.simulate_click(switch.center(), gpui::Modifiers::default());
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page().clone()),
            Page::Bridges
        );
        // No daemon in a fixture: the switch's call fails, and says so on the bridge's page.
        let note = cx.update(|_, cx| view.read(cx).note.clone()).unwrap();
        assert_eq!(note.0, id("slack"));
        assert_eq!(note.1.words, "Armageddon isn't running");
    }

    #[gpui::test]
    fn a_bridges_page_stays_while_others_come_and_go(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridge(id("splunk")), cx);
        let mut bridges = cx.update(|_, cx| view.read(cx).bridges.clone());
        bridges.insert(0, crate::bridges::sample("Aardvark", BridgeHealth::Ok));
        bridges.retain(|b| b.id != id("slack"));
        cx.update(|window, cx| view.update(cx, |v, cx| v.set_bridges(bridges, window, cx)));
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page().clone()),
            Page::Bridge(id("splunk"))
        );
    }

    /// Test's result shows on the head line for 10 s, then the state's line again.
    #[gpui::test]
    fn test_shows_its_result_for_ten_seconds(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridge(id("slack")), cx);
        let test = cx.debug_bounds("bridge-test").unwrap();
        cx.simulate_click(test.center(), gpui::Modifiers::default());
        let note = cx.update(|_, cx| view.read(cx).note.clone()).unwrap();
        assert_eq!(note.1.words, "Can't test it now");
        cx.executor()
            .advance_clock(NOTE_SHOWN - Duration::from_millis(1));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).note.is_some()));
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).note.is_none()));
    }

    #[gpui::test]
    fn narrow_settings_show_the_whole_missing_secret_remedy(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridge(id("confluence")), cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                let mut bridges = v.bridges.clone();
                let b = bridges
                    .iter_mut()
                    .find(|b| b.id == id("confluence"))
                    .unwrap();
                b.enabled = true;
                b.hello = None;
                b.status = serde_json::from_value(serde_json::json!({
                    "state":"blocked", "since":"2026-12-15T11:20:00Z",
                    "reason":"keyring_unavailable", "keyring":"incomplete"
                }))
                .unwrap();
                v.set_bridges(bridges, w, cx);
            });
        });
        cx.simulate_resize(gpui::size(px(720.), px(600.)));
        cx.run_until_parked();
        let words = cx.debug_bounds("head-words").unwrap();
        assert!(words.size.height > px(24.), "expected two lines: {words:?}");
        assert!(words.right() <= cx.debug_bounds("head-switch").unwrap().left());
    }

    /// The head line's words and "· acts as @zzz" sit as one line, no gap between them.
    #[gpui::test]
    fn the_head_line_says_who_it_acts_as_with_no_gap(cx: &mut TestAppContext) {
        let (_, cx) = states("inbox.json", Page::Bridge(id("slack")), cx);
        let words = cx.debug_bounds("head-words").unwrap();
        let after = cx.debug_bounds("head-after").unwrap();
        assert_eq!(after.left(), words.right());
        assert_eq!(after.top(), words.top());
    }

    /// What a bridge says of itself can be of any length: a status message on the head line, a
    /// scope's label over its bar. Each ends with an ellipsis before what follows it, and what
    /// follows stays whole.
    #[gpui::test]
    fn a_bridges_long_words_end_inside_the_column(cx: &mut TestAppContext) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let mut fixture: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("inbox.json")).unwrap()).unwrap();
        let long = "Slack answered 429 Too Many Requests on conversations.history for every \
                    channel; backing off and retrying in a while";
        assert!(long.len() > 110);
        let slack = &mut fixture["bridges"][0];
        assert_eq!(slack["id"], "slack");
        slack["status"] = serde_json::json!({
            "state": "degraded",
            "since": "2026-12-15T10:00:00Z",
            "message": long,
        });
        slack["hello"]["scopes"][0]["label"] =
            "#team-payments-and-checkout-and-refunds-and-the-incident-war-room-for-the-q4-freeze"
                .into();
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("long.json");
        std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        for width in [1440., 1024.] {
            cx.simulate_resize(gpui::size(px(width), px(2400.)));
            cx.run_until_parked();
            let words = cx.debug_bounds("head-words").unwrap();
            let after = cx.debug_bounds("head-after").unwrap();
            let switch = cx.debug_bounds("head-switch").unwrap();
            assert_eq!(after.left(), words.right(), "at {width}");
            assert!(
                after.right() <= switch.left(),
                "at {width}: {after:?} {switch:?}"
            );
            let label = cx.debug_bounds("scope-label-0").unwrap();
            let state = cx.debug_bounds("scope-state-0").unwrap();
            assert!(
                label.right() < state.left(),
                "at {width}: {label:?} {state:?}"
            );
            let bar = cx.debug_bounds("scope-bar-0").unwrap();
            assert!(
                state.right() <= bar.right(),
                "at {width}: {state:?} {bar:?}"
            );
        }
    }

    /// A degraded bridge's message is its own text: it ends with an ellipsis, and " until 11:40"
    /// stays whole right after it, in the list and on its head.
    #[gpui::test]
    fn a_long_message_keeps_its_until(cx: &mut TestAppContext) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let mut fixture: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("inbox.json")).unwrap()).unwrap();
        let ix = fixture["bridges"]
            .as_array()
            .unwrap()
            .iter()
            .position(|b| b["id"] == "gitlab")
            .unwrap();
        fixture["bridges"][ix]["status"] = serde_json::json!({
            "state": "degraded",
            "since": "2026-12-15T10:00:00Z",
            "message": "GitLab answered 429 Too Many Requests on every pipeline and merge request \
                        call, so scans wait for its limit to reset",
            "until": "2026-12-15T11:40:00Z",
        });
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("long.json");
        std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let (view, cx) = states_from(&file, Page::Bridges, cx);
        // A test's selectors live as long as it does.
        let selector = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        for width in [1440., 1024.] {
            cx.simulate_resize(gpui::size(px(width), px(2400.)));
            cx.run_until_parked();
            let words = cx
                .debug_bounds(selector(format!("bridge-line-{ix}")))
                .unwrap();
            let until = cx
                .debug_bounds(selector(format!("bridge-until-{ix}")))
                .unwrap();
            let version = cx
                .debug_bounds(selector(format!("bridge-version-{ix}")))
                .unwrap();
            assert_eq!(until.left(), words.right(), "list at {width}");
            assert!(until.right() <= version.left(), "list at {width}");
            assert!(until.size.width > px(60.), "list at {width}: {until:?}");
        }
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.show(Page::Bridge(id("gitlab")), window, cx))
        });
        for width in [1440., 1024.] {
            cx.simulate_resize(gpui::size(px(width), px(2400.)));
            cx.run_until_parked();
            let words = cx.debug_bounds("head-words").unwrap();
            let until = cx.debug_bounds("head-until").unwrap();
            let switch = cx.debug_bounds("head-switch").unwrap();
            assert_eq!(until.left(), words.right(), "head at {width}");
            assert!(until.right() <= switch.left(), "head at {width}");
            assert!(until.size.width > px(60.), "head at {width}: {until:?}");
        }
    }

    /// A bridge's version is its own text: a long one ends with an ellipsis within 30 % of its
    /// row, so the name keeps its room, and the mode before it stays whole.
    #[gpui::test]
    fn a_long_version_ends_before_it_takes_the_names_room(cx: &mut TestAppContext) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let mut fixture: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("inbox.json")).unwrap()).unwrap();
        let slack = &mut fixture["bridges"][0];
        assert_eq!(slack["id"], "slack");
        slack["hello"]["version"] =
            "1.4.2-nightly.20261215+git.8f3c2a1e9b7d6c5f4e3a2b1c0d9e8f7a6b5c4d3e".into();
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("long.json");
        std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let (_, cx) = states_from(&file, Page::Bridges, cx);
        for width in [1440., 1024.] {
            cx.simulate_resize(gpui::size(px(width), px(2400.)));
            cx.run_until_parked();
            let row = cx.debug_bounds("bridge-row-0").unwrap();
            let version = cx.debug_bounds("bridge-version-0").unwrap();
            let mode = cx.debug_bounds("bridge-mode-0").unwrap();
            let switch = cx.debug_bounds("list-switch-slack").unwrap();
            assert!(
                version.size.width <= row.size.width * 0.3,
                "at {width}: {version:?}"
            );
            assert!(version.right() <= switch.left(), "at {width}");
            assert_eq!(mode.left(), version.left(), "at {width}");
            assert!(
                mode.right() < version.right(),
                "at {width}: the version shows after it"
            );
        }
    }

    /// A page draws a row and a bar for each of its bridge's scopes, in the hello's order, the
    /// axis under them, and the legend only when a bar shows more than complete.
    #[gpui::test]
    fn coverage_has_a_bar_per_scope_and_a_legend_only_when_needed(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridge(id("slack")), cx);
        let bars = |cx: &mut VisualTestContext| {
            (0..10)
                .filter(|ix| cx.debug_bounds(format!("scope-bar-{ix}").leak()).is_some())
                .count()
        };
        assert_eq!(bars(cx), 4);
        assert!(cx.debug_bounds("coverage-axis").is_some());
        assert!(cx.debug_bounds("coverage-legend").is_none());
        // The coverage bar sits inside the group border and 16 px side padding.
        let bar = cx.debug_bounds("scope-bar-0").unwrap();
        assert_eq!(bar.size.width, px(bridge_pages::BAR_WIDTH));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.show(Page::Bridge(id("splunk")), window, cx))
        });
        cx.run_until_parked();
        assert_eq!(bars(cx), 2);
        assert!(cx.debug_bounds("coverage-legend").is_some());
        // A bridge the report has nothing for has no Coverage group.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.show(Page::Bridge(id("confluence")), window, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(bars(cx), 0);
        assert!(cx.debug_bounds("coverage-axis").is_none());
    }

    fn check_axis(cx: &mut VisualTestContext, width: f32, from: &str, dense: bool) {
        cx.simulate_resize(gpui::size(px(width), px(900.)));
        cx.run_until_parked();
        let bar = cx.debug_bounds("scope-bar-0").unwrap();
        let axis = cx.debug_bounds("coverage-axis").unwrap();
        let now = cx.debug_bounds("coverage-now").unwrap();
        assert_eq!((axis.left(), axis.right()), (bar.left(), bar.right()));
        assert_eq!(now.right(), bar.right());
        let marks = crate::bridges::timeline::marks(
            from.parse().unwrap(),
            "2026-12-15T11:24:00Z".parse().unwrap(),
            &jiff::tz::TimeZone::system(),
            f32::from(bar.size.width),
        );
        let mut right = bar.left();
        let mut visible = 0;
        for (i, m) in marks.iter().enumerate() {
            let Some(tick) = cx.debug_bounds(format!("coverage-tick-{i}").leak()) else {
                continue;
            };
            assert!(
                tick.left() >= right && tick.right() + px(4.) <= now.left(),
                "width {width}, previous end {right:?}, tick {tick:?}, Now {now:?}"
            );
            assert!(
                (tick.center().x - bar.left() - px(m.x)).abs() <= px(1.),
                "width {width}, tick {tick:?} expected {m:?} on {bar:?}"
            );
            right = tick.right() + px(4.);
            visible += 1;
        }
        if dense {
            assert!(visible > 1 && visible < marks.len());
        } else {
            assert_eq!(visible, marks.len());
        }
    }

    #[gpui::test]
    fn coverage_axis_follows_the_bar_when_shrinking_and_growing(cx: &mut TestAppContext) {
        let (_, cx) = states("inbox.json", Page::Bridge(id("splunk")), cx);
        for width in [1440., 720., 844., 1024., 720., 1440.] {
            check_axis(cx, width, "2026-12-14T11:24:00Z", false);
        }
    }

    #[gpui::test]
    fn coverage_axis_skips_crowded_hours_but_keeps_now(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("week.json");
        let from = "2026-12-08T11:24:00Z";
        let mut data: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/app/inbox.json")).unwrap();
        data["coverage"]["from"] = serde_json::json!(from);
        std::fs::write(&file, serde_json::to_vec(&data).unwrap()).unwrap();
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        check_axis(cx, 720., from, true);
    }

    /// inbox.json with Slack's scans ending `before_now` seconds before now, its first scope's
    /// health `health`, as a fixture file in `dir`.
    fn slack_ending(
        dir: &std::path::Path,
        before_now: i64,
        health: serde_json::Value,
    ) -> std::path::PathBuf {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let mut fixture: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fixtures.join("inbox.json")).unwrap()).unwrap();
        let now: jiff::Timestamp = fixture["now"].as_str().unwrap().parse().unwrap();
        let end = now - jiff::SignedDuration::from_secs(before_now);
        let mut first = true;
        for scope in fixture["coverage"]["scopes"].as_array_mut().unwrap() {
            if scope["bridge"] != "slack" {
                continue;
            }
            let timeline = scope["timeline"].as_array_mut().unwrap();
            let last = timeline.len() - 1;
            timeline[last]["to"] = serde_json::json!(end.to_string());
            if first {
                scope["health"] = health.clone();
                first = false;
            }
        }
        let file = dir.join("slack.json");
        std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
        file
    }

    /// QA 2d4363a/01: every bar ends where the track does, at 1440 and 1024 wide, a No data
    /// end (stale, archived and less than a pixel long) inside it like the others.
    #[gpui::test]
    fn a_no_data_end_ends_with_the_others(cx: &mut TestAppContext) {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/app/slack-archived.json");
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        for width in [1440., 1024.] {
            cx.simulate_resize(gpui::size(px(width), px(2000.)));
            cx.run_until_parked();
            let mut ends = 0;
            for row in 0..5 {
                let bar = cx
                    .debug_bounds(format!("scope-bar-{row}").leak())
                    .unwrap_or_else(|| panic!("{width}: bar {row}"));
                let (end, no_data) = match cx.debug_bounds(format!("scope-end-{row}").leak()) {
                    Some(end) => (end, true),
                    None => (
                        cx.debug_bounds(format!("scope-last-{row}").leak())
                            .unwrap_or_else(|| panic!("{width}: bar {row}'s end")),
                        false,
                    ),
                };
                ends += usize::from(no_data);
                assert!(
                    (end.right() - bar.right()).abs() <= px(0.5),
                    "{width}: bar {row} ends at {:?}, its track at {:?}",
                    end.right(),
                    bar.right()
                );
                assert!(end.left() >= bar.left(), "{width}: {end:?} in {bar:?}");
            }
            assert_eq!(
                ends, 2,
                "{width}: the stale and the archived end in No data"
            );
        }
    }

    /// QA 2d4363a/02: an archived scope isn't scanned, nor filled by events: its head is its
    /// label (the id, while no declaration names it) and "Archived", with no words between.
    #[gpui::test]
    fn an_archived_scopes_head_is_its_label(cx: &mut TestAppContext) {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/app/slack-archived.json");
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        assert!(
            cx.debug_bounds("scope-kind-0").is_some(),
            "a fresh scope's kind"
        );
        assert!(
            cx.debug_bounds("scope-label-4").is_some(),
            "the archived scope's label"
        );
        assert!(
            cx.debug_bounds("scope-kind-4").is_none(),
            "an archived scope's head says nothing between its label and Archived"
        );
    }

    /// QA 34fbb34/01: scans on time reach the daemon a few seconds after a full interval. While
    /// every scope is fresh, a gap at the bars' end is the scan under way: no No data, so no
    /// legend, and nothing below it moves. A scope the daemon calls stale shows its end as No
    /// data, and the legend comes with it, from the same pieces.
    #[gpui::test]
    fn a_fresh_scopes_end_is_its_scan_and_a_stale_ones_is_no_data(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let file = slack_ending(tmp.path(), 62, serde_json::json!({"state": "fresh"}));
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        assert!(cx.debug_bounds("scope-bar-0").is_some());
        assert!(
            cx.debug_bounds("coverage-legend").is_none(),
            "62 s on 60: the scan under way, no legend"
        );
        assert!(cx.debug_bounds("scope-end-0").is_none());
    }

    #[gpui::test]
    fn a_stale_scopes_end_is_no_data_with_its_legend(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let file = slack_ending(
            tmp.path(),
            181,
            serde_json::json!({"state": "stale", "since": "2026-12-15T11:23:59Z"}),
        );
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        let bar = cx.debug_bounds("scope-bar-0").unwrap();
        let end = cx
            .debug_bounds("scope-end-0")
            .expect("the stale scope's end is No data");
        // At the bar's end, inside its track.
        assert!(
            (end.right() - bar.right()).abs() <= px(0.5),
            "{end:?} ends {bar:?}"
        );
        assert!(
            cx.debug_bounds("scope-end-1").is_none(),
            "the fresh ones carry on"
        );
        assert!(
            cx.debug_bounds("coverage-legend").is_some(),
            "and the legend says so"
        );
    }

    /// An archived scope isn't scanned: a gap at its end is No data, however short, while a
    /// stale one still scanning on time carries its last stretch.
    #[gpui::test]
    fn an_archived_scopes_end_is_no_data_and_a_stale_one_on_time_carries(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let file = slack_ending(tmp.path(), 62, serde_json::json!({"state": "archived"}));
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        assert!(
            cx.debug_bounds("scope-end-0").is_some(),
            "archived: No data"
        );
    }

    #[gpui::test]
    fn a_stale_scope_on_time_carries_its_end(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let file = slack_ending(
            tmp.path(),
            121,
            serde_json::json!({"state": "stale", "since": "2026-12-15T11:23:59Z"}),
        );
        let (_, cx) = states_from(&file, Page::Bridge(id("slack")), cx);
        assert!(cx.debug_bounds("scope-bar-0").is_some());
        assert!(
            cx.debug_bounds("scope-end-0").is_none(),
            "stale on time: carried"
        );
    }

    /// The first stretch along a bar with a bubble: its left and right ends, found by moving
    /// across the bar a pixel at a time. The pointer is left over its middle.
    fn hovered_stretch(
        cx: &mut VisualTestContext,
        bar: gpui::Bounds<gpui::Pixels>,
    ) -> Option<(gpui::Pixels, gpui::Pixels)> {
        let mut found: Option<(gpui::Pixels, gpui::Pixels)> = None;
        let mut x = bar.left() + px(0.5);
        while x < bar.right() {
            cx.simulate_mouse_move(gpui::point(x, bar.center().y), None, Default::default());
            cx.run_until_parked();
            if cx.debug_bounds("coverage-tip").is_some() {
                found = Some(found.map_or((x, x), |(from, _)| (from, x)));
            } else if found.is_some() {
                break;
            }
            x += px(1.);
        }
        // Back over the stretch's middle, where its bubble shows.
        if let Some((from, to)) = found {
            cx.simulate_mouse_move(
                gpui::point((from + to) / 2., bar.center().y),
                None,
                Default::default(),
            );
            cx.run_until_parked();
        }
        found
    }

    /// The frame's hover (bridge-coverage.png): a stretch's words in a bubble centred over it,
    /// 10 above the bar, its caret between them; below the bar only where above would leave
    /// the window's top.
    #[gpui::test]
    fn a_stretchs_words_sit_above_its_bar_and_below_only_at_the_windows_top(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = states("inbox.json", Page::Bridge(id("splunk")), cx);
        cx.simulate_resize(gpui::size(px(1024.), px(560.)));
        cx.run_until_parked();
        let bar = cx.debug_bounds("scope-bar-0").expect("Splunk's first bar");
        assert!(
            cx.debug_bounds("coverage-tip").is_none(),
            "no hover, no bubble"
        );
        let (from, to) = hovered_stretch(cx, bar).expect("a stretch with words");
        let tip = cx.debug_bounds("coverage-tip").unwrap();
        let caret = cx.debug_bounds("coverage-tip-caret").unwrap();
        let mid = (from + to) / 2.;
        assert!(
            (tip.center().x - mid).abs() <= px(1.5),
            "{tip:?} over {from:?}–{to:?}"
        );
        assert!(
            (caret.center().x - mid).abs() <= px(1.5),
            "{caret:?} over {from:?}–{to:?}"
        );
        assert_eq!(tip.bottom(), bar.top() - px(10.), "10 above the bar");
        assert!(
            caret.top() < tip.bottom() && caret.bottom() < bar.top(),
            "{caret:?}"
        );
        // Off the bar, the bubble goes.
        cx.simulate_mouse_move(
            gpui::point(bar.left(), bar.top() - px(80.)),
            None,
            Default::default(),
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("coverage-tip").is_none());

        // The page scrolled until the bar is 20 from the window's top: no room above. In this
        // window a bar in sight is at least 52 down, under the title band, and always has room;
        // the pointer can't hover one scrolled under the band, so its hover is set here.
        hovered_stretch(cx, bar).expect("a stretch with words");
        let hovered = cx.update(|_, cx| view.read(cx).coverage_hover.borrow().on);
        assert!(hovered.is_some());
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.page_scroll
                    .set_offset(gpui::point(px(0.), px(20.) - bar.top()));
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.coverage_hover.borrow_mut().on = hovered;
                cx.notify();
            })
        });
        cx.run_until_parked();
        let bar = cx.debug_bounds("scope-bar-0").unwrap();
        assert_eq!(bar.top(), px(20.), "scrolled as far as asked");
        let tip = cx.debug_bounds("coverage-tip").unwrap();
        let caret = cx.debug_bounds("coverage-tip-caret").unwrap();
        assert_eq!(tip.top(), bar.bottom() + px(10.), "10 below the bar");
        assert!(
            caret.bottom() > tip.top() && caret.top() > bar.bottom(),
            "{caret:?}"
        );
    }

    /// A bridge's page fetches its coverage as it opens and every 5 min while it stays; the
    /// list fetches none.
    #[gpui::test]
    fn a_bridges_page_fetches_its_coverage_on_open_and_every_five_minutes(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridges, cx);
        let fetched = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let v = view.read(cx);
                (v.coverage_for.clone(), v.fetched_at)
            })
        };
        assert_eq!(fetched(cx), (None, None));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        let (bridge, first) = fetched(cx);
        assert_eq!(bridge, Some(id("slack")));
        let first = first.unwrap();
        cx.executor()
            .advance_clock(bridge_pages::COVERAGE_EVERY - Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(fetched(cx).1, Some(first));
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        let again = fetched(cx).1.unwrap();
        assert_eq!(again - first, bridge_pages::COVERAGE_EVERY);
        cx.update(|window, cx| view.update(cx, |v, cx| v.show(Page::Bridges, window, cx)));
        assert_eq!(fetched(cx).0, None);
        cx.executor().advance_clock(bridge_pages::COVERAGE_EVERY);
        cx.run_until_parked();
        assert_eq!(fetched(cx).1, Some(again));
    }

    /// A page open before the daemon answers (Settings opened at a bridge as the app starts,
    /// or after a Restart) fetches its coverage as soon as the daemon does: the fetch that
    /// couldn't go doesn't count.
    #[gpui::test]
    async fn a_page_open_before_the_daemon_answers_fetches_its_coverage_once_it_does(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        crate::api::store::tests::cached(dir.path(), "2026-12-15T09:00:00Z".parse().unwrap());
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.knows_bridges() && !s.client().live()).await;
        let (view, cx) = rooted(Page::Bridge(id("slack")), cx);
        cx.run_until_parked();
        let fetched = view.read_with(cx, |v, _| (v.coverage_for.clone(), v.fetched_at));
        assert_eq!(
            fetched,
            (None, None),
            "a fetch that couldn't go doesn't count"
        );

        let daemon = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        // The store's next try, on the test clock.
        cx.executor().advance_clock(Duration::from_millis(250));
        until(&store, cx, |s| s.client().live()).await;
        assert!(daemon.wait_for("coverage", 1), "asked at once");
        until(&store, cx, |s| s.coverage(&id("slack")).is_some()).await;
        assert_eq!(
            view.read_with(cx, |v, _| v.coverage_for.clone()),
            Some(id("slack"))
        );
    }

    pub(super) fn has_dialog(cx: &mut VisualTestContext) -> bool {
        use gpui_component::WindowExt as _;
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    /// Clicks `selector`'s middle, scrolling the page to it first when it is out of the
    /// window, as a person would.
    pub(super) fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let mut at = cx.debug_bounds(selector).expect(selector).center();
        let viewport = cx.update(|window, _| window.viewport_size());
        if at.y > viewport.height - px(16.) {
            let middle = gpui::point(viewport.width - px(200.), viewport.height / 2.);
            cx.simulate_event(gpui::ScrollEvent {
                position: middle,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), middle.y - at.y)),
                ..Default::default()
            });
            cx.run_until_parked();
            at = cx.debug_bounds(selector).expect(selector).center();
        }
        cx.simulate_click(at, gpui::Modifiers::default());
        cx.run_until_parked();
    }

    /// Remove bridge… asks first (frame `dialogs`); Escape leaves the bridge be, and Remove
    /// removes it.
    #[gpui::test]
    fn remove_asks_first(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridge(id("gitlab")), cx);
        click(cx, "bridge-remove");
        assert!(has_dialog(cx));
        assert!(cx.debug_bounds("dialog-body").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!has_dialog(cx));
        assert!(
            cx.update(|_, cx| view.read(cx).note.is_none()),
            "nothing was asked"
        );
        click(cx, "bridge-remove");
        click(cx, "dialog-action");
        assert!(!has_dialog(cx));
        // A fixture has no daemon: the call fails, and says so.
        let note = cx.update(|_, cx| view.read(cx).note.clone()).unwrap();
        assert_eq!(
            (note.0, note.1.words.as_str()),
            (id("gitlab"), "Armageddon isn't running")
        );
    }

    /// A removal that didn't finish was confirmed once: Remove finishes it with no dialog.
    #[gpui::test]
    fn a_removal_that_didnt_finish_is_finished_with_no_dialog(cx: &mut TestAppContext) {
        let (view, cx) = states("bridge-states.json", Page::Bridge(id("removing")), cx);
        // Its one action is Remove: no Test, no Scan now.
        assert!(cx.debug_bounds("bridge-test").is_none());
        assert!(cx.debug_bounds("bridge-scan").is_none());
        click(cx, "bridge-remove");
        assert!(!has_dialog(cx));
        assert!(cx.update(|_, cx| view.read(cx).note.is_some()));
    }

    /// A URL bridge has its token row and Regenerate… under it, which asks first; a command
    /// bridge has neither, and Regenerate… only once its token is gone.
    #[gpui::test]
    fn the_token_row_is_a_url_bridges_and_regenerate_asks_first(cx: &mut TestAppContext) {
        let (view, cx) = states("inbox.json", Page::Bridge(id("splunk")), cx);
        assert!(cx.debug_bounds("token-reveal").is_some());
        assert!(cx.debug_bounds("token-copy").is_some());
        click(cx, "token-regenerate-link");
        assert!(has_dialog(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("token-reveal").is_none());
        assert!(cx.debug_bounds("token-regenerate-link").is_none());
        assert!(cx.debug_bounds("token-regenerate").is_none());
    }

    #[gpui::test]
    fn a_command_bridge_whose_token_is_gone_offers_regenerate(cx: &mut TestAppContext) {
        let (_, cx) = states("bridge-states.json", Page::Bridge(id("token-missing")), cx);
        assert!(cx.debug_bounds("token-reveal").is_none());
        click(cx, "token-regenerate");
        assert!(has_dialog(cx));
    }
    /// Opens Settings at `page` live, with the daemon's `subscribe` answers held back: the
    /// window comes before the bridges do. Gives the daemon, the store and the window.
    async fn before_the_bridges(
        page: Page,
        cx: &mut TestAppContext,
    ) -> (
        tempfile::TempDir,
        crate::api::fake::FakeDaemon,
        Entity<Store>,
        Entity<SettingsWindow>,
        &mut VisualTestContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        daemon.silence("subscribe");
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live()).await;
        assert!(store.read_with(cx, |s, _| s.bridges().is_empty()));
        let (view, cx) = rooted(page, cx);
        (dir, daemon, store, view, cx)
    }

    /// Answers the bridges topic's held `subscribe` with its example snapshot.
    fn send_bridges(daemon: &crate::api::fake::FakeDaemon) {
        let bridges = |r: &armageddon_proto::local_api::wire::Request| {
            r.method == "subscribe" && r.params["topic"] == "bridges"
        };
        assert!(daemon.wait(|received| received.iter().any(bridges)));
        let request = daemon
            .received()
            .into_iter()
            .find(|r| r.method == "subscribe" && r.params["topic"] == "bridges")
            .expect("the bridges subscribe");
        let snapshot = daemon.goldens().snapshot("bridges").unwrap().clone();
        let mut line =
            serde_json::to_vec(&serde_json::json!({"id": request.id, "result": snapshot})).unwrap();
        line.push(b'\n');
        daemon.send(&line).unwrap();
    }

    /// QA 660ae8e/notes: `--settings bridge:gitlab` before the bridges have come shows the
    /// list, then GitLab's page once they come.
    #[gpui::test]
    async fn a_bridges_page_asked_for_early_shows_once_the_bridges_come(cx: &mut TestAppContext) {
        let (_dir, daemon, store, view, cx) =
            before_the_bridges(Page::Bridge(id("gitlab")), cx).await;
        assert_eq!(view.read_with(cx, |v, _| v.page.clone()), Page::Bridges);
        send_bridges(&daemon);
        until(&store, cx, |s| !s.bridges().is_empty()).await;
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |v, _| v.page.clone()),
            Page::Bridge(id("gitlab"))
        );
    }

    /// The person moving first wins: the bridges coming later leave the page they chose.
    #[gpui::test]
    async fn moving_before_the_bridges_come_keeps_where_the_person_went(cx: &mut TestAppContext) {
        let (_dir, daemon, store, view, cx) =
            before_the_bridges(Page::Bridge(id("gitlab")), cx).await;
        cx.update(|window, cx| view.update(cx, |v, cx| v.show(Page::Bridges, window, cx)));
        send_bridges(&daemon);
        until(&store, cx, |s| !s.bridges().is_empty()).await;
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.page.clone()), Page::Bridges);
    }

    /// Waits, parked, until `done` holds of `entity`: what wakes it comes from the connection's
    /// threads. The test's own timeout ends a wait that never ends.
    pub(super) async fn until<T: 'static>(
        entity: &Entity<T>,
        cx: &mut TestAppContext,
        done: impl Fn(&T) -> bool,
    ) {
        let (tx, rx) = flume::unbounded();
        let _changes = cx.update(|cx| {
            cx.observe(entity, move |_, _| {
                let _ = tx.send(());
            })
        });
        loop {
            cx.run_until_parked();
            if entity.read_with(cx, |entity, _| done(entity)) {
                return;
            }
            let _ = rx.recv_async().await;
        }
    }

    /// The fake daemon's token for its URL bridge, Splunk (`bridges.token.json`).
    pub(super) const SECRET: &str = "armb_TESTONLYnotarealtoken0000000000000000000";

    /// Reveal asks for the token and shows it; again, hides it, and the window forgets it.
    /// Copy puts it on the clipboard and keeps nothing. Another page forgets it too. And
    /// nothing of it reaches the cache.
    #[gpui::test]
    async fn the_token_is_asked_for_on_reveal_and_copy_and_kept_nowhere(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let cache = dir.path().join("cache").join(crate::api::cache::FILE);
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (view, cx) = rooted_live("splunk", cx).await;
        let held = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .token
                    .as_ref()
                    .map(|(_, t)| t.expose().to_owned())
            })
        };

        click(cx, "token-reveal");
        until(&view, cx, |v| v.token.is_some()).await;
        assert_eq!(held(cx).as_deref(), Some(SECRET));
        click(cx, "token-reveal");
        assert_eq!(held(cx), None);

        click(cx, "token-copy");
        until(&view, cx, |v| v.copied.is_some()).await;
        let copied = cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(copied.as_deref(), Some(SECRET));
        assert_eq!(held(cx), None, "Copy keeps nothing");

        click(cx, "token-reveal");
        until(&view, cx, |v| v.token.is_some()).await;
        cx.update(|window, cx| view.update(cx, |v, cx| v.show(Page::Bridges, window, cx)));
        assert_eq!(held(cx), None, "another page forgets it");

        // The store writes its cache at most every CACHE_EVERY: its last write is the bridges.
        cx.executor().advance_clock(crate::api::store::CACHE_EVERY);
        cx.run_until_parked();
        let cached = std::fs::read_to_string(&cache).unwrap();
        assert!(cached.contains("\"splunk\""), "{cached}");
        assert!(!cached.contains("TESTONLY"));
    }

    #[test]
    fn the_title_column_is_centred_and_never_under_32() {
        assert_eq!(column_left_at(1440., SIDEBAR_WIDTH, &Page::Bridges), 236.);
        assert_eq!(column_left_at(1024., SIDEBAR_WIDTH, &Page::Bridges), 32.);
        assert_eq!(column_left_at(900., SIDEBAR_WIDTH, &Page::Bridges), 32.);
    }

    #[gpui::test]
    fn empty_bridges_always_display_all_five_native_bridges_disabled(cx: &mut TestAppContext) {
        let (view, cx) = states("bridges-empty.json", Page::Bridges, cx);
        assert!(cx.update(|_, cx| view.read(cx).bridges.is_empty()));
        assert!(cx.debug_bounds("add-bridge").is_some());
        for builtin in BuiltinBridge::ALL {
            let slug = builtin.as_str();
            assert!(
                cx.debug_bounds(format!("native-bridge-row-{slug}").leak())
                    .is_some(),
                "missing native row for {slug}"
            );
            assert!(
                cx.debug_bounds(format!("list-switch-native-{slug}").leak())
                    .is_some(),
                "missing native switch for {slug}"
            );
        }

        // Clicking an unregistered native bridge opens its native detail page.
        let row = cx.debug_bounds("native-bridge-row-sentry").unwrap();
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page().clone()),
            Page::NativeBridge(BuiltinBridge::Sentry)
        );
        assert!(cx.debug_bounds("page-switch-native-sentry").is_some());
    }

    #[gpui::test]
    async fn enabling_an_unregistered_native_bridge_registers_and_promotes_its_page(
        cx: &mut TestAppContext,
    ) {
        use armageddon_proto::local_api::wire::Response;

        let dir = tempfile::tempdir().unwrap();
        let daemon = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        daemon.handle("subscribe", |req| {
            (req.params["topic"] == "bridges").then(|| {
                (
                    Response {
                        id: req.id,
                        outcome: Ok(serde_json::json!({
                            "topic": "bridges",
                            "seq": 1,
                            "snapshot": [],
                        })),
                    },
                    vec![],
                )
            })
        });
        let registered = serde_json::json!({
            "id": "gitlab",
            "name": "GitLab",
            "mode": { "mode": "builtin", "builtin": "gitlab" },
            "enabled": true,
            "registered_at": "2026-12-20T09:00:00Z",
            "status": { "state": "needs_settings", "since": "2026-12-20T09:00:00Z" },
            "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
        });
        let registered_for_notice = registered.clone();
        daemon.handle("bridges.register", move |req| {
            let mut notice = serde_json::to_vec(&serde_json::json!({
                "topic": "bridges",
                "seq": 2,
                "data": {
                    "change": "changed",
                    "bridge": registered_for_notice,
                },
            }))
            .unwrap();
            notice.push(b'\n');
            Some((
                Response {
                    id: req.id,
                    outcome: Ok(serde_json::json!({
                        "bridge": registered,
                        "token": null,
                    })),
                },
                vec![notice],
            ))
        });
        let store = live(dir.path(), cx);
        until(&store, cx, |s| {
            s.client().live() && s.has_bridges_snapshot()
        })
        .await;

        let (view, cx) = rooted(Page::Bridges, cx);
        // Open GitLab's native detail page and toggle it on.
        let row = cx.debug_bounds("native-bridge-row-gitlab").unwrap();
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page().clone()),
            Page::NativeBridge(BuiltinBridge::Gitlab)
        );

        click(cx, "page-switch-native-gitlab");
        assert!(daemon.wait_for("bridges.register", 1));
        let sent: Vec<_> = daemon
            .received()
            .into_iter()
            .filter(|r| r.method == "bridges.register")
            .map(|r| r.params)
            .collect();
        assert_eq!(sent[0]["id"], "gitlab");
        assert_eq!(sent[0]["name"], "GitLab");
        // `enabled: true` is the wire default and omitted by `skip_serializing_if = "is_true"`.
        assert!(sent[0].get("enabled").is_none());
        assert_eq!(sent[0]["mode"]["mode"], "builtin");
        assert_eq!(sent[0]["mode"]["builtin"], "gitlab");

        // Once the daemon publishes the bridge, the native page promotes to its live Bridge page.
        until(&view, cx, |v| v.page() == &Page::Bridge(id("gitlab"))).await;

        // Going back to Bridges shows the registered row in GitLab's native slot (no duplicate).
        cx.update(|window, cx| view.update(cx, |v, cx| v.show(Page::Bridges, window, cx)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("native-bridge-row-gitlab").is_none());
        assert!(cx.debug_bounds("bridge-row-0").is_some());
        assert!(cx.debug_bounds("native-bridge-row-jira").is_some());
    }

    #[gpui::test]
    async fn enabling_native_bridge_omits_id_when_slug_is_taken_by_custom_bridge(
        cx: &mut TestAppContext,
    ) {
        use armageddon_proto::local_api::wire::Response;

        let dir = tempfile::tempdir().unwrap();
        let daemon = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        // Existing custom command bridge already uses id "gitlab".
        let custom_gitlab = serde_json::json!({
            "id": "gitlab",
            "name": "Custom GitLab",
            "mode": { "mode": "command", "program": "custom-gitlab" },
            "enabled": true,
            "registered_at": "2026-12-20T09:00:00Z",
            "status": { "state": "ok", "since": "2026-12-20T09:00:00Z" },
            "coverage": { "fresh": 1, "stale": 0, "broken": 0, "archived": 0 },
        });
        daemon.handle("subscribe", move |req| {
            (req.params["topic"] == "bridges").then(|| {
                (
                    Response {
                        id: req.id,
                        outcome: Ok(serde_json::json!({
                            "topic": "bridges",
                            "seq": 1,
                            "snapshot": [custom_gitlab],
                        })),
                    },
                    vec![],
                )
            })
        });
        let native_gitlab = serde_json::json!({
            "id": "gitlab-2",
            "name": "GitLab",
            "mode": { "mode": "builtin", "builtin": "gitlab" },
            "enabled": true,
            "registered_at": "2026-12-20T09:00:00Z",
            "status": { "state": "starting", "since": "2026-12-20T09:00:00Z" },
            "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
        });
        daemon.answer_with(
            "bridges.register",
            Response {
                id: 0,
                outcome: Ok(serde_json::json!({
                    "bridge": native_gitlab,
                    "token": null,
                })),
            },
        );
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;

        let (_view, cx) = rooted(Page::Bridges, cx);
        click(cx, "list-switch-native-gitlab");
        assert!(daemon.wait_for("bridges.register", 1));
        let sent: Vec<_> = daemon
            .received()
            .into_iter()
            .filter(|r| r.method == "bridges.register")
            .map(|r| r.params)
            .collect();
        assert!(
            sent[0].get("id").is_none(),
            "should let daemon choose free id: {:?}",
            sent[0]
        );
        assert_eq!(sent[0]["mode"]["mode"], "builtin");
        assert_eq!(sent[0]["mode"]["builtin"], "gitlab");
    }

    #[gpui::test]
    fn settings_sidebar_resizes_by_dragging_and_resets_on_double_click(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px, size};

        let (_view, cx) = open(&[("Slack", BridgeHealth::Ok)], cx);
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("settings-nav").unwrap().size.width,
            px(SIDEBAR_WIDTH)
        );
        let initial_title_left = cx.debug_bounds("settings-title").unwrap().left();

        let drag_by = |cx: &mut VisualTestContext, delta_x: f32| {
            let handle = cx.debug_bounds("settings-sidebar-resize").unwrap();
            let start = handle.center();
            let end_x = f32::from(start.x) + delta_x;
            let mid_x = f32::from(start.x) + delta_x * 0.5;
            cx.simulate_event(MouseDownEvent {
                position: start,
                modifiers: Modifiers::default(),
                button: MouseButton::Left,
                click_count: 1,
                first_mouse: false,
            });
            cx.run_until_parked();
            for x in [mid_x, end_x] {
                cx.simulate_mouse_move(
                    point(px(x), start.y),
                    Some(MouseButton::Left),
                    Modifiers::default(),
                );
                cx.run_until_parked();
            }
            cx.simulate_event(MouseUpEvent {
                position: point(px(end_x), start.y),
                modifiers: Modifiers::default(),
                button: MouseButton::Left,
                click_count: 1,
            });
            cx.run_until_parked();
        };

        // Widen by +128 px (232 -> 360 px): nav widens and centered title shifts right.
        drag_by(cx, 128.);
        assert_eq!(
            cx.debug_bounds("settings-nav").unwrap().size.width,
            px(360.)
        );
        assert!(cx.debug_bounds("settings-title").unwrap().left() > initial_title_left);

        // Clamp below minimum and above maximum.
        drag_by(cx, -300.);
        assert_eq!(
            cx.debug_bounds("settings-nav").unwrap().size.width,
            px(sidebars::SETTINGS_MIN)
        );
        drag_by(cx, 500.);
        assert_eq!(
            cx.debug_bounds("settings-nav").unwrap().size.width,
            px(sidebars::SETTINGS_MAX)
        );

        // Double-click restores default width.
        let at = cx.debug_bounds("settings-sidebar-resize").unwrap().center();
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                position: at,
                modifiers: Modifiers::default(),
                button: MouseButton::Left,
                click_count,
                first_mouse: false,
            });
            cx.run_until_parked();
            cx.simulate_event(MouseUpEvent {
                position: at,
                modifiers: Modifiers::default(),
                button: MouseButton::Left,
                click_count,
            });
            cx.run_until_parked();
        }
        assert_eq!(
            cx.debug_bounds("settings-nav").unwrap().size.width,
            px(SIDEBAR_WIDTH)
        );
        assert_eq!(
            cx.debug_bounds("settings-title").unwrap().left(),
            initial_title_left
        );
    }
}
