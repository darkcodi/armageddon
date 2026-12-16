//! The Settings window (frames `bridges-empty`, and the nav of `settings-*`): its own window, with
//! the same sidebar as the main one carrying Settings' pages. Pages are empty until their items;
//! Bridges with no bridge shows its empty state.

use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::chrome;
use crate::keys::{self, Choose, NextRow, PreviousRow};
use crate::model::{BridgeHealth, Snapshot};
use crate::shell::{BAR_HEIGHT, ROW_HEIGHT, SIDEBAR_WIDTH};
use crate::theme::States;
use crate::ui::{StyledExt as _, dot, glyph_box, icon, text};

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
    snapshot: Snapshot,
    page: Page,
    focus: FocusHandle,
    /// One per nav row, in `pages()` order.
    row_focus: Vec<FocusHandle>,
}

impl SettingsWindow {
    pub fn new(snapshot: Snapshot, page: Page, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            snapshot,
            page,
            focus: cx.focus_handle(),
            row_focus: Vec::new(),
        };
        this.row_focus = this.pages().iter().map(|_| cx.focus_handle()).collect();
        this
    }

    pub fn page(&self) -> Page {
        self.page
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
        let rows = |range: std::ops::Range<usize>| {
            v_flex().children(range.map(|ix| self.row(ix, pages[ix], cx)))
        };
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
            .px(px(10.))
            .pb(px(12.))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(BAR_HEIGHT))
                    .child(drag),
            )
            .child(rows(0..rest_from))
            .child(rows(rest_from..pages.len()).mt(px(20.)))
    }

    fn row(&self, ix: usize, page: Page, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let muted = theme.muted_foreground;
        let selected = page == self.page;
        let row = div()
            .id(("settings-row", ix))
            .track_focus(
                &self.row_focus[ix]
                    .clone()
                    .tab_index(ix as isize)
                    .tab_stop(true),
            )
            .h(px(ROW_HEIGHT))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .rounded(px(6.))
            .when(selected, |s| s.bg(theme.sidebar_primary))
            .when(!selected, |s| s.hover(|s| s.bg(theme.sidebar_accent)))
            .focus_ring(cx)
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
            Page::Bridges if self.snapshot.bridges.is_empty() => {
                Some(no_bridges(cx).into_any_element())
            }
            _ => None,
        };
        v_flex()
            .id("settings-content")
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
                // A card's and a page's main button is 32 tall (DESIGN): the library's sizes are in
                // rem, and our rem is 13 px.
                Button::new("add-bridge").label("Add bridge").primary().h(px(32.)).px(px(16.)),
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
            .font_family(crate::assets::SANS)
            .text_size(px(13.))
            .text_color(cx.theme().foreground)
            .bg(cx.theme().background)
            .child(nav)
            .child(content)
            .children(controls)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, TestAppContext, VisualTestContext};

    use super::*;
    use crate::model::Bridge;

    fn open<'a>(
        bridges: &[(&str, BridgeHealth)],
        cx: &'a mut TestAppContext,
    ) -> (Entity<SettingsWindow>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            keys::bind(cx);
        });
        let snapshot = Snapshot {
            bridges: bridges
                .iter()
                .map(|(n, h)| Bridge {
                    name: n.to_string(),
                    health: *h,
                })
                .collect(),
            ..Snapshot::default()
        };
        let (view, cx) =
            cx.add_window_view(|_, cx| SettingsWindow::new(snapshot, Page::Bridges, cx));
        cx.update(|window, cx| view.read(cx).focus.clone().focus(window, cx));
        cx.run_until_parked();
        (view, cx)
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
