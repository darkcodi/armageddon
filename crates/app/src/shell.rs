//! The main window's shell: the 232px left sidebar (Home, Events, Workstreams + create button,
//! health footer, Settings), the sidebar toggle, top-right tools (Focus, Search, Linux window
//! controls), and the active content view.

use armageddon_proto::local_api::WorkstreamId;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::api::store::Store;
use crate::events::EventsView;
#[path = "focus.rs"]
mod focus;
use crate::home::{HomeEvent, HomeView};
use crate::keys::{self, *};
use crate::model::Snapshot;
#[path = "palette/mod.rs"]
mod palette;
use crate::theme::States;
use crate::ui::{self, StyledExt as _, icon, text};
use crate::workstreams::split::WorkstreamSplit;
use crate::{chrome, offline};

pub const SIDEBAR_WIDTH: f32 = 232.;
/// The bar at the top of the sidebar and of each pane: the traffic lights and toggle sit in it.
pub const BAR_HEIGHT: f32 = 52.;
/// The sidebar toggle's left edge: after the traffic lights on macOS, at the edge on Linux.
const TOGGLE_LEFT: f32 = if cfg!(target_os = "macos") { 84. } else { 12. };
/// Where a pane's title starts while the sidebar is out of the layout: 16 past the 28 px toggle.
pub const PAST_TOGGLE: f32 = TOGGLE_LEFT + 28. + 16.;
pub const ROW_HEIGHT: f32 = 32.;
const SIDEBAR_HEAD: f32 = if cfg!(target_os = "macos") { 90. } else { 58. };

/// Where the main window is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Home,
    Events,
    Workstream(WorkstreamId),
}

/// A focusable row of the sidebar, in the order Up and Down and Tab go through them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Place(Place),
    /// The health line: opens Settings → Bridges.
    Health,
    Settings,
}

pub struct Shell {
    setup: Option<Entity<crate::first_run::Setup>>,
    /// What the shell was opened with: a fixture's, or empty. The daemon's state is laid over it.
    base: Snapshot,
    snapshot: Snapshot,
    place: Place,
    /// At full width: whether the sidebar shows. It does until hidden.
    sidebar_shown: bool,
    /// Narrow: whether the sidebar is open over the content. It isn't until asked for.
    overlay_open: bool,
    focus: FocusHandle,
    toggle: FocusHandle,
    attention: focus::Tool,
    palette: Option<palette::Palette>,
    search: FocusHandle,
    /// One per sidebar row, in `rows()` order.
    row_focus: Vec<FocusHandle>,
    /// The sidebar's scrolled rows.
    scroll: ScrollHandle,
    /// The row last scrolled into view because it took the focus.
    revealed: Option<usize>,
    home: Entity<HomeView>,
    events: Option<Entity<EventsView>>,
    workstream: Option<Entity<WorkstreamSplit>>,
    _focus_lost: Option<Subscription>,
}

impl Shell {
    pub fn new(snapshot: Snapshot, cx: &mut Context<Self>) -> Self {
        let store = Store::global(cx);
        if let Some(store) = &store {
            cx.observe(store, |this, store, cx| {
                let snapshot = store.read(cx).snapshot(&this.base);
                this.set_snapshot(snapshot, cx);
            })
            .detach();
        }
        let shown = match &store {
            Some(store) => store.read(cx).snapshot(&snapshot),
            None => snapshot.clone(),
        };
        let home = cx.new(HomeView::new);
        let mut shell = Self {
            setup: crate::first_run::open(cx),
            base: snapshot,
            snapshot: shown,
            place: Place::Home,
            sidebar_shown: true,
            overlay_open: false,
            focus: cx.focus_handle(),
            toggle: cx.focus_handle(),
            attention: focus::Tool::new(cx),
            palette: None,
            search: cx.focus_handle(),
            row_focus: Vec::new(),
            scroll: ScrollHandle::new(),
            revealed: None,
            home,
            events: None,
            workstream: None,
            _focus_lost: None,
        };
        shell.row_focus = shell.rows().iter().map(|_| cx.focus_handle()).collect();
        shell
    }

    pub fn watch_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(setup) = &self.setup {
            cx.observe_in(setup, window, |shell, setup, window, cx| {
                if setup.read(cx).done() {
                    shell.setup = None;
                    if !gpui_component::WindowExt::has_active_dialog(window, cx) {
                        window.focus(&shell.first_focus(cx), cx);
                    }
                    cx.notify();
                }
            })
            .detach();
        }
        cx.subscribe_in(
            &self.home,
            window,
            |shell, _, event: &HomeEvent, window, cx| {
                let HomeEvent::OpenWorkstream(id) = event;
                shell.go(Place::Workstream(id.clone()), window, cx);
            },
        )
        .detach();
        self.watch_attention(window, cx);
        self.watch_palette(window, cx);
        self._focus_lost = Some(cx.on_focus_lost(window, Self::focus_lost));
    }

    fn focus_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.focus_lost_restore_target(cx).is_none() {
            window.focus(&self.first_focus(cx), cx);
            window.defer(cx, |window, _| window.refresh());
        }
    }

    pub fn first_focus(&self, cx: &App) -> FocusHandle {
        if let Some(setup) = &self.setup {
            return setup.read(cx).primary.clone();
        }
        self.focus.clone()
    }

    pub fn place(&self) -> Place {
        self.place.clone()
    }

    pub fn set_snapshot(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        self.snapshot = snapshot;
        if let Place::Workstream(ref id) = self.place
            && !self
                .snapshot
                .workstreams
                .iter()
                .any(|w| w.id == id.as_str())
        {
            self.place = Place::Home;
            self.workstream = None;
        }
        let rows = self.rows().len();
        self.row_focus.resize_with(rows, || cx.focus_handle());
        cx.notify();
    }

    /// The sidebar's rows, top to bottom.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Place(Place::Home), Row::Place(Place::Events)];
        rows.extend(
            self.snapshot
                .workstreams
                .iter()
                .filter_map(|w| w.id.parse::<WorkstreamId>().ok())
                .map(|id| Row::Place(Place::Workstream(id))),
        );
        if self.snapshot.health_line().is_some() {
            rows.push(Row::Health);
        }
        rows.push(Row::Settings);
        rows
    }

    /// Whether the layout is narrow at `window`'s width (DESIGN §Layout).
    pub fn is_narrow(window: &Window) -> bool {
        window.viewport_size().width < chrome::NARROW_BELOW
    }

    /// Whether the sidebar shows now: beside the content, or over it when narrow.
    pub fn sidebar_visible(&self, window: &Window) -> bool {
        if Self::is_narrow(window) {
            self.overlay_open
        } else {
            self.sidebar_shown
        }
    }

    pub(crate) fn notice_open(
        &mut self,
        destination: crate::notifications::Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay_open || self.palette_open() || self.focus_menu_open() {
            return false;
        }
        match destination {
            crate::notifications::Destination::Workstream(id) => {
                self.go(Place::Workstream(id), window, cx);
            }
            _ => self.go(Place::Home, window, cx),
        }
        true
    }

    pub(crate) fn open_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.overlay_open || self.palette_open() || self.focus_menu_open() {
            return false;
        }
        self.go(Place::Home, window, cx);
        true
    }

    pub(crate) fn new_workstream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.setup.is_some() || self.palette_open() || self.focus_menu_open() {
            return;
        }
        self.overlay_open = false;
        crate::workstreams::create::open(cx.weak_entity(), window, cx);
    }

    pub(crate) fn created(
        &mut self,
        id: WorkstreamId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go(Place::Workstream(id), window, cx);
    }

    pub(crate) fn go(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open() {
            return;
        }
        self.place = place.clone();
        match &place {
            Place::Home => {
                self.events = None;
                self.workstream = None;
            }
            Place::Events => {
                self.workstream = None;
                if self.events.is_none() {
                    self.events = Some(cx.new(|cx| EventsView::new(window, cx)));
                }
            }
            Place::Workstream(id) => {
                self.events = None;
                let id_clone = id.clone();
                let same = self
                    .workstream
                    .as_ref()
                    .is_some_and(|w| w.read(cx).id() == id);
                if !same {
                    let view = cx.new(|cx| WorkstreamSplit::new(id_clone, window, cx));
                    cx.subscribe_in(
                        &view,
                        window,
                        |shell,
                         _,
                         event: &crate::workstreams::split::WorkstreamEvent,
                         window,
                         cx| {
                            let crate::workstreams::split::WorkstreamEvent::Deleted = event;
                            shell.go(Place::Home, window, cx);
                        },
                    )
                    .detach();
                    self.workstream = Some(view);
                }
            }
        }
        self.overlay_open = false;
        let selected_place = place.clone();
        if let Some(ix) = self
            .rows()
            .iter()
            .position(|r| *r == Row::Place(selected_place.clone()))
            && self.sidebar_visible(window)
            && let Some(handle) = self.row_focus.get(ix)
        {
            handle.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn choose(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        match row {
            Row::Place(place) => self.go(place, window, cx),
            Row::Health => {
                self.leave_the_keys_with_the_content(window, cx);
                window.dispatch_action(Box::new(OpenBridges), cx);
            }
            Row::Settings => {
                self.leave_the_keys_with_the_content(window, cx);
                window.dispatch_action(Box::new(OpenSettings), cx);
            }
        }
    }

    fn leave_the_keys_with_the_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay_open = false;
        window.focus(&self.first_focus(cx), cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        if Self::is_narrow(window) {
            self.overlay_open = !self.overlay_open;
        } else {
            self.sidebar_shown = !self.sidebar_shown;
        }
        if self.sidebar_visible(window) {
            let ix = self
                .rows()
                .iter()
                .position(|r| *r == Row::Place(self.place.clone()))
                .unwrap_or(0);
            if let Some(handle) = self.row_focus.get(ix) {
                handle.focus(window, cx);
            }
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn keep_focus_drawn(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drawn = if self.sidebar_visible(window) {
            self.rows().len()
        } else {
            0
        };
        if self.row_focus[drawn.min(self.row_focus.len())..]
            .iter()
            .any(|f| f.is_focused(window))
        {
            self.focus.focus(window, cx);
        }
    }

    fn reveal_focus(&mut self, window: &Window) {
        let focused = self.row_focus.iter().position(|f| f.is_focused(window));
        if focused != self.revealed {
            if let Some(ix) = focused
                && !matches!(self.rows().get(ix), Some(Row::Health | Row::Settings))
            {
                // The non-focusable Workstreams heading precedes the first stream.
                self.scroll.scroll_to_item(ix + usize::from(ix >= 2));
            }
            self.revealed = focused;
        }
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open {
            self.overlay_open = false;
            self.first_focus(cx).focus(window, cx);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.row_focus.iter().position(|f| f.is_focused(window)) else {
            return;
        };
        let to = at
            .saturating_add_signed(by)
            .min(self.row_focus.len().saturating_sub(1));
        if let Some(handle) = self.row_focus.get(to) {
            handle.focus(window, cx);
        }
    }

    fn choose_focused(&mut self, _: &Choose, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows();
        if let Some(ix) = self.row_focus.iter().position(|f| f.is_focused(window)) {
            if let Some(row) = rows.get(ix) {
                self.choose(row.clone(), window, cx);
            }
        } else if self.toggle.is_focused(window) {
            self.toggle_sidebar(&ToggleSidebar, window, cx);
        }
    }

    // ---- The sidebar ------------------------------------------------------------------------

    fn sidebar(&self, overlay: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let drag = chrome::drag_area("sidebar-bar", window, cx);
        let chrome_bg = States::current(cx).chrome.0;
        let border = cx.theme().border;
        let foreground = cx.theme().sidebar_foreground;
        let muted = States::current(cx).foreground_subtle.0;
        let rows = self.rows();
        let can_create = crate::workstreams::create::can_create(cx);

        let mut list = v_flex()
            .id("sidebar-rows")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .size_full()
            .gap(px(2.))
            .px(px(10.));

        let mut foot = v_flex()
            .flex_none()
            .px(px(10.))
            .gap(px(2.))
            .mt(px(12.))
            .debug_selector(|| "sidebar-foot".into());

        let mut ws_header_added = false;
        for (ix, row) in rows.iter().enumerate() {
            match row {
                Row::Health | Row::Settings => {
                    foot = foot.child(self.row(ix, row.clone(), window, cx));
                }
                Row::Place(Place::Workstream(_)) => {
                    if !ws_header_added {
                        ws_header_added = true;
                        list = list.child(self.workstreams_header(can_create, muted, cx));
                    }
                    list = list.child(self.row(ix, row.clone(), window, cx));
                }
                _ => {
                    list = list.child(self.row(ix, row.clone(), window, cx));
                }
            }
        }
        if !ws_header_added {
            list = list.child(self.workstreams_header(can_create, muted, cx));
        }

        v_flex()
            .id("sidebar")
            .tab_group()
            .tab_index(2)
            .tab_stop(false)
            .key_context(keys::ROWS)
            .on_action(cx.listener(|this, _: &NextRow, window, cx| this.step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousRow, window, cx| this.step(-1, window, cx)))
            .on_action(cx.listener(Self::choose_focused))
            .relative()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_none()
            .bg(chrome_bg)
            .border_r_1()
            .border_color(border)
            .pt(px(SIDEBAR_HEAD))
            .pb(px(14.))
            .debug_selector(|| "sidebar".into())
            .when(overlay, |s| s.absolute().top_0().left_0().shadow_lg())
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(SIDEBAR_HEAD))
                    .child(
                        h_flex()
                            .debug_selector(|| "sidebar-brand".into())
                            .absolute()
                            .left(px(18.))
                            .bottom(px(16.))
                            .h(px(28.))
                            .gap(px(8.))
                            .child(ui::app_mark(20., cx))
                            .child(text(14., 600, cx.theme().foreground, "Armageddon")),
                    )
                    .child(drag),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
            .child(foot)
            .text_color(foreground)
            .into_any_element()
    }

    fn workstreams_header(
        &self,
        can_create: bool,
        muted: gpui::Hsla,
        cx: &Context<Self>,
    ) -> AnyElement {
        let hover_bg = cx.theme().secondary_hover;
        h_flex()
            .mt(px(18.))
            .mb(px(6.))
            .flex_none()
            .px(px(8.))
            .h(px(24.))
            .justify_between()
            .items_center()
            .child(text(12., 500, muted, "Workstreams"))
            .child(
                h_flex()
                    .id("sidebar-create-workstream")
                    .debug_selector(|| "sidebar-create-workstream".into())
                    .size(px(24.))
                    .rounded(px(6.))
                    .justify_center()
                    .items_center()
                    .when(can_create, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_workstream(window, cx);
                            }))
                    })
                    .when(!can_create, |el| el.opacity(0.4))
                    .child(icon("plus", 14, muted)),
            )
            .into_any_element()
    }

    fn row(&self, ix: usize, row: Row, window: &Window, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let muted = theme.muted_foreground;
        let selected = matches!(&row, Row::Place(p) if *p == self.place);
        let focus = self.row_focus[ix]
            .clone()
            .tab_index(ix as isize)
            .tab_stop(true);
        let (colour, weight) = if selected {
            (theme.foreground, 500)
        } else {
            (theme.sidebar_foreground, 400)
        };
        let row_for_click = row.clone();
        let base = ui::nav_row(("sidebar-row", ix), &focus, selected, 7., window, cx)
            .debug_selector(move || format!("sidebar-row-{ix}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose(row_for_click.clone(), window, cx)
            }));

        match row {
            Row::Place(Place::Home) => base
                .child(icon("house", 16, colour))
                .child(text(13., weight, colour, "Home"))
                .into_any_element(),
            Row::Place(Place::Events) => base
                .child(icon("events", 16, colour))
                .child(text(13., weight, colour, "Events"))
                .into_any_element(),
            Row::Place(Place::Workstream(id)) => {
                let Some(ws) = self
                    .snapshot
                    .workstreams
                    .iter()
                    .find(|w| w.id == id.as_str())
                else {
                    return div().into_any_element();
                };
                base.child(
                    text(13., weight, colour, ws.title.clone())
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .when(ws.needs_you > 0, |s| {
                    s.child(text(12., 400, muted, ws.needs_you.to_string()).tabular())
                })
                .into_any_element()
            }
            Row::Health => base
                .child(ui::glyph_box().child(ui::dot(states.needs_you.solid.0)))
                .child(
                    text(
                        13.,
                        400,
                        states.needs_you.foreground.0,
                        self.snapshot.health_line().unwrap_or_default(),
                    )
                    .min_w_0()
                    .truncate(),
                )
                .into_any_element(),
            Row::Settings => base
                .child(icon("preferences", 16, colour))
                .child(text(13., weight, colour, "Settings"))
                .into_any_element(),
        }
    }

    fn toggle_button(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.toggle.clone().tab_index(1).tab_stop(true);
        let visible = self.sidebar_visible(window);
        let surface = if visible {
            States::current(cx).chrome.0
        } else {
            cx.theme().background
        };
        ui::icon_button("sidebar-toggle", "panel-left", &focus, surface, window, cx)
            .absolute()
            .top(px(if visible { SIDEBAR_HEAD - 44. } else { 12. }))
            .left(px(if visible {
                SIDEBAR_WIDTH - 42.
            } else {
                TOGGLE_LEFT
            }))
            .debug_selector(|| "sidebar-toggle".into())
            .on_click(
                cx.listener(|this, _, window, cx| this.toggle_sidebar(&ToggleSidebar, window, cx)),
            )
    }
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(setup) = &self.setup {
            return h_flex().id("onboarding").size_full().child(setup.clone());
        }
        self.keep_focus_drawn(window, cx);
        self.reveal_focus(window);
        let narrow = Self::is_narrow(window);
        let beside = !narrow && self.sidebar_visible(window);
        let sidebar = self
            .sidebar_visible(window)
            .then(|| self.sidebar(narrow, window, cx));
        let offline = offline::pill(cx, offline::In::Main);
        let tools = self.tools(window, offline.is_some(), cx);
        let content = v_flex()
            .id("content")
            .tab_group()
            .tab_index(3)
            .tab_stop(false)
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(cx.theme().background)
            .children(tools)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.place == Place::Home, |s| s.child(self.home.clone()))
                    .children(self.events.clone())
                    .children(self.workstream.clone()),
            )
            .children(offline);

        let root = keys::tab_order(h_flex().id("shell"))
            .key_context(keys::SHELL)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::show_palette))
            .on_key_down(cx.listener(|s, e: &gpui::KeyDownEvent, w, cx| {
                if e.keystroke.key == "n"
                    && e.keystroke.modifiers == gpui::Modifiers::none()
                    && !e.is_held
                    && !e.prefer_character_input
                    && keys::new_workstream_allowed(w)
                {
                    s.new_workstream(w, cx);
                }
            }))
            .on_action(cx.listener(Self::show_focus))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(|this, _: &GoHome, window, cx| this.go(Place::Home, window, cx)))
            .on_action(
                cx.listener(|this, _: &GoEvents, window, cx| this.go(Place::Events, window, cx)),
            )
            .relative()
            .size_full()
            .window_text(cx)
            .bg(cx.theme().background);

        let root = if narrow {
            root.child(content).when_some(sidebar, |s, sidebar| {
                s.child(div().id("overlay-catch").absolute().inset_0().on_click(
                    cx.listener(|this, _, window, cx| this.dismiss(&Dismiss, window, cx)),
                ))
                .child(sidebar)
            })
        } else {
            root.children(sidebar).child(content)
        };
        let root = root.child(self.toggle_button(window, cx));
        if let Some(p) = &self.palette {
            return root.child(p.render(window, cx));
        }
        if self.focus_menu_open() {
            return root.children(self.focus_menu(window, cx));
        }
        root.children(crate::notifications::overlay(
            window,
            cx,
            if beside { SIDEBAR_WIDTH } else { 0. },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Bridge, BridgeHealth, Workstream, WorkstreamState};
    use armageddon_proto::local_api::workstreams::Priority;
    use gpui::{TestAppContext, VisualTestContext, size};

    fn ws(
        id: &str,
        title: &str,
        priority: Priority,
        needs_you: u32,
        state: WorkstreamState,
    ) -> Workstream {
        Workstream {
            id: id.into(),
            title: title.into(),
            state,
            priority,
            needs_you,
            promises_due: 0,
            folders: Vec::new(),
            lead_session: None,
            agent_state: None,
        }
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            workstreams: vec![
                ws(
                    "ws_01JFAX3K6Q0W8M9V2B7N4C5D01",
                    "Urgent task",
                    Priority::Urgent,
                    2,
                    WorkstreamState::NeedsYou,
                ),
                ws(
                    "ws_01JFAX3K6Q0W8M9V2B7N4C5D02",
                    "Normal task",
                    Priority::Normal,
                    0,
                    WorkstreamState::Next,
                ),
            ],
            bridges: vec![Bridge {
                name: "gitlab".into(),
                health: BridgeHealth::Behind,
            }],
            ..Snapshot::default()
        }
    }

    fn open(width: f32, cx: &mut TestAppContext) -> (Entity<Shell>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            keys::bind(cx);
        });
        let (shell, cx) = cx.add_window_view(|_, cx| Shell::new(snapshot(), cx));
        cx.simulate_resize(size(px(width), px(720.)));
        cx.run_until_parked();
        (shell, cx)
    }

    #[gpui::test]
    fn sidebar_contains_home_events_workstreams_health_and_settings(cx: &mut TestAppContext) {
        let (shell, cx) = open(1200., cx);
        let rows = shell.read_with(cx, |s, _| s.rows());
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0], Row::Place(Place::Home));
        assert_eq!(rows[1], Row::Place(Place::Events));
        assert!(matches!(rows[2], Row::Place(Place::Workstream(_))));
        assert!(matches!(rows[3], Row::Place(Place::Workstream(_))));
        assert_eq!(rows[4], Row::Health);
        assert_eq!(rows[5], Row::Settings);
    }

    #[gpui::test]
    fn desktop_header_and_palette_fit_the_redesign_canvas(cx: &mut TestAppContext) {
        let (shell, cx) = open(1280., cx);
        let sidebar = cx.debug_bounds("sidebar").unwrap();
        assert_eq!(sidebar.size.width, px(232.));
        let brand = cx.debug_bounds("sidebar-brand").unwrap();
        let toggle = cx.debug_bounds("sidebar-toggle").unwrap();
        assert!(brand.right() < toggle.left());
        let home = cx.debug_bounds("sidebar-row-0").unwrap();
        assert_eq!(home.size.height, px(32.));
        let settings = cx.debug_bounds("sidebar-row-5").unwrap();
        assert!(settings.top() >= cx.debug_bounds("sidebar-row-4").unwrap().bottom());
        let search = cx.debug_bounds("search-tool").unwrap();
        assert_eq!(search.left(), sidebar.right() + px(28.));
        assert_eq!(search.size, size(px(520.), px(34.)));
        assert!(search.right() < cx.debug_bounds("focus-tool").unwrap().left());
        cx.simulate_click(search.center(), Default::default());
        cx.run_until_parked();
        let panel = cx.debug_bounds("palette").unwrap();
        assert_eq!(panel.size.width, px(640.));
        assert!(cx.debug_bounds("palette-shortcuts").is_some());
        cx.simulate_input("events");
        cx.run_until_parked();
        assert!(cx.debug_bounds("palette-bridge").is_some());
        assert!(cx.debug_bounds("palette-date").is_some());
        cx.simulate_keystrokes("escape");
        assert!(!shell.read_with(cx, |s, _| s.palette_open()));
    }

    #[gpui::test]
    fn narrow_layout_hides_sidebar_until_toggled(cx: &mut TestAppContext) {
        let (shell, cx) = open(800., cx);
        let visible = cx.update(|window, cx| shell.read(cx).sidebar_visible(window));
        assert!(!visible);
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| s.toggle_sidebar(&ToggleSidebar, window, cx));
        });
        let visible = cx.update(|window, cx| shell.read(cx).sidebar_visible(window));
        assert!(visible);
    }
}
