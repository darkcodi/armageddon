//! The Settings window (frames `bridges-empty`, and the nav of `settings-*`): its own window, with
//! the same sidebar as the main one carrying Settings' pages. Pages are empty until their items;
//! Bridges with no bridge shows its empty state.

use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::api::store::{self, Store};
use crate::keys::{self, Choose, NextRow, PreviousRow};
use crate::model::{BridgeHealth, Snapshot};
use crate::shell::{BAR_HEIGHT, SIDEBAR_WIDTH};
use crate::theme::States;
use crate::ui::{self, StyledExt as _, dot, glyph_box, icon, text};
use crate::{chrome, offline};

/// A page of Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Bridges,
    /// One bridge, by its index in the snapshot.
    Bridge(usize),
    Autonomy,
    Rules,
    Attention,
    Agents,
    Appearance,
    General,
}

impl Page {
    /// The pages after Bridges, in the nav's order, with their icons.
    const REST: [(Page, &'static str, &'static str); 6] = [
        (Page::Autonomy, "shield-check", "Autonomy"),
        (Page::Rules, "list-checks", "Rules and memory"),
        (Page::Attention, "bell", "Attention"),
        (Page::Agents, "square-terminal", "Agents"),
        (Page::Appearance, "sun-moon", "Appearance"),
        (Page::General, "settings", "General"),
    ];

    pub fn title(self, snapshot: &Snapshot) -> SharedString {
        match self {
            Page::Bridges => "Bridges".into(),
            Page::Bridge(ix) => snapshot
                .bridges
                .get(ix)
                .map(|b| b.display_name())
                .unwrap_or_default()
                .into(),
            other => Page::REST
                .iter()
                .find(|(p, ..)| *p == other)
                .map(|(.., t)| *t)
                .unwrap_or_default()
                .into(),
        }
    }
}

pub struct SettingsWindow {
    /// What the window was opened with; the daemon's state, once the store has any, is laid
    /// over it.
    base: Snapshot,
    snapshot: Snapshot,
    page: Page,
    focus: FocusHandle,
    /// One per nav row, in `pages()` order.
    row_focus: Vec<FocusHandle>,
    /// The nav's scrolled rows.
    scroll: ScrollHandle,
    /// The row last scrolled into view because it took the focus.
    revealed: Option<usize>,
}

impl SettingsWindow {
    pub fn new(
        snapshot: Snapshot,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = Store::global(cx);
        if let Some(store) = &store {
            cx.observe_in(store, window, |this, store, window, cx| {
                let snapshot = store.read(cx).snapshot(&this.base);
                this.set_snapshot(snapshot, window, cx);
            })
            .detach();
        }
        let shown = match &store {
            Some(store) => store.read(cx).snapshot(&snapshot),
            None => snapshot.clone(),
        };
        let mut this = Self {
            base: snapshot,
            snapshot: shown,
            page,
            focus: cx.focus_handle(),
            row_focus: Vec::new(),
            scroll: ScrollHandle::new(),
            revealed: None,
        };
        this.row_focus = this.pages().iter().map(|_| cx.focus_handle()).collect();
        this
    }

    pub fn page(&self) -> Page {
        self.page
    }

    /// Shows `snapshot`'s bridges. The nav's rows follow, each keeping its focus handle; a
    /// bridge's page that is gone shows Bridges, and the focus on a row that is gone moves to
    /// Bridges' row.
    pub fn set_snapshot(
        &mut self,
        snapshot: Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (before, after) = (self.snapshot.bridges.len(), snapshot.bridges.len());
        self.snapshot = snapshot;
        if before != after {
            let focused = self.row_focus.iter().position(|f| f.is_focused(window));
            let rest = self.row_focus.split_off(1 + before);
            if after < before {
                self.row_focus.truncate(1 + after);
            } else {
                self.row_focus.resize_with(1 + after, || cx.focus_handle());
            }
            self.row_focus.extend(rest);
            if focused.is_some_and(|ix| ix > after && ix <= before) {
                self.row_focus[0].focus(window, cx);
            }
        }
        if let Page::Bridge(ix) = self.page
            && ix >= after
        {
            self.page = Page::Bridges;
        }
        cx.notify();
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        if let Some(ix) = self.pages().iter().position(|p| *p == page) {
            self.row_focus[ix].focus(window, cx);
        }
        cx.notify();
    }

    /// The nav's pages, top to bottom.
    pub fn pages(&self) -> Vec<Page> {
        let mut pages = vec![Page::Bridges];
        pages.extend((0..self.snapshot.bridges.len()).map(Page::Bridge));
        pages.extend(Page::REST.iter().map(|(p, ..)| *p));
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
            self.show(pages[ix], window, cx);
        }
    }

    fn nav(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drag = chrome::drag_area("settings-sidebar-bar", window, cx);
        let cx: &Context<Self> = cx;
        let states = States::current(cx);
        let (chrome_bg, border) = (states.chrome.0, states.border_subtle.0);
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
            .pb(px(12.))
            .children(pages.iter().enumerate().map(|(ix, page)| {
                let row = self.row(ix, *page, window, cx);
                if ix == rest_from {
                    div().mt(px(20.)).child(row).into_any_element()
                } else {
                    row
                }
            }));
        v_flex()
            .id("settings-nav")
            // In the window's tab order: the nav, then the page.
            .tab_group()
            .tab_index(0)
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
        let states = States::current(cx);
        let muted = theme.muted_foreground;
        let selected = page == self.page;
        let focus = self.row_focus[ix]
            .clone()
            .tab_index(ix as isize)
            .tab_stop(true);
        let row = ui::nav_row(("settings-row", ix), &focus, selected, 6., window, cx)
            .debug_selector(move || format!("settings-row-{ix}"))
            .on_click(cx.listener(move |this, _, window, cx| this.show(page, window, cx)));
        let label = |s: SharedString| {
            text(13., 400, theme.sidebar_foreground, s)
                .flex_1()
                .min_w_0()
                .truncate()
        };
        match page {
            Page::Bridges => row
                .child(icon("cable", 16, muted))
                .child(label("Bridges".into()))
                .into_any_element(),
            Page::Bridge(i) => {
                let bridge = &self.snapshot.bridges[i];
                let glyph = match bridge.health {
                    BridgeHealth::Ok => None,
                    BridgeHealth::Behind => Some(
                        icon("circle-dashed", 14, states.degraded.foreground.0).into_any_element(),
                    ),
                    BridgeHealth::NeedsSettings => {
                        Some(dot(states.needs_you.solid.0).into_any_element())
                    }
                    BridgeHealth::Failed => {
                        Some(icon("circle-x", 14, states.failed.foreground.0).into_any_element())
                    }
                };
                row.pl(px(32.))
                    .child(label(bridge.display_name().into()))
                    .when_some(glyph, |s, g| s.child(glyph_box().child(g)))
                    .into_any_element()
            }
            other => {
                let (_, name, title) = Page::REST
                    .iter()
                    .find(|(p, ..)| *p == other)
                    .copied()
                    .unwrap_or(Page::REST[0]);
                row.child(icon(name, 16, muted))
                    .child(label(title.into()))
                    .into_any_element()
            }
        }
    }

    fn content(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drag = chrome::drag_area("settings-content-bar", window, cx);
        let left = column_left(window);
        let theme = cx.theme();
        let body = match self.page {
            // An empty list means none only once the bridges are known.
            Page::Bridges
                if self.snapshot.bridges.is_empty()
                    && Store::global(cx).is_none_or(|store| store.read(cx).knows_bridges()) =>
            {
                Some(no_bridges(cx).into_any_element())
            }
            _ => None,
        };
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
                    .h(px(BAR_HEIGHT))
                    .flex_none()
                    // Settings' pages are a 680 px column, centred, and the title starts it.
                    .pl(px(left))
                    .pr(px(140.))
                    .child(drag)
                    .child(text(
                        15.,
                        600,
                        theme.foreground,
                        self.page.title(&self.snapshot),
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    // The empty state sits a bar's height above the middle, as in the mock.
                    .pb(px(BAR_HEIGHT))
                    .children(body),
            )
            .children(offline::pill(cx))
    }
}

/// Where Settings' 680 px column starts in the content pane (the mock's `calc(50% - 340px)`).
fn column_left(window: &Window) -> f32 {
    column_left_at(f32::from(window.viewport_size().width))
}

fn column_left_at(window_width: f32) -> f32 {
    ((window_width - SIDEBAR_WIDTH) / 2. - COLUMN_WIDTH / 2.).max(20.)
}

/// The width of a Settings page's column.
pub const COLUMN_WIDTH: f32 = 680.;

/// Bridges with none yet (frame `bridges-empty`).
fn no_bridges(cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let subtle = States::current(cx).foreground_subtle.0;
    v_flex()
        .items_center()
        .gap(px(4.))
        .child(icon("cable", 28, subtle).mb(px(12.)))
        .child(text(15., 600, theme.foreground, "No bridges yet"))
        .child(
            text(
                13.,
                400,
                theme.muted_foreground,
                "A bridge connects Armageddon to one place where your work arrives, like Slack or Jira",
            )
            .max_w(px(360.))
            .text_center(),
        )
        .child(
            div().mt(px(16.)).child(
                ui::button(
                    "add-bridge",
                    "Add bridge",
                    ui::ButtonKind::Primary,
                    ui::ButtonHeight::Main,
                    store::acting("add-bridge", cx),
                    cx,
                ),
            ),
        )
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reveal_focus(window);
        let nav = self.nav(window, cx).into_any_element();
        let content = self.content(window, cx).into_any_element();
        let controls = chrome::draws_controls(window).then(|| {
            div()
                .absolute()
                .top(px(12.))
                .right(px(12.))
                .child(chrome::window_controls(cx))
        });
        keys::tab_order(h_flex().id("settings"))
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .window_text(cx)
            .bg(cx.theme().background)
            .child(nav)
            .child(content)
            .children(controls)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};

    use super::*;
    use crate::model::Bridge;

    fn open<'a>(
        bridges: &[(&str, BridgeHealth)],
        cx: &'a mut TestAppContext,
    ) -> (Entity<SettingsWindow>, &'a mut VisualTestContext) {
        let api: Vec<_> = bridges
            .iter()
            .map(|(n, h)| crate::bridges::sample(n, *h))
            .collect();
        let snapshot = Snapshot {
            bridges: api.iter().map(Bridge::from_api).collect(),
            ..Snapshot::default()
        };
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            keys::bind(cx);
            // As the app draws a fixture: everything acts, no daemon.
            let api = crate::fixture::Api {
                bridges: api,
                coverage: None,
            };
            let now = "2026-12-15T11:24:00Z".parse().unwrap();
            let store = cx.new(|_| Store::fixture(api, now));
            cx.set_global(crate::api::store::StoreHandle(store));
        });
        let (view, cx) = cx
            .add_window_view(|window, cx| SettingsWindow::new(snapshot, Page::Bridges, window, cx));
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
            cx.update(|_, cx| view.read(cx).pages()[general]),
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
                ("slack", BridgeHealth::Ok),
                ("gitlab", BridgeHealth::Behind),
            ],
            cx,
        );
        let pages = cx.update(|_, cx| view.read(cx).pages());
        use Page::*;
        assert_eq!(
            pages,
            [
                Bridges,
                Bridge(0),
                Bridge(1),
                Autonomy,
                Rules,
                Attention,
                Agents,
                Appearance,
                General
            ]
        );
        let snapshot = cx.update(|_, cx| view.read(cx).snapshot.clone());
        let titles: Vec<_> = pages
            .iter()
            .map(|p| p.title(&snapshot).to_string())
            .collect();
        assert_eq!(
            titles,
            [
                "Bridges",
                "Slack",
                "GitLab",
                "Autonomy",
                "Rules and memory",
                "Attention",
                "Agents",
                "Appearance",
                "General"
            ]
        );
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
        cx.simulate_keystrokes("down down enter");
        assert_eq!(cx.update(|_, cx| view.read(cx).page()), Page::Rules);
        cx.simulate_keystrokes("tab tab");
        assert_eq!(focused(cx), Some(4));
        cx.simulate_keystrokes("up space");
        assert_eq!(cx.update(|_, cx| view.read(cx).page()), Page::Attention);
    }

    #[gpui::test]
    fn a_bridge_that_goes_takes_its_row_and_leaves_the_focus_on_bridges(cx: &mut TestAppContext) {
        let (view, cx) = open(
            &[("slack", BridgeHealth::Ok), ("jira", BridgeHealth::Behind)],
            cx,
        );
        cx.update(|window, cx| view.update(cx, |v, cx| v.show(Page::Bridge(1), window, cx)));
        let autonomy = cx.update(|_, cx| view.read(cx).row_focus[3].clone());
        let slack_only = Snapshot {
            bridges: vec![Bridge::from_api(&crate::bridges::sample(
                "slack",
                BridgeHealth::Ok,
            ))],
            ..Snapshot::default()
        };
        cx.update(|window, cx| view.update(cx, |v, cx| v.set_snapshot(slack_only, window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.page(), Page::Bridges);
            assert_eq!(view.row_focus.len(), view.pages().len());
            assert!(
                view.row_focus[0].is_focused(window),
                "Bridges' row has the focus"
            );
            assert_eq!(
                view.row_focus[2], autonomy,
                "the rows after keep their handles"
            );
        });
        // The keys still work: down goes to slack's row.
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
        // Bridges with none: the page's one control, Add bridge.
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), None);
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), Some(0));
    }

    #[test]
    fn the_title_column_is_centred_and_never_under_20() {
        // 1440 wide: (1440 - 240) / 2 - 340 = 260, as in frame bridges-empty.
        assert_eq!(column_left_at(1440.), 260.);
        assert_eq!(column_left_at(1024.), 52.);
        assert_eq!(column_left_at(900.), 20.);
    }
}
