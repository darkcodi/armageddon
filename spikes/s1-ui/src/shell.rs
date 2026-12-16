//! The main window: sidebar, Inbox list (a virtual list), the card, the tools
//! and, on Linux, drawn window controls (frames `inbox` and `inbox-linux`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, ClickEvent, Context, FontFeatures, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, MouseMoveEvent, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, point, prelude::FluentBuilder as _,
    px, size, svg,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{
    ActiveTheme as _, InteractiveElementExt as _, VirtualListScrollHandle, h_flex, v_flex,
    v_virtual_list,
};

use crate::assets::icon_path;
use crate::fixture::{self, Row, WsState};
use crate::frames::Meter;
use crate::theme::States;
use crate::{Bench, Show, dialog, feed, settings};

/// Every icon name the screens draw, checked by a test in `assets`.
#[cfg_attr(not(test), allow(dead_code))]
pub const ICONS: &[&str] = &[
    "panel-left",
    "inbox",
    "square-terminal",
    "layout-grid",
    "rotate-ccw-clock",
    "settings",
    "ws-doing",
    "clock",
    "circle",
    "circle-dashed",
    "moon",
    "search",
    "message-circle",
    "minus",
    "square",
    "x",
    "list-filter",
    "ellipsis",
    "chevron-right",
    "cable",
    "shield-check",
    "list-checks",
    "bell",
    "sun-moon",
    "app-mark",
];

const SIDEBAR_W: f32 = 240.;
const LIST_W: f32 = 360.;
const BAR_H: f32 = 52.;

/// Rows the list starts with in a benchmark, so layout does real work.
const BENCH_ROWS: usize = 10_000;

pub struct Shell {
    show: Show,
    rows: Vec<Row>,
    row_sizes: Rc<Vec<gpui::Size<Pixels>>>,
    selected: usize,
    scroll: VirtualListScrollHandle,
    bench: Option<BenchRun>,
    /// Set while the left button is down on empty bar space: moving then
    /// moves the window (as gpui-component's TitleBar does).
    should_move: bool,
}

struct BenchRun {
    bench: Bench,
    meter: Meter,
    ends: Instant,
    /// Filled by the canvas painted last in each frame.
    painted: Rc<RefCell<Vec<Duration>>>,
}

impl Shell {
    pub fn new(
        show: Show,
        bench: Option<Bench>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut rows = fixture::rows();
        if bench.is_some() {
            rows.extend((0..BENCH_ROWS).map(|i| {
                let push = feed::push(i as u64);
                Row::Card {
                    title: push.data.title,
                    sub: push.data.meta,
                    age: "6 min".into(),
                }
            }));
        }
        let mut this = Self {
            show,
            row_sizes: Rc::new(Vec::new()),
            rows,
            selected: fixture::SELECTED,
            scroll: VirtualListScrollHandle::new(),
            bench: None,
            should_move: false,
        };
        this.measure_rows();
        if let Some(bench) = bench {
            this.start_bench(bench, window, cx);
        }
        if show == Show::Dialog {
            // After the first frame, so Root has mounted its dialog layer.
            cx.on_next_frame(window, |_, window, cx| dialog::open(window, cx));
        }
        this
    }

    fn measure_rows(&mut self) {
        let sizes = self
            .rows
            .iter()
            .map(|row| {
                let h = match row {
                    Row::Countdown { .. } => 72.,
                    Row::Group(_) => 36.,
                    Row::Card { .. } => 52.,
                };
                size(px(LIST_W), px(h))
            })
            .collect();
        self.row_sizes = Rc::new(sizes);
    }

    /// S4: the feed's reader thread fills a bounded channel; this task drains
    /// everything waiting, applies it, and notifies once per drain.
    fn start_bench(&mut self, bench: Bench, window: &mut Window, cx: &mut Context<Self>) {
        let rx = match feed::start(bench.rate, Duration::from_secs(bench.seconds)) {
            Ok(rx) => rx,
            Err(e) => {
                eprintln!("s1: feed failed to start: {e:#}");
                return;
            }
        };
        self.bench = Some(BenchRun {
            bench,
            meter: Meter::default(),
            ends: Instant::now() + Duration::from_secs(bench.seconds),
            painted: Rc::default(),
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = rx.recv_async().await {
                let mut batch = vec![first];
                batch.extend(rx.try_iter());
                let applied = this.update(cx, |shell, cx| {
                    shell.apply(batch);
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply(&mut self, cards: Vec<feed::Card>) {
        let now = feed::now_us();
        // Newest first, under the first group, as a new card would arrive.
        for card in cards {
            if let Some(run) = &mut self.bench {
                run.meter.latency(now.saturating_sub(card.sent_us));
            }
            self.rows.insert(
                2,
                Row::Card {
                    title: card.title,
                    sub: card.meta,
                    age: "now".into(),
                },
            );
        }
        self.rows.truncate(BENCH_ROWS + 64);
        self.measure_rows();
    }

    fn tick_bench(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = &mut self.bench else { return };
        let now = Instant::now();
        if now >= run.ends {
            for took in run.painted.borrow().iter() {
                run.meter.work_took(*took);
            }
            let report = run.meter.report(run.bench.refresh_hz);
            let json = serde_json::json!({
                "rate": run.bench.rate,
                "seconds": run.bench.seconds,
                "scroll": run.bench.scroll,
                "rows": self.rows.len(),
                "report": report,
            });
            println!("{json}");
            self.bench = None;
            cx.quit();
            return;
        }
        run.meter.frame(now);
        if run.bench.scroll {
            // Keep the list moving: 4 px a frame, back to the top every 4,000 px.
            let y = self.scroll.offset().y - px(4.);
            let y = if y < px(-4000.) { px(0.) } else { y };
            self.scroll.set_offset(point(px(0.), y));
        }
        window.request_animation_frame();
    }

    // ---- Window moving and controls ---------------------------------------------------------

    /// Empty bar space: drag moves the window, double click maximises, and on
    /// Linux a right click opens the window menu.
    fn drag_area(&self, id: &'static str, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| {
                    this.should_move = !window.default_prevented();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.should_move = false),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
                if event.pressed_button != Some(MouseButton::Left) {
                    this.should_move = false;
                } else if this.should_move {
                    this.should_move = false;
                    window.start_window_move();
                }
            }))
            .on_double_click(|_, window, _| {
                if cfg!(target_os = "macos") {
                    window.titlebar_double_click();
                } else {
                    window.zoom_window();
                }
            })
            .when(cfg!(target_os = "linux"), |this| {
                this.on_mouse_down(MouseButton::Right, |event, window, _| {
                    window.show_window_menu(event.position)
                })
            })
    }

    /// Minimise, maximise and close as 24 px circles after the tools (frame
    /// `inbox-linux`). Only when the window really draws its own frame.
    fn window_controls(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        // Spike only: S1_CONTROLS=always draws them under server-side
        // decorations too, to compare with frame inbox-linux on a compositor
        // that refuses client-side ones (Olo's Agent Screens do).
        let forced = std::env::var("S1_CONTROLS").as_deref() == Ok("always");
        if !cfg!(target_os = "linux")
            || !forced
                && !matches!(
                    window.window_decorations(),
                    gpui::Decorations::Client { .. }
                )
        {
            return None;
        }
        let theme = cx.theme();
        let control = |id: &'static str, icon: &str, action: fn(&mut Window)| {
            div()
                .id(id)
                .size(px(24.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.secondary)
                .hover(|s| s.bg(theme.secondary_hover))
                .active(|s| s.bg(theme.secondary_active))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    action(window);
                })
                .child(icon_el(icon, 12, theme.muted_foreground))
        };
        Some(
            h_flex()
                .gap(px(4.))
                .ml(px(12.))
                .child(control("minimize", "minus", |w| w.minimize_window()))
                .child(control("maximize", "square", |w| w.zoom_window()))
                .child(control("close", "x", |w| w.remove_window()))
                .into_any_element(),
        )
    }

    // ---- Sidebar ----------------------------------------------------------------------------

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let drag = self.drag_area("sidebar-bar", cx);
        let settings_button = div()
            .id("open-settings")
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.show = Show::Settings;
                cx.notify();
            }));
        let theme = cx.theme();
        let states = States::current(cx);
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let place = |icon: &str, label: &str, selected: bool, count: Option<&str>| {
            h_flex()
                .h(px(28.))
                .mx(px(10.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(6.))
                .when(selected, |s| s.bg(theme.sidebar_primary))
                .child(icon_el(icon, 16, muted))
                .child(text(13., 400, fg, label).flex_1())
                .when_some(count, |s, c| {
                    s.child(text(12., 600, states.needs_you.foreground.0, c).tabular())
                })
        };
        let workstream = |state: WsState, name: &str| {
            let glyph = match state {
                WsState::NeedsYou => div()
                    .size(px(8.))
                    .rounded_full()
                    .bg(states.needs_you.solid.0)
                    .into_any_element(),
                WsState::Doing => icon_el("ws-doing", 16, muted).into_any_element(),
                WsState::Waiting => icon_el("clock", 16, muted).into_any_element(),
                WsState::Next => icon_el("circle", 16, muted).into_any_element(),
            };
            h_flex()
                .h(px(28.))
                .mx(px(10.))
                .px(px(8.))
                .gap(px(8.))
                .child(
                    div()
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(glyph),
                )
                .child(text(13., 400, fg, name).flex_1().min_w_0().truncate())
        };

        v_flex()
            .w(px(SIDEBAR_W))
            .h_full()
            .flex_none()
            .bg(states.chrome.0)
            .border_r_1()
            .border_color(states.border_subtle.0)
            .child(
                h_flex()
                    .relative()
                    .h(px(BAR_H))
                    .px(px(18.))
                    .child(drag)
                    // On macOS the traffic lights sit here and the toggle follows them.
                    .when(cfg!(target_os = "macos"), |s| s.pl(px(80.)))
                    .child(icon_el("panel-left", 16, muted)),
            )
            .child(place(
                "inbox",
                "Inbox",
                self.show != Show::Settings,
                Some("8"),
            ))
            .child(place("square-terminal", "Agents", false, None))
            .child(place("layout-grid", "Pins", false, None))
            .child(place("rotate-ccw-clock", "Activity", false, None))
            .child(
                div()
                    .mt(px(20.))
                    .px(px(18.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .child(text(12., 500, muted, "Workstreams")),
            )
            .children(
                fixture::WORKSTREAMS
                    .iter()
                    .map(|(state, name)| workstream(*state, name)),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .h(px(BAR_H))
                    .px(px(18.))
                    .gap(px(8.))
                    .child(icon_el("circle-dashed", 16, states.degraded.foreground.0))
                    .child(
                        text(12., 400, muted, "GitLab and Splunk are behind")
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(settings_button.child(icon_el("settings", 16, muted))),
            )
    }

    // ---- Inbox list -------------------------------------------------------------------------

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let drag = self.drag_area("list-bar", cx);
        let list = v_virtual_list(
            cx.entity(),
            "inbox-list",
            self.row_sizes.clone(),
            |this, range, _, cx| range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>(),
        )
        .track_scroll(&self.scroll)
        .flex_1();
        let theme = cx.theme();
        v_flex()
            .w(px(LIST_W))
            .h_full()
            .flex_none()
            .bg(theme.background)
            .border_r_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .relative()
                    .h(px(BAR_H))
                    .px(px(20.))
                    .justify_between()
                    .child(drag)
                    .child(text(15., 600, theme.foreground, "Inbox"))
                    .child(icon_el("list-filter", 16, theme.muted_foreground)),
            )
            .child(list)
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let select = cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.selected = ix;
            cx.notify();
        });
        let theme = cx.theme();
        let states = States::current(cx);
        let Some(row) = self.rows.get(ix) else {
            return div().into_any_element();
        };
        match row {
            Row::Group(name) => div()
                .h(px(36.))
                .px(px(20.))
                .pb(px(4.))
                .flex()
                .items_end()
                .child(text(12., 500, theme.muted_foreground, name.clone()))
                .into_any_element(),
            Row::Card { title, sub, age } => div()
                .w_full()
                .px(px(8.))
                .child(
                    v_flex()
                        .id(("row", ix))
                        .h(px(52.))
                        .w_full()
                        .px(px(12.))
                        .rounded(px(8.))
                        .justify_center()
                        .when(ix == self.selected, |s| s.bg(states.selected_row.0))
                        .when(ix != self.selected, |s| s.hover(|s| s.bg(theme.list_hover)))
                        .on_click(select)
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.))
                                .child(
                                    text(13., 500, theme.foreground, title.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .truncate(),
                                )
                                .child(
                                    text(12., 400, states.foreground_subtle.0, age.clone())
                                        .tabular(),
                                ),
                        )
                        .child(text(12., 400, theme.muted_foreground, sub.clone()).truncate()),
                )
                .into_any_element(),
            Row::Countdown { title, sub, left } => v_flex()
                .h(px(72.))
                .w_full()
                .px(px(20.))
                .justify_center()
                .gap(px(4.))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            text(13., 500, theme.foreground, title.clone())
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                        )
                        .child(
                            div()
                                .size(px(14.))
                                .rounded_full()
                                .border_2()
                                .border_color(states.working.solid.0),
                        )
                        .child(text(12., 400, states.working.foreground.0, left.clone()).tabular()),
                )
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .child(text(12., 400, theme.muted_foreground, sub.clone()))
                        // DESIGN's small control is 24; the library's Small is
                        // 1.5 rem, and Root sets the rem to font.size (13).
                        .child(
                            Button::new(("cancel", ix))
                                .label("Cancel")
                                .secondary()
                                .h(px(24.)),
                        ),
                )
                .into_any_element(),
        }
    }

    // ---- The card ---------------------------------------------------------------------------

    fn content(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drag = self.drag_area("content-bar", cx);
        let controls = self.window_controls(window, cx);
        let theme = cx.theme();
        let states = States::current(cx);
        let muted = theme.muted_foreground;
        let message = |handle: &str, at: &str, body: AnyElement| {
            let (name, initials) = fixture::person(handle);
            let tint = states.identity[fixture::identity_index(handle)].0;
            h_flex()
                .items_start()
                .gap(px(12.))
                .child(
                    div()
                        .size(px(32.))
                        .flex_none()
                        .rounded(px(6.))
                        .bg(tint)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(text(12., 600, gpui::white(), initials)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .child(text(13., 600, theme.foreground, name.to_string()))
                                .child(text(12., 400, muted, at.to_string()).tabular()),
                        )
                        .child(body),
                )
        };

        v_flex()
            .flex_1()
            .h_full()
            .bg(theme.background)
            .child(
                h_flex()
                    .relative()
                    .h(px(BAR_H))
                    .px(px(12.))
                    .justify_end()
                    .gap(px(4.))
                    .child(drag)
                    .child(tool("moon", muted))
                    .child(tool("search", muted))
                    .child(tool("message-circle", muted))
                    .children(controls),
            )
            .child(
                v_flex()
                    .w(px(680.))
                    .mx_auto()
                    .pt(px(28.))
                    .child(text(22., 600, theme.foreground, "Reply to Dana"))
                    .child(text(13., 400, muted, "Slack · #team-payments · as @zzz").mt(px(6.)))
                    .child(
                        v_flex()
                            .mt(px(24.))
                            .p(px(20.))
                            .gap(px(16.))
                            .rounded(px(12.))
                            .bg(states.surface.0)
                            .children(fixture::CONTEXT.iter().map(|(handle, at, body)| {
                                message(handle, at, text(13., 400, muted, *body).into_any_element())
                            }))
                            .child(div().h(px(1.)).ml(px(44.)).bg(theme.border))
                            .child(message(
                                "zzz",
                                "",
                                text(15., 400, theme.foreground, fixture::REPLY).into_any_element(),
                            )),
                    )
                    .child(
                        h_flex()
                            .mt(px(16.))
                            .justify_end()
                            .gap(px(8.))
                            // A card's buttons are 32 tall (DESIGN): the library's
                            // Medium is 2 rem, 26 px at our 13 px rem.
                            .child(
                                Button::new("more")
                                    .icon(
                                        gpui_component::Icon::empty()
                                            .path(icon_path("ellipsis", 16)),
                                    )
                                    .ghost()
                                    .size(px(32.)),
                            )
                            .child(
                                Button::new("edit")
                                    .label("Edit")
                                    .secondary()
                                    .h(px(32.))
                                    .px(px(14.)),
                            )
                            .child(
                                Button::new("approve")
                                    .label("Approve")
                                    .primary()
                                    .h(px(32.))
                                    .px(px(14.))
                                    .on_click(|_, window, cx| dialog::open(window, cx)),
                            ),
                    )
                    .child(
                        h_flex()
                            .mt(px(40.))
                            .gap(px(8.))
                            .child(icon_el("chevron-right", 14, muted))
                            .child(text(13., 400, muted, "Details")),
                    ),
            )
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = Instant::now();
        self.tick_bench(window, cx);
        let base = h_flex()
            .size_full()
            .font_family(crate::assets::SANS)
            .text_size(px(13.))
            .text_color(cx.theme().foreground)
            .bg(cx.theme().background);
        // The Settings window has its own sidebar; for the spike it replaces
        // the main window's content instead of opening a second window.
        let element = match self.show {
            Show::Settings => base.child(settings::page(cx)),
            Show::Inbox | Show::Dialog => base
                .child(self.sidebar(cx))
                .child(self.list(cx))
                .child(self.content(window, cx)),
        };
        let Some(run) = &mut self.bench else {
            return element;
        };
        run.meter.render_took(started.elapsed());
        // Painted after every other child of the shell: its paint marks the
        // end of this frame's work on the main thread.
        let painted = run.painted.clone();
        element.child(
            canvas(
                |_, _, _| {},
                move |_, _, _, _| painted.borrow_mut().push(started.elapsed()),
            )
            .absolute()
            .size_0(),
        )
    }
}

/// A tool at the top right: a 16 px icon in a 28 px target.
fn tool(icon: &str, color: Hsla) -> gpui::Div {
    div()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .child(icon_el(icon, 16, color))
}

/// An icon from the asset source at one of DESIGN's sizes, in `color`.
pub fn icon_el(name: &str, size_px: u32, color: Hsla) -> gpui::Svg {
    svg()
        .path(icon_path(name, size_px))
        .size(px(size_px as f32))
        .flex_none()
        .text_color(color)
}

/// Text at a DESIGN size (13/20, 12/16, 15/22, 22/28, 28/32) and weight.
pub fn text(size_px: f32, weight: u16, color: Hsla, s: impl Into<SharedString>) -> gpui::Div {
    let (sans, display) = (crate::assets::SANS, crate::assets::DISPLAY);
    let line = match size_px as u32 {
        12 => 16.,
        13 => 20.,
        15 => 22.,
        22 => 28.,
        28 => 32.,
        _ => size_px * 1.4,
    };
    div()
        .text_size(px(size_px))
        .line_height(px(line))
        .font_weight(FontWeight(f32::from(weight)))
        .text_color(color)
        .font_family(if size_px >= 20. { display } else { sans })
        .child(s.into())
}

pub trait Tabular {
    /// Tabular figures (`tnum`), for numbers that line up.
    fn tabular(self) -> Self;
}

impl<T: Styled> Tabular for T {
    fn tabular(self) -> Self {
        self.font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
    }
}
