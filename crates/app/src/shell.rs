//! The main window's shell (frames `inbox`, `inbox-linux`, `narrow-inbox`): the sidebar with its
//! places, workstreams and health line; the sidebar toggle; the tools at the top right; and the
//! content: the Inbox, or an empty pane that later items fill.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::api::store::Store;
use crate::workstreams::Workstreams;
#[path = "ask/mod.rs"]
mod ask;
#[path = "briefing/mod.rs"]
mod briefing;
#[path = "focus.rs"]
mod focus;
#[path = "palette/mod.rs"]
mod palette;
#[path = "workstreams/routes.rs"]
mod routes;
use crate::inbox::card::Card;
use crate::inbox::list::InboxView;
use crate::keys::{self, *};
use crate::model::Snapshot;
use crate::theme::States;
use crate::ui::{self, StyledExt as _, icon, state_glyph, text};
use crate::{chrome, offline};

pub const SIDEBAR_WIDTH: f32 = 240.;
/// The bar at the top of the sidebar and of each pane: the traffic lights and toggle sit in it.
pub const BAR_HEIGHT: f32 = 52.;
/// The sidebar toggle's left edge: after the traffic lights on macOS, at the edge on Linux.
const TOGGLE_LEFT: f32 = if cfg!(target_os = "macos") { 84. } else { 12. };
/// Where a pane's title starts while the sidebar is out of the layout: 16 past the 28 px toggle
/// (the mock's 56 on Linux, 128 on macOS).
pub const PAST_TOGGLE: f32 = TOGGLE_LEFT + 28. + 16.;
pub const ROW_HEIGHT: f32 = 28.;

/// Where the main window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Inbox,
    Agents,
    Pins,
    Activity,
    /// The board of every workstream.
    Workstreams,
    /// One workstream, by its index in the snapshot.
    Workstream(usize),
}

/// A row of the sidebar, in the order Up and Down and Tab go through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Place(Place),
    /// The health line: opens Bridges.
    Health,
    Settings,
}

pub struct Shell {
    setup: Option<Entity<crate::first_run::Setup>>,
    /// What the shell was opened with: a fixture's, or empty. The daemon's state, once the
    /// app's store has any, is laid over it.
    base: Snapshot,
    snapshot: Snapshot,
    place: Place,
    /// At full width: whether the sidebar shows. It does until hidden.
    sidebar_shown: bool,
    triage: bool,
    /// Narrow: whether the sidebar is open over the content. It isn't until asked for.
    overlay_open: bool,
    link_read: Option<gpui::Task<()>>,
    focus: FocusHandle,
    toggle: FocusHandle,
    briefing: briefing::State,
    ask: Option<ask::Panel>,
    attention: focus::Tool,
    palette: Option<palette::Palette>,
    search: FocusHandle,
    /// One per sidebar row, in `rows()` order.
    row_focus: Vec<FocusHandle>,
    /// The sidebar's scrolled rows.
    scroll: ScrollHandle,
    /// The row last scrolled into view because it took the focus.
    revealed: Option<usize>,
    /// The Inbox: its list and its card, in the content.
    inbox: Entity<InboxView>,
    agents: Option<Entity<crate::agents::Agents>>,
    activity: Option<Entity<crate::activity::Activity>>,
    pins: Option<Entity<crate::pins::Pins>>,
    streams: Option<Entity<Workstreams>>,
    _focus_lost: Option<Subscription>,
}

impl Shell {
    pub fn new(snapshot: Snapshot, cx: &mut Context<Self>) -> Self {
        let store = Store::global(cx);
        if let Some(store) = &store {
            cx.observe(store, |this, store, cx| {
                let snapshot = store.read(cx).snapshot(&this.base);
                this.set_snapshot(snapshot, cx);
                this.sync_ask(cx);
            })
            .detach();
        }
        let shown = match &store {
            Some(store) => store.read(cx).snapshot(&snapshot),
            None => snapshot.clone(),
        };
        let mut shell = Self {
            setup: crate::first_run::open(cx),
            base: snapshot,
            snapshot: shown,
            place: Place::Inbox,
            sidebar_shown: true,
            triage: false,
            overlay_open: false,
            link_read: None,
            focus: cx.focus_handle(),
            toggle: cx.focus_handle(),
            briefing: Default::default(),
            ask: None,
            attention: focus::Tool::new(cx),
            palette: None,
            search: cx.focus_handle(),
            row_focus: Vec::new(),
            scroll: ScrollHandle::new(),
            revealed: None,
            inbox: cx.new(InboxView::new),
            agents: None,
            activity: None,
            pins: None,
            streams: None,
            _focus_lost: None,
        };
        shell.row_focus = shell.rows().iter().map(|_| cx.focus_handle()).collect();
        shell
    }

    /// Shows `card` in the Inbox, as `id`'s, its row selected.
    pub fn show_card(
        &mut self,
        id: armageddon_proto::local_api::ProposalId,
        card: Entity<Card>,
        cx: &mut Context<Self>,
    ) {
        self.inbox.update(cx, |inbox, cx| inbox.show(id, card, cx));
    }

    pub fn inbox(&self) -> &Entity<InboxView> {
        &self.inbox
    }

    /// The sidebar's row `ix`'s focus.
    #[cfg(test)]
    pub(crate) fn row_focus(&self, ix: usize) -> FocusHandle {
        self.row_focus[ix].clone()
    }

    /// Watches for the focused element going away (a button that goes when pressed, a card
    /// replaced): with the Inbox showing, the keys go to its list.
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
        self.watch_streams(window, cx);
        self.watch_ask(window, cx);
        self.watch_attention(window, cx);
        self.watch_palette(window, cx);
        self._focus_lost = Some(cx.on_focus_lost(window, Self::focus_lost));
        cx.subscribe_in(
            &self.inbox,
            window,
            |shell, inbox, request: &crate::inbox::list::OpenSession, window, cx| {
                if let crate::inbox::list::OpenSession::Provenance { link, .. } = request {
                    let req = request.clone();
                    shell.follow_agent(link, window, cx, move |shell, cx| {
                        shell.place == Place::Inbox
                            && shell.inbox.read(cx).session_to_open(&req, cx).is_some()
                    });
                    return;
                }
                if !shell.palette_open()
                    && shell.place == Place::Inbox
                    && (!matches!(
                        request,
                        crate::inbox::list::OpenSession::Investigation { .. }
                    ) || shell.may_open_investigation(window, cx))
                    && let Some(session) = inbox.read(cx).session_to_open(request, cx)
                {
                    shell.go(Place::Agents, window, cx);
                    if let Some(agents) = &shell.agents {
                        agents.update(cx, |a, cx| a.open(session, window, cx));
                    }
                }
            },
        )
        .detach();
    }

    /// A dialog's own loss stays in the dialog (gpui-component's Root keeps it there): only a
    /// loss that falls back to the shell, or to the card, is the Inbox's.
    fn focus_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.place != Place::Inbox {
            return;
        }
        let ours = match window.focus_lost_restore_target(cx) {
            None => true,
            Some(target) => {
                target == self.focus || self.inbox.read(cx).card_holds(&target, window, cx)
            }
        };
        if ours {
            window.focus(&self.first_focus(cx), cx);
            // GPUI draws no frame for focus moved by a focus-lost listener.
            window.defer(cx, |window, _| window.refresh());
        }
    }

    /// Where the window's focus goes first: the Inbox's list, so J and K work at once.
    pub fn first_focus(&self, cx: &App) -> FocusHandle {
        if let Some(setup) = &self.setup {
            return setup.read(cx).primary.clone();
        }
        if self.place == Place::Inbox {
            self.inbox.read(cx).list_focus()
        } else if let Some(view) = &self.streams {
            view.read(cx).focus.clone()
        } else if let Some(activity) = &self.activity {
            activity.read(cx).focus.clone()
        } else {
            self.focus.clone()
        }
    }

    #[cfg(test)]
    pub(crate) fn activity(&self) -> Option<Entity<crate::activity::Activity>> {
        self.activity.clone()
    }

    #[cfg(test)]
    pub(crate) fn pins(&self) -> Option<Entity<crate::pins::Pins>> {
        self.pins.clone()
    }

    #[cfg(test)]
    pub(crate) fn streams(&self) -> Option<Entity<Workstreams>> {
        self.streams.clone()
    }

    pub fn place(&self) -> Place {
        self.place
    }

    pub fn set_snapshot(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        self.snapshot = snapshot;
        if let Some(id) = self.streams.as_ref().and_then(|v| v.read(cx).id.as_ref()) {
            self.place = self.place_for(id);
        } else if let Place::Workstream(ix) = self.place
            && ix >= self.snapshot.workstreams.len()
        {
            self.place = Place::Workstreams;
        }
        let rows = self.rows().len();
        self.row_focus.resize_with(rows, || cx.focus_handle());
        cx.notify();
    }

    /// The sidebar's rows, top to bottom.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![
            Row::Place(Place::Inbox),
            Row::Place(Place::Agents),
            Row::Place(Place::Pins),
            Row::Place(Place::Activity),
            Row::Place(Place::Workstreams),
        ];
        rows.extend(
            (0..self.snapshot.workstreams.len()).map(|ix| Row::Place(Place::Workstream(ix))),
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
        if self.ask_open() {
            return false;
        }
        if self.triage || Self::is_narrow(window) {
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
        // Leaving a session would drop its composer.
        if self
            .agents
            .as_ref()
            .is_some_and(|a| a.read(cx).notice_has_session())
            || self.overlay_open
            || self.ask_open()
            || self.palette_open()
            || self.focus_menu_open()
            || !self.may_leave_stream(cx)
            || !self
                .inbox
                .update(cx, |inbox, cx| inbox.notice_select(destination, cx))
        {
            return false;
        }
        self.go(Place::Inbox, window, cx);
        true
    }

    /// Settings' "Suggested rules arrive in your Inbox": the Inbox, unless leaving would drop
    /// what is open.
    pub(crate) fn open_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self
            .agents
            .as_ref()
            .is_some_and(|a| a.read(cx).notice_has_session())
            || self.overlay_open
            || self.ask_open()
            || self.palette_open()
            || self.focus_menu_open()
            || !self.may_leave_stream(cx)
        {
            return false;
        }
        self.go(Place::Inbox, window, cx);
        true
    }

    fn go(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let stream = match place {
            Place::Workstream(i) => self
                .snapshot
                .workstreams
                .get(i)
                .and_then(|w| w.id.parse().ok()),
            _ => None,
        };
        self.visit(place, stream, window, cx);
    }

    fn visit(
        &mut self,
        place: Place,
        id: Option<armageddon_proto::local_api::WorkstreamId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette_open() || !self.route_stream(place, id, window, cx) {
            return;
        }
        if place != Place::Inbox && self.triage {
            self.set_triage(false, window, cx);
        }
        self.hide_ask(cx);
        self.place = place;
        self.activity = (place == Place::Activity).then(|| cx.new(crate::activity::Activity::new));
        self.pins = (place == Place::Pins).then(|| cx.new(crate::pins::Pins::new));
        self.link_read = None;
        self.agents = (place == Place::Agents).then(|| self.agent_view(window, cx));
        self.inbox
            .update(cx, |inbox, cx| inbox.set_shown(place == Place::Inbox, cx));
        self.overlay_open = false;
        if matches!(place, Place::Inbox | Place::Activity | Place::Workstreams)
            || self
                .streams
                .as_ref()
                .is_some_and(|v| v.read(cx).id.is_some())
        {
            // The Inbox's keys work at once: J and K, A, E…
            window.focus(&self.first_focus(cx), cx);
        } else if let Some(ix) = self.rows().iter().position(|r| *r == Row::Place(place))
            && self.sidebar_visible(window)
        {
            self.row_focus[ix].focus(window, cx);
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

    /// Before a row opens another window: the keys go to what this one shows (the Inbox's list,
    /// with the Inbox showing), so they are there when this window comes back, as a window keeps
    /// its focus. The narrow overlay closes with them.
    fn leave_the_keys_with_the_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay_open = false;
        window.focus(&self.first_focus(cx), cx);
        cx.notify();
    }

    fn set_triage(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on {
            self.hide_ask(cx);
        }
        self.triage = on;
        self.overlay_open = false;
        self.inbox.update(cx, |v, cx| v.set_triage(on, window, cx));
        cx.notify();
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_open() {
            self.hide_ask(cx);
            if !self.triage && !Self::is_narrow(window) {
                self.sidebar_shown = false;
            }
        }
        if self.triage || Self::is_narrow(window) {
            self.overlay_open = !self.overlay_open;
        } else {
            self.sidebar_shown = !self.sidebar_shown;
        }
        // Into the sidebar when it opens, so the keys reach it; back to the window when it goes.
        if self.sidebar_visible(window) {
            let ix = self
                .rows()
                .iter()
                .position(|r| *r == Row::Place(self.place))
                .unwrap_or(0);
            self.row_focus[ix].focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// What has the focus stays on screen: when a row it's on isn't drawn any more (a resize
    /// across the breakpoint hides the sidebar, or the health line goes), the focus goes back to
    /// the window, as when the toggle hides the sidebar. Otherwise the keys would go to a handle
    /// in no element, and reach nothing.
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

    /// A row that takes the focus, by Tab, Up or Down or a shortcut, scrolls into view. Only
    /// when the focus moves: scrolling away from a focused row leaves it.
    fn reveal_focus(&mut self, window: &Window) {
        let focused = self.row_focus.iter().position(|f| f.is_focused(window));
        if focused != self.revealed {
            if let Some(ix) = focused
                && !matches!(self.rows().get(ix), Some(Row::Health | Row::Settings))
            {
                self.scroll.scroll_to_item(ix);
            }
            self.revealed = focused;
        }
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open {
            self.overlay_open = false;
            self.first_focus(cx).focus(window, cx);
            cx.notify();
        } else if self
            .agents
            .as_ref()
            .is_some_and(|a| a.update(cx, |a, cx| a.back(cx)))
        {
            self.focus.focus(window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Moves focus `by` rows through the sidebar, stopping at its ends.
    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.row_focus.iter().position(|f| f.is_focused(window)) else {
            return;
        };
        let to = at.saturating_add_signed(by).min(self.row_focus.len() - 1);
        self.row_focus[to].focus(window, cx);
    }

    fn choose_focused(&mut self, _: &Choose, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows();
        if let Some(ix) = self.row_focus.iter().position(|f| f.is_focused(window)) {
            self.choose(rows[ix], window, cx);
        } else if self.toggle.is_focused(window) {
            self.toggle_sidebar(&ToggleSidebar, window, cx);
        }
    }

    // ---- The sidebar ------------------------------------------------------------------------

    fn sidebar(&self, overlay: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let drag = chrome::drag_area("sidebar-bar", window, cx);
        let cx: &Context<Self> = cx;
        let (chrome_bg, border) = {
            let states = States::current(cx);
            (states.chrome.0, states.border_subtle.0)
        };
        let foreground = cx.theme().sidebar_foreground;
        let rows = self.rows();
        let window: &Window = window;
        let row_el =
            |ix: usize, this: &Self, cx: &Context<Self>| this.row(ix, rows[ix], window, cx);

        // The head (the bar's 52 px) and the foot (health and Settings) stay put; the rows
        // between them scroll, each a child of the scrolled list, at its index in `rows()`.
        let mut list = v_flex()
            .id("sidebar-rows")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .size_full()
            .px(px(10.));
        let mut foot = h_flex()
            .flex_none()
            .px(px(10.))
            .gap(px(4.))
            .items_center()
            .debug_selector(|| "sidebar-foot".into());
        for (ix, row) in rows.iter().enumerate() {
            match row {
                Row::Health | Row::Settings => foot = foot.child(row_el(ix, self, cx)),
                _ => list = list.child(row_el(ix, self, cx)),
            }
        }

        v_flex()
            .id("sidebar")
            // In the window's tab order: the toggle, the sidebar, then the content.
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
            .pt(px(BAR_HEIGHT))
            .pb(px(12.))
            .when(overlay, |s| s.absolute().top_0().left_0().shadow_lg())
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(BAR_HEIGHT))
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

    fn row(&self, ix: usize, row: Row, window: &Window, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let muted = theme.muted_foreground;
        let selected = matches!(row, Row::Place(p) if p == self.place)
            || matches!(row, Row::Place(Place::Workstream(i)) if self.agents.as_ref().and_then(|a| a.read(cx).workstream(cx)) == Some(self.snapshot.workstreams[i].id.as_str()));
        let focus = self.row_focus[ix]
            .clone()
            .tab_index(ix as isize)
            .tab_stop(true);
        let radius = if row == Row::Settings { 8. } else { 6. };
        let bound = match row {
            Row::Place(Place::Workstream(i)) => Some(self.snapshot.workstreams[i].id.clone()),
            _ => None,
        };
        let base = ui::nav_row(("sidebar-row", ix), &focus, selected, radius, window, cx)
            .debug_selector(move || format!("sidebar-row-{ix}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Row::Place(Place::Workstream(i)) = row
                    && this.snapshot.workstreams.get(i).map(|w| &w.id) != bound.as_ref()
                {
                    return;
                }
                this.choose(row, window, cx)
            }));
        let place = |name: &'static str, label: &'static str| {
            (
                icon(name, 16, muted).into_any_element(),
                SharedString::from(label),
            )
        };
        match row {
            Row::Place(Place::Workstreams) => base
                .mt(px(20.))
                .child(text(
                    12.,
                    500,
                    if selected { theme.foreground } else { muted },
                    "Workstreams",
                ))
                .into_any_element(),
            Row::Place(Place::Workstream(i)) => {
                let ws = &self.snapshot.workstreams[i];
                base.child(state_glyph(ws.state, cx))
                    .child(
                        text(13., 400, theme.sidebar_foreground, ws.title.clone())
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .into_any_element()
            }
            Row::Place(p) => {
                let (glyph, label) = match p {
                    Place::Inbox => place("inbox", "Inbox"),
                    Place::Agents => place("square-terminal", "Agents"),
                    Place::Pins => place("layout-grid", "Pins"),
                    _ => place("rotate-ccw-clock", "Activity"),
                };
                let count = (p == Place::Inbox && self.snapshot.inbox.needs_you > 0)
                    .then(|| self.snapshot.inbox.needs_you.to_string());
                base.child(glyph)
                    .child(text(13., 400, theme.sidebar_foreground, label).flex_1())
                    .when_some(count, |s, n| {
                        s.child(text(12., 600, states.needs_you.foreground.0, n).tabular())
                    })
                    .into_any_element()
            }
            Row::Health => base
                .flex_1()
                .child(icon("circle-dashed", 16, states.degraded.foreground.0))
                .child(
                    text(
                        12.,
                        400,
                        muted,
                        self.snapshot.health_line().unwrap_or_default(),
                    )
                    .min_w_0()
                    .truncate(),
                )
                .into_any_element(),
            Row::Settings => base
                .w(px(ROW_HEIGHT))
                .px_0()
                .ml_auto()
                .justify_center()
                .child(icon("settings", 16, muted))
                .into_any_element(),
        }
    }

    // ---- The window -------------------------------------------------------------------------

    /// The sidebar toggle, in the top bar: after the traffic lights on macOS, at the edge on Linux.
    fn toggle_button(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.toggle.clone().tab_index(1).tab_stop(true);
        // It sits on the sidebar while that shows, and on the content when it's hidden.
        let surface = if self.sidebar_visible(window) {
            States::current(cx).chrome.0
        } else {
            cx.theme().background
        };
        ui::icon_button("sidebar-toggle", "panel-left", &focus, surface, window, cx)
            .absolute()
            .top(px(12.))
            .left(px(TOGGLE_LEFT))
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
        let narrow = self.triage || Self::is_narrow(window);
        // Out of the layout (narrow, or hidden), the toggle sits on the content's first bar.
        let beside = !narrow && self.sidebar_visible(window);
        if let Some(activity) = &self.activity {
            activity.update(cx, |v, cx| {
                if v.after_toggle == beside {
                    v.after_toggle = !beside;
                    cx.notify();
                }
            });
        }
        self.inbox
            .update(cx, |inbox, cx| inbox.set_after_toggle(!beside, cx));
        let sidebar = self
            .sidebar_visible(window)
            .then(|| self.sidebar(narrow, window, cx));
        let content = div()
            .id("content")
            .tab_group()
            .tab_index(3)
            .tab_stop(false)
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(cx.theme().background)
            .when(self.place == Place::Inbox, |s| s.child(self.inbox.clone()))
            .children(self.agents.clone())
            .children(self.activity.clone())
            .children(self.pins.clone())
            .children(self.streams.clone())
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(BAR_HEIGHT))
                    .child(chrome::drag_area("content-bar", window, cx)),
            )
            .children(offline::pill(cx, offline::In::Main));
        let tools = self.tools(window, cx);

        let root = keys::tab_order(h_flex().id("shell"))
            .key_context(keys::SHELL)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::ask_key))
            .on_action(cx.listener(Self::show_palette))
            // A plain binding also fires on repeat. Inputs and terminals
            // keep their character events and the dialog owns its keys.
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
            .on_action(cx.listener(|s, _: &ToggleTriage, w, cx| {
                if s.place == Place::Inbox {
                    s.set_triage(!s.triage, w, cx);
                }
            }))
            .on_action(cx.listener(Self::dismiss))
            .on_action(
                cx.listener(|this, _: &GoInbox, window, cx| this.go(Place::Inbox, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &GoAgents, window, cx| this.go(Place::Agents, window, cx)),
            )
            .on_action(cx.listener(|this, _: &GoPins, window, cx| this.go(Place::Pins, window, cx)))
            .on_action(
                cx.listener(|this, _: &GoActivity, window, cx| {
                    this.go(Place::Activity, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &GoWorkstreams, window, cx| {
                this.go(Place::Workstreams, window, cx)
            }))
            .relative()
            .size_full()
            .window_text(cx)
            .bg(cx.theme().background);
        let root = if narrow {
            // Over the content, and a click outside closes it.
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
        let root = root.children(self.ask_panel(window, cx)).child(tools);
        if let Some(p) = &self.palette {
            return root.child(p.render(window, cx));
        }
        if self.focus_menu_open() {
            return root.children(self.focus_menu(window, cx));
        }
        root.children(crate::notifications::overlay(
            window,
            cx,
            if beside { SIDEBAR_WIDTH } else { 0. }
                + if self.place == Place::Inbox && !self.triage {
                    if narrow {
                        crate::inbox::list::NARROW_LIST_WIDTH
                    } else {
                        crate::inbox::list::LIST_WIDTH
                    }
                } else {
                    0.
                },
        ))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::model::{Bridge, BridgeHealth, Workstream, WorkstreamState};

    fn snapshot() -> Snapshot {
        let ws = |id: &str, state| Workstream {
            id: id.into(),
            title: id.to_uppercase(),
            state,
        };
        Snapshot {
            workstreams: vec![
                ws("a", WorkstreamState::NeedsYou),
                ws("b", WorkstreamState::Next),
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
        cx.simulate_resize(size(px(width), px(900.)));
        cx.update(|window, cx| shell.read(cx).focus.clone().focus(window, cx));
        cx.run_until_parked();
        (shell, cx)
    }

    /// The index of the sidebar row that has focus, if one has.
    fn focused_row(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Option<usize> {
        cx.update(|window, cx| {
            shell
                .read(cx)
                .row_focus
                .iter()
                .position(|f| f.is_focused(window))
        })
    }

    #[gpui::test]
    fn g_then_a_letter_goes_to_a_place(cx: &mut TestAppContext) {
        let (shell, cx) = open(1440., cx);
        for (keys, place) in [
            ("g a", Place::Agents),
            ("g p", Place::Pins),
            ("g v", Place::Activity),
            ("g w", Place::Workstreams),
            ("g i", Place::Inbox),
        ] {
            cx.simulate_keystrokes(keys);
            assert_eq!(cx.update(|_, cx| shell.read(cx).place()), place, "{keys}");
        }
    }

    #[gpui::test]
    fn the_sidebar_hides_and_comes_back(cx: &mut TestAppContext) {
        let (shell, cx) = open(1440., cx);
        let visible = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| shell.read(cx).sidebar_visible(window))
        };
        assert!(visible(cx));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-alt-s"
        } else {
            "ctrl-alt-s"
        });
        assert!(!visible(cx));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-alt-s"
        } else {
            "ctrl-alt-s"
        });
        assert!(visible(cx));
        // It comes back with focus on the place you're at, so the keys reach it.
        assert_eq!(focused_row(&shell, cx), Some(0));
    }

    #[gpui::test]
    fn narrow_the_sidebar_opens_over_the_content_and_escape_closes_it(cx: &mut TestAppContext) {
        let (shell, cx) = open(1024., cx);
        let visible = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| shell.read(cx).sidebar_visible(window))
        };
        assert!(!visible(cx), "hidden below 1360");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-alt-s"
        } else {
            "ctrl-alt-s"
        });
        assert!(visible(cx));
        cx.simulate_keystrokes("escape");
        assert!(!visible(cx));
        // Going somewhere from the open sidebar closes it too.
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-alt-s"
        } else {
            "ctrl-alt-s"
        });
        cx.simulate_keystrokes("down enter");
        assert!(!visible(cx));
        assert_eq!(cx.update(|_, cx| shell.read(cx).place()), Place::Agents);
    }

    #[gpui::test]
    fn narrowing_with_a_row_focused_leaves_the_keys_working(cx: &mut TestAppContext) {
        let (shell, cx) = open(1440., cx);
        cx.update(|window, cx| shell.read(cx).row_focus[1].clone().focus(window, cx));
        cx.run_until_parked();
        assert_eq!(focused_row(&shell, cx), Some(1));
        cx.simulate_resize(size(px(1024.), px(680.)));
        cx.run_until_parked();
        let visible = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| shell.read(cx).sidebar_visible(window))
        };
        assert!(!visible(cx));
        // The toggle's shortcut still reaches the shell, and brings the sidebar over the content.
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-alt-s"
        } else {
            "ctrl-alt-s"
        });
        assert!(visible(cx));
        cx.simulate_keystrokes("escape");
        assert!(!visible(cx));
        // Tab reaches a control: the toggle, the one drawn.
        cx.simulate_keystrokes("tab");
        assert!(cx.update(|window, cx| shell.read(cx).toggle.is_focused(window)));
        // And g a goes to Agents.
        cx.simulate_keystrokes("g a");
        assert_eq!(cx.update(|_, cx| shell.read(cx).place()), Place::Agents);
    }

    /// `n` workstreams, with a source behind so the health line shows.
    fn with_workstreams(n: usize) -> Snapshot {
        Snapshot {
            workstreams: (0..n)
                .map(|i| Workstream {
                    id: format!("w{i}"),
                    title: format!("Workstream {i}"),
                    state: WorkstreamState::Next,
                })
                .collect(),
            ..snapshot()
        }
    }

    /// Where sidebar row `ix` was drawn. (A selector must live for the test: each is leaked.)
    fn row_bounds(cx: &mut VisualTestContext, ix: usize) -> Option<gpui::Bounds<gpui::Pixels>> {
        cx.debug_bounds(format!("sidebar-row-{ix}").leak())
    }

    fn sized(
        snapshot: Snapshot,
        width: f32,
        height: f32,
        cx: &mut TestAppContext,
    ) -> (Entity<Shell>, &mut VisualTestContext) {
        let (shell, cx) = open(width, cx);
        cx.update(|_, cx| shell.update(cx, |shell, cx| shell.set_snapshot(snapshot, cx)));
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        (shell, cx)
    }

    #[gpui::test]
    fn with_many_workstreams_the_foot_stays_in_the_window(cx: &mut TestAppContext) {
        let (shell, cx) = sized(with_workstreams(18), 1440., 680., cx);
        let rows = cx.update(|_, cx| shell.read(cx).rows());
        assert!(rows.contains(&Row::Health));
        let foot = cx.debug_bounds("sidebar-foot").expect("the foot");
        assert_eq!(foot.size.height, px(ROW_HEIGHT));
        assert_eq!(foot.bottom(), px(680. - 12.));
        // Health and Settings are in it, drawn.
        for ix in [rows.len() - 2, rows.len() - 1] {
            let row = row_bounds(cx, ix).unwrap();
            assert!(foot.contains(&row.center()), "row {ix}");
        }
    }

    #[gpui::test]
    fn a_row_that_takes_the_focus_scrolls_into_view(cx: &mut TestAppContext) {
        let (shell, cx) = sized(with_workstreams(18), 1440., 680., cx);
        let last = 4 + 18;
        let row = |cx: &mut VisualTestContext| row_bounds(cx, last);
        let foot = cx.debug_bounds("sidebar-foot").unwrap();
        assert!(
            row(cx).unwrap().top() >= foot.top(),
            "below the fold at first"
        );
        cx.update(|window, cx| shell.read(cx).row_focus[last].clone().focus(window, cx));
        cx.run_until_parked();
        let shown = row(cx).unwrap();
        assert!(shown.top() >= px(BAR_HEIGHT), "{shown:?}");
        assert!(shown.bottom() <= foot.top(), "{shown:?} {foot:?}");
        // Up walks back, and the rows follow.
        cx.update(|window, cx| shell.read(cx).row_focus[0].clone().focus(window, cx));
        cx.run_until_parked();
        let first = cx.debug_bounds("sidebar-row-0").unwrap();
        assert_eq!(first.top(), px(BAR_HEIGHT));
    }

    #[gpui::test]
    fn the_wheel_scrolls_the_rows_between_head_and_foot(cx: &mut TestAppContext) {
        let (_, cx) = sized(with_workstreams(18), 1440., 680., cx);
        let foot = cx.debug_bounds("sidebar-foot").unwrap();
        assert_eq!(foot.bottom(), px(680. - 12.));
        let at = cx.debug_bounds("sidebar-row-6").unwrap().center();
        cx.simulate_event(gpui::ScrollEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-2000.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let last = row_bounds(cx, 4 + 18).unwrap();
        assert_eq!(last.bottom(), foot.top());
        assert_eq!(
            cx.debug_bounds("sidebar-foot").unwrap(),
            foot,
            "the foot stays put"
        );
    }

    /// With the sidebar out of the layout, the Inbox's title starts past the toggle: narrow,
    /// and hidden at full width.
    #[gpui::test]
    fn the_title_starts_past_the_toggle_with_the_sidebar_away(cx: &mut TestAppContext) {
        let (shell, cx) = open(1024., cx);
        let title = cx.debug_bounds("inbox-title").expect("the title");
        let toggle = cx.debug_bounds("sidebar-toggle").expect("the toggle");
        assert!(
            title.left() >= toggle.right() + px(16.),
            "narrow: {title:?} past {toggle:?}"
        );
        assert_eq!(title.left(), px(PAST_TOGGLE));

        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        let beside = cx.debug_bounds("inbox-title").unwrap();
        assert_eq!(beside.left(), px(SIDEBAR_WIDTH + 20.), "beside the sidebar");
        shell.update_in(cx, |shell, window, cx| {
            shell.toggle_sidebar(&ToggleSidebar, window, cx)
        });
        cx.run_until_parked();
        let hidden = cx.debug_bounds("inbox-title").unwrap();
        assert_eq!(hidden.left(), px(PAST_TOGGLE), "hidden at full width");
    }

    #[gpui::test]
    fn the_breakpoint_is_1360(cx: &mut TestAppContext) {
        let (_, cx) = open(1360., cx);
        assert!(!cx.update(|window, _| Shell::is_narrow(window)));
        cx.simulate_resize(size(px(1359.), px(900.)));
        assert!(cx.update(|window, _| Shell::is_narrow(window)));
    }

    #[gpui::test]
    fn up_and_down_walk_the_sidebar_and_enter_chooses(cx: &mut TestAppContext) {
        let (shell, cx) = open(1440., cx);
        cx.update(|window, cx| shell.read(cx).row_focus[0].clone().focus(window, cx));
        cx.simulate_keystrokes("up");
        assert_eq!(focused_row(&shell, cx), Some(0), "stays at the top");
        cx.simulate_keystrokes("down down");
        assert_eq!(focused_row(&shell, cx), Some(2));
        cx.simulate_keystrokes("enter");
        assert_eq!(cx.update(|_, cx| shell.read(cx).place()), Place::Pins);
        // Workstreams' head, then each workstream.
        cx.simulate_keystrokes("down down down space");
        assert_eq!(
            cx.update(|_, cx| shell.read(cx).place()),
            Place::Workstream(0)
        );
        let last = cx.update(|_, cx| shell.read(cx).rows().len() - 1);
        cx.simulate_keystrokes("down down down down down down");
        assert_eq!(focused_row(&shell, cx), Some(last), "stops at the bottom");
    }

    #[gpui::test]
    fn tab_goes_toggle_then_every_row_in_order(cx: &mut TestAppContext) {
        let (shell, cx) = open(1440., cx);
        cx.simulate_keystrokes("tab");
        assert!(
            cx.update(|window, cx| shell.read(cx).toggle.is_focused(window)),
            "the toggle first"
        );
        let rows = cx.update(|_, cx| shell.read(cx).rows());
        assert_eq!(
            rows.len(),
            9,
            "five places, two workstreams, health, Settings: {rows:?}"
        );
        assert_eq!(rows[7], Row::Health);
        for ix in 0..rows.len() {
            cx.simulate_keystrokes("tab");
            assert_eq!(focused_row(&shell, cx), Some(ix), "tab {}", ix + 2);
        }
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(focused_row(&shell, cx), Some(rows.len() - 2));
    }

    #[gpui::test]
    fn the_health_row_goes_when_every_source_is_fresh(cx: &mut TestAppContext) {
        let (shell, cx) = open(1440., cx);
        cx.update(|_, cx| {
            shell.update(cx, |shell, cx| {
                let mut fresh = snapshot();
                fresh.bridges[0].health = BridgeHealth::Ok;
                shell.set_snapshot(fresh, cx);
                assert!(!shell.rows().contains(&Row::Health));
                assert_eq!(shell.row_focus.len(), shell.rows().len());
            })
        });
    }
}
