//! The components M3 uses, drawn by the app's own code at the places frame `sheet-components`
//! has them, so the two can be laid over each other: `cargo run -p armageddon --example sheet`.
//!
//! It draws what GPUI can hold still: each control at rest, disabled and loading. Tab gives
//! keyboard focus to the Focused column's controls in turn, then to a sidebar row, as a person
//! would. Hover and pressed are pictures taken with the pointer. The frame's other controls
//! (secondary, plain and destructive buttons, sizes, fields, choices, inbox rows, references,
//! menus, toasts, tooltips, banners, progress, disclosure, dialogs) come with the items that use
//! them; their places are left blank.

use gpui::{
    AnyElement, App, AppContext as _, Context, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Window, div, px,
};
use gpui_component::{ActiveTheme as _, Root, h_flex, v_flex};

use armageddon::model::WorkstreamState;
use armageddon::theme::States;
use armageddon::ui::ButtonState::{Busy, Disabled, Ready};
use armageddon::ui::{
    self, ButtonHeight, ButtonKind, StyledExt as _, avatar, icon, monogram, state_glyph, text,
};
use armageddon::{app, chrome, clock::Clock, identity};

const WIDTH: f32 = 1440.;
/// Down to the end of the sidebar rows.
const HEIGHT: f32 = 1500.;
const PADDING_X: f32 = 56.;
/// The buttons' grid: six equal columns, 24 apart.
const COLUMN: f32 = (WIDTH - 2. * PADDING_X - 5. * 24.) / 6.;
/// The frame's two- and three-column rows, 48 apart.
const HALF: f32 = (WIDTH - 2. * PADDING_X - 48.) / 2.;
const THIRD: f32 = (WIDTH - 2. * PADDING_X - 2. * 48.) / 3.;
/// The heights of the frame's blank places, so what follows sits where the frame has it: Fields
/// runs from the buttons' end (y 482) to the Choices row (779), which runs to the next row (1070),
/// as measured on the frame.
const FIELDS_HEIGHT: f32 = 779. - 482.;
const CHOICES_ROW_HEIGHT: f32 = 1070. - 779.;

struct Sheet {
    focus: FocusHandle,
    primary: FocusHandle,
    icon_button: FocusHandle,
    row: FocusHandle,
}

impl Sheet {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            primary: cx.focus_handle().tab_index(1).tab_stop(true),
            icon_button: cx.focus_handle().tab_index(2).tab_stop(true),
            row: cx.focus_handle().tab_index(3).tab_stop(true),
        }
    }

    fn buttons(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet: Vec<FocusHandle> = (0..3).map(|_| cx.focus_handle().tab_stop(false)).collect();
        let subtle = States::current(cx).foreground_subtle.0;
        let muted = cx.theme().muted_foreground;
        let cell = || {
            div()
                .w(px(COLUMN))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(16.))
        };
        let head = |s: &'static str| cell().child(text(12., 400, subtle, s)).into_any_element();
        let label = |s: &'static str| cell().child(text(12., 400, muted, s)).into_any_element();
        let row = |h: f32, cells: Vec<AnyElement>| h_flex().gap(px(24.)).h(px(h)).children(cells);
        // A row M3 has no button for: its name, and nothing in its cells.
        let blank = |name: &'static str, h: f32| row(h, vec![label(name)]);
        let primary = |id: &'static str, label: &'static str, state| {
            ui::button(
                id,
                label,
                ButtonKind::Primary,
                ButtonHeight::Regular,
                state,
                cx,
            )
            .tab_stop(false)
        };
        let placed = |e: AnyElement| cell().child(e).into_any_element();
        let dots = |id: &'static str, focus: &FocusHandle| {
            ui::icon_button(id, "ellipsis", focus, cx.theme().background, window, cx)
                .into_any_element()
        };
        v_flex()
            .gap(px(16.))
            .child(row(
                16.,
                vec![
                    cell().into_any_element(),
                    head("Default"),
                    head("Hover"),
                    head("Pressed"),
                    head("Focused"),
                    head("Disabled · loading"),
                ],
            ))
            .child(row(
                28.,
                vec![
                    label("Primary · one per view"),
                    placed(primary("p-default", "Approve", Ready).into_any_element()),
                    placed(primary("p-hover", "Approve", Ready).into_any_element()),
                    placed(primary("p-pressed", "Approve", Ready).into_any_element()),
                    placed(
                        primary("p-focus", "Approve", Ready)
                            .track_focus(&self.primary)
                            .tab_index(1)
                            .tab_stop(true)
                            .into_any_element(),
                    ),
                    cell()
                        .child(primary("p-disabled", "Approve", Disabled))
                        .child(primary("p-loading", "Sending", Busy))
                        .into_any_element(),
                ],
            ))
            .child(blank("Secondary", 28.))
            .child(blank("Plain", 28.))
            .child(row(
                28.,
                vec![
                    label("Icon"),
                    placed(dots("i-default", &quiet[0])),
                    placed(dots("i-hover", &quiet[1])),
                    placed(dots("i-pressed", &quiet[2])),
                    placed(dots("i-focus", &self.icon_button)),
                    cell()
                        .child(ui::icon_button_disabled("ellipsis", cx))
                        .into_any_element(),
                ],
            ))
            .child(blank("Destructive", 28.))
            .child(blank("Sizes", 32.))
    }

    fn sidebar_rows(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet: Vec<FocusHandle> = (0..6).map(|_| cx.focus_handle().tab_stop(false)).collect();
        let theme = cx.theme();
        let states = States::current(cx);
        let (fg, muted) = (theme.sidebar_foreground, theme.muted_foreground);
        let place = |id: &'static str, name: &str, label: &'static str, selected, focus| {
            ui::nav_row(id, focus, selected, 6., window, cx)
                .child(icon(name, 16, muted))
                .child(text(13., 400, fg, label).flex_1())
        };
        let ws = |id: &'static str, state, title: &'static str, focus| {
            ui::nav_row(id, focus, false, 6., window, cx)
                .child(state_glyph(state, cx))
                .child(text(13., 400, fg, title).flex_1().min_w_0().truncate())
        };
        let count = text(12., 600, states.needs_you.foreground.0, "8").tabular();
        v_flex()
            .w(px(240.))
            .py(px(12.))
            .px(px(10.))
            .rounded(px(12.))
            .bg(states.chrome.0)
            .child(place("s-inbox", "inbox", "Inbox", false, &quiet[0]).child(count))
            .child(place(
                "s-agents",
                "square-terminal",
                "Agents",
                false,
                &self.row,
            ))
            .child(place("s-pins", "layout-grid", "Pins", true, &quiet[1]))
            .child(
                div()
                    .mt(px(20.))
                    .h(px(28.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .child(text(12., 500, muted, "Workstreams")),
            )
            .child(ws(
                "s-ws1",
                WorkstreamState::NeedsYou,
                "PAY-42 Refund rounding",
                &quiet[2],
            ))
            .child(ws(
                "s-ws2",
                WorkstreamState::Working,
                "Billing: move to minor units",
                &quiet[3],
            ))
            .child(ws(
                "s-ws3",
                WorkstreamState::Waiting,
                "OPS-7 Rotate staging certificates",
                &quiet[4],
            ))
            .child(ws(
                "s-ws4",
                WorkstreamState::Next,
                "PAY-57 Refund webhook retries",
                &quiet[5],
            ))
            .child(
                h_flex()
                    .mt(px(12.))
                    .h(px(28.))
                    .px(px(8.))
                    .gap(px(8.))
                    .child(icon("circle-dashed", 16, states.degraded.foreground.0))
                    .child(
                        text(12., 400, muted, "GitLab and Splunk are behind")
                            .min_w_0()
                            .truncate(),
                    ),
            )
    }

    fn states(&self, cx: &App) -> impl IntoElement {
        let s = States::current(cx);
        let t2 = cx.theme().muted_foreground;
        let glyph = |name: &str, colour: Hsla| icon(name, 16, colour).into_any_element();
        let rows: [(AnyElement, Hsla, &str, &str); 7] = [
            (
                state_glyph(WorkstreamState::NeedsYou, cx).into_any_element(),
                s.needs_you.foreground.0,
                "Needs you",
                "Filled amber dot. Decisions, questions, permissions, settings",
            ),
            (
                glyph("ws-doing", s.working.foreground.0),
                s.working.foreground.0,
                "Working",
                "Half-filled circle, or a spinner while it runs",
            ),
            (
                glyph("circle-check", s.good.foreground.0),
                s.good.foreground.0,
                "Good",
                "Check. Sent, fresh, OK",
            ),
            (
                glyph("clock", s.waiting.foreground.0),
                s.waiting.foreground.0,
                "Waiting",
                "Clock. On a person or an event",
            ),
            (
                glyph("circle-dashed", s.degraded.foreground.0),
                s.degraded.foreground.0,
                "Degraded",
                "Dashed ring. Stale, partial, not checked",
            ),
            (
                glyph("circle-x", s.failed.foreground.0),
                s.failed.foreground.0,
                "Failed",
                "Cross. Failed, broken",
            ),
            (
                glyph("circle", s.quiet.foreground.0),
                s.quiet.foreground.0,
                "Quiet",
                "Hollow ring. Next, done, dismissed",
            ),
        ];
        v_flex()
            .gap(px(12.))
            .children(rows.into_iter().map(|(glyph, colour, name, what)| {
                h_flex()
                    .gap(px(12.))
                    .child(div().w(px(24.)).flex_none().child(glyph))
                    .child(text(13., 500, colour, name).w(px(120.)).flex_none())
                    .child(text(13., 400, t2, what).flex_1().min_w_0())
            }))
    }

    fn identities(&self, cx: &App) -> impl IntoElement {
        let subtle = States::current(cx).foreground_subtle.0;
        let person = |handle: &str, full: &str, side: f32| avatar(handle, full, side, cx);
        let note = format!(
            "Monograms: first two letters, the second capitalised only when the name has an \
             inner capital (GitLab → {}). Colour: FNV-1a of the name into eight identity colours",
            identity::monogram("GitLab")
        );
        v_flex()
            .child(
                h_flex()
                    .gap(px(16.))
                    .child(person("zzz", "Zed Ward", 20.))
                    .child(person("dana", "Dana Kim", 24.))
                    .child(person("sam", "Sam Patel", 28.))
                    .child(person("priya", "Priya Nair", 36.)),
            )
            .child(
                h_flex()
                    .mt(px(16.))
                    .gap(px(16.))
                    .child(monogram("slack", 16., cx))
                    .child(monogram("jira", 20., cx))
                    .child(monogram("gitlab", 32., cx))
                    .child(monogram("splunk", 44., cx))
                    .child(monogram("pagerduty", 44., cx)),
            )
            // References: not in M3; their two rows are left blank.
            .child(div().h(px(16. + 24. + 8. + 24.)))
            .child(text(12., 400, subtle, note).mt(px(16.)))
    }
}

impl Render for Sheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let buttons = self.buttons(window, cx).into_any_element();
        let sidebar_rows = self.sidebar_rows(window, cx).into_any_element();
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let h2 = |s: &'static str| text(15., 600, fg, s).mt(px(40.)).mb(px(16.));
        let column = |w: f32| v_flex().w(px(w)).flex_none();
        armageddon::keys::tab_order(div().id("sheet"))
            .track_focus(&self.focus)
            .size_full()
            .window_text(cx)
            .bg(theme.background)
            .px(px(PADDING_X))
            .py(px(48.))
            .child(text(22., 600, fg, "Components"))
            .child(
                text(
                    13.,
                    400,
                    muted,
                    "Every control in default, hover, pressed, focused, disabled and loading. \
                     Built from gpui-component parts with these tokens.",
                )
                .mt(px(4.))
                .max_w(px(720.)),
            )
            .child(h2("Buttons"))
            .child(buttons)
            // Fields: not in M3.
            .child(div().h(px(FIELDS_HEIGHT)).flex_none())
            .child(
                h_flex()
                    .items_start()
                    .gap(px(48.))
                    .h(px(CHOICES_ROW_HEIGHT))
                    .flex_none()
                    // Choices: not in M3.
                    .child(column(HALF))
                    .child(column(HALF).child(h2("States")).child(self.states(cx))),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap(px(48.))
                    .child(column(THIRD).child(h2("Sidebar rows")).child(sidebar_rows))
                    // Inbox rows: not in M3.
                    .child(column(THIRD))
                    .child(
                        column(THIRD)
                            .child(h2("People, sources, references"))
                            .child(self.identities(cx)),
                    ),
            )
    }
}

fn main() {
    gpui_platform::application()
        .with_assets(armageddon::assets::Assets)
        .run(|cx: &mut App| {
            if let Err(e) = app::init(Clock::System, cx) {
                eprintln!("sheet: {e:#}");
                cx.quit();
                return;
            }
            let options = chrome::options("Components", WIDTH, HEIGHT, (WIDTH, 800.), cx);
            cx.open_window(options, |window, cx| {
                armageddon::theme::follow_system(window, cx);
                let sheet = cx.new(Sheet::new);
                window.focus(&sheet.read(cx).focus.clone(), cx);
                cx.new(|cx| Root::new(sheet, window, cx))
            })
            .detach();
        });
}
