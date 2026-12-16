//! The components M3 uses, drawn by the app's own code at the places frame `sheet-components`
//! has them, so the two can be laid over each other: `cargo run -p armageddon --example sheet`.
//!
//! It draws what GPUI can hold still: each control at rest, disabled and loading. Tab gives
//! keyboard focus to the Focused column's controls in turn, then to a sidebar row, as a person
//! would. Hover and pressed are pictures taken with the pointer. The frame's other controls
//! (secondary, plain and destructive buttons, sizes, choices, inbox rows, references,
//! menus, toasts, tooltips, banners, progress, disclosure, dialogs) come with the items that use
//! them; their places are left blank.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Window, div, px,
};
use gpui_component::input::InputState;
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
    secondary: FocusHandle,
    plain: FocusHandle,
    icon_button: FocusHandle,
    danger: FocusHandle,
    switch: FocusHandle,
    check: FocusHandle,
    radio: FocusHandle,
    segmented: FocusHandle,
    row: FocusHandle,
    /// The segmented controls' choices, so a click shows.
    modes: [usize; 2],
    /// The Fields grid's text fields, by row (Text, Secret, Search) and column.
    fields: Vec<Vec<Option<Entity<InputState>>>>,
}

impl Sheet {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut next = 0;
        let mut stop = || {
            next += 1;
            cx.focus_handle().tab_index(next).tab_stop(true)
        };
        Self {
            primary: stop(),
            secondary: stop(),
            plain: stop(),
            icon_button: stop(),
            danger: stop(),
            switch: stop(),
            check: stop(),
            radio: stop(),
            segmented: stop(),
            row: stop(),
            focus: cx.focus_handle(),
            modes: [0, 0],
            fields: Self::field_inputs(window, cx),
        }
    }

    /// The Fields grid's inputs, as the frame fills them: Empty, Filled, Focused, Error and
    /// Disabled. A secret is masked, as the app masks every secret.
    fn field_inputs(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Vec<Option<Entity<InputState>>>> {
        let mut input = |value: &str, placeholder: &str, secret: bool| {
            let (value, placeholder) = (value.to_owned(), placeholder.to_owned());
            Some(cx.new(|cx| {
                let mut state = InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(secret);
                state.set_value(value, window, cx);
                state
            }))
        };
        vec![
            vec![
                input("", "Title", false),
                input("Refund rounding", "", false),
                input("Refund rounding", "", false),
                input("https://wiki.", "", false),
                input("Read only", "", false),
            ],
            vec![
                input("", "Not set", false),
                input("glpat-123456", "", true),
                input("glpat-", "", true),
                input("glpa", "", true),
                input("glpat-12", "", true),
            ],
            vec![
                input("", "Search", false),
                input("pay-42", "", false),
                input("pay-42", "", false),
                None,
                None,
            ],
        ]
    }

    /// The Fields grid: Text, Secret, Select and Search, empty, filled, focused, with a
    /// problem and disabled, then the line on a field's problem.
    fn fields(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        use armageddon::ui::FieldLook;
        let subtle = States::current(cx).foreground_subtle.0;
        let muted = cx.theme().muted_foreground;
        let cell = || div().w(px(COLUMN)).flex_none().flex().items_center();
        let head = |s: &'static str| cell().child(text(12., 400, subtle, s)).into_any_element();
        let row = |h: f32, cells: Vec<AnyElement>| h_flex().gap(px(24.)).h(px(h)).children(cells);
        let look = |col: usize| FieldLook {
            focused: col == 2,
            problem: col == 3,
            disabled: col == 4,
        };
        let text_row = |name: &'static str,
                        inputs: &[Option<Entity<InputState>>],
                        mono: bool,
                        search: bool| {
            let mut cells = vec![label(name, muted)];
            for (col, input) in inputs.iter().enumerate() {
                let field = input.as_ref().map(|input| {
                    // An empty secret is a placeholder in the sans field.
                    let mono = mono && col > 0;
                    let prefix = search.then(|| icon("search", 14, subtle).into_any_element());
                    ui::text_field(input, mono, look(col), prefix, None, window, cx).flex_1()
                });
                cells.push(cell().children(field).into_any_element());
            }
            row(28., cells)
        };
        let selects = (0..5).map(|col| {
            let shown = (col > 0).then(|| "Every 5 min".into());
            cell()
                .child(ui::select_box(shown, "Choose", look(col), cx).flex_1())
                .into_any_element()
        });
        let red = States::current(cx).failed.foreground.0;
        v_flex()
            .gap(px(16.))
            .child(row(
                16.,
                std::iter::once(cell().into_any_element())
                    .chain(["Empty", "Filled", "Focused", "Error", "Disabled"].map(head))
                    .collect(),
            ))
            .child(text_row("Text", &self.fields[0], false, false))
            .child(text_row("Secret", &self.fields[1], true, false))
            .child(row(
                28.,
                std::iter::once(label("Select", muted))
                    .chain(selects)
                    .collect(),
            ))
            .child(text_row("Search", &self.fields[2], false, true))
            .child(
                h_flex()
                    .mt(px(-4.))
                    .child(text(
                        12.,
                        400,
                        muted,
                        "An error reads under its field in 12 px red text: ",
                    ))
                    .child(text(12., 400, red, "Must start with https://")),
            )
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
        let label = |s: &'static str| self::label(s, muted);
        let row = |h: f32, cells: Vec<AnyElement>| h_flex().gap(px(24.)).h(px(h)).children(cells);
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
        let kind_row = |name: &'static str,
                        kind: ButtonKind,
                        label: &'static str,
                        focus: &FocusHandle,
                        busy: Option<&'static str>| {
            let b = |id: &'static str, state| {
                ui::button(id, label, kind, ButtonHeight::Regular, state, cx).tab_stop(false)
            };
            let last = cell().child(b(name, Disabled)).children(
                busy.map(|busy| ui::button("busy", busy, kind, ButtonHeight::Regular, Busy, cx)),
            );
            row(
                28.,
                vec![
                    self::label(name, muted),
                    placed(b("default", Ready).into_any_element()),
                    placed(b("hover", Ready).into_any_element()),
                    placed(b("pressed", Ready).into_any_element()),
                    placed(
                        b("focus", Ready)
                            .track_focus(focus)
                            .tab_stop(true)
                            .into_any_element(),
                    ),
                    last.into_any_element(),
                ],
            )
            .id(name)
        };
        let sized = |id: &'static str, label: &'static str, height| {
            ui::button(id, label, ButtonKind::Secondary, height, Ready, cx).tab_stop(false)
        };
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
            .child(kind_row(
                "Secondary",
                ButtonKind::Secondary,
                "Edit",
                &self.secondary,
                Some("Testing"),
            ))
            .child(kind_row(
                "Plain",
                ButtonKind::Plain,
                "Not now",
                &self.plain,
                None,
            ))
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
            .child(kind_row(
                "Destructive",
                ButtonKind::Danger,
                "Remove",
                &self.danger,
                None,
            ))
            .child(row(
                32.,
                vec![
                    label("Sizes"),
                    placed(sized("small", "Small 24", ButtonHeight::Small).into_any_element()),
                    placed(
                        sized("regular", "Regular 28", ButtonHeight::Regular).into_any_element(),
                    ),
                    placed(sized("card", "Card 32", ButtonHeight::Main).into_any_element()),
                    placed(
                        ui::button(
                            "link",
                            "Link",
                            ButtonKind::Link,
                            ButtonHeight::Regular,
                            Ready,
                            cx,
                        )
                        .tab_stop(false)
                        .into_any_element(),
                    ),
                ],
            ))
    }

    /// The Choices row: switch, checkbox and radio off, on, focused and disabled, as columns
    /// as wide as their widest cell (the mock's `120px repeat(4, auto)`), then the two segmented
    /// controls.
    fn choices(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        use armageddon::ui::Choice;
        let theme = cx.theme();
        let (muted, surface) = (theme.muted_foreground, theme.background);
        let subtle = States::current(cx).foreground_subtle.0;
        // The rows' heights: the heads' line, then each control's own.
        const ROWS: [f32; 4] = [16., 20., 16., 16.];
        let cell = |row: usize, e: AnyElement| {
            div()
                .h(px(ROWS[row]))
                .flex()
                .items_center()
                .child(e)
                .into_any_element()
        };
        let column = |cells: Vec<AnyElement>| v_flex().gap(px(16.)).children(cells);
        let quiet: Vec<FocusHandle> = (0..9).map(|_| cx.focus_handle().tab_stop(false)).collect();
        type Draw = fn(&'static str, ui::ChoiceAt, ui::OnChoice, &Window, &App) -> AnyElement;
        let kinds: [(&str, Draw, &FocusHandle); 3] = [
            (
                "Switch",
                |id, at, o, w, cx| ui::switch(id, at, o, w, cx),
                &self.switch,
            ),
            (
                "Checkbox",
                |id, at, o, w, cx| ui::checkbox(id, at, o, w, cx),
                &self.check,
            ),
            (
                "Radio",
                |id, at, o, w, cx| ui::radio(id, at, o, w, cx),
                &self.radio,
            ),
        ];
        const IDS: [[&str; 4]; 3] = [
            ["sw-off", "sw-on", "sw-focus", "sw-disabled"],
            ["ch-off", "ch-on", "ch-focus", "ch-disabled"],
            ["ra-off", "ra-on", "ra-focus", "ra-disabled"],
        ];
        let mut columns = vec![
            div()
                .w(px(120.))
                .flex_none()
                .child(column(
                    std::iter::once(cell(0, div().into_any_element()))
                        .chain(kinds.iter().enumerate().map(|(k, (name, ..))| {
                            cell(k + 1, text(12., 400, muted, *name).into_any_element())
                        }))
                        .collect(),
                ))
                .into_any_element(),
        ];
        for (col, head) in ["Off", "On", "Focused", "Disabled"].into_iter().enumerate() {
            let mut cells = vec![cell(0, text(12., 400, subtle, head).into_any_element())];
            for (k, (_, draw, focus)) in kinds.iter().enumerate() {
                let (on, choice, focus) = match col {
                    0 => (false, Choice::Ready, &quiet[k * 3]),
                    1 => (true, Choice::Ready, &quiet[k * 3 + 1]),
                    2 => (true, Choice::Ready, *focus),
                    _ => (true, Choice::Disabled, &quiet[k * 3 + 2]),
                };
                let at = ui::ChoiceAt {
                    on,
                    choice,
                    focus,
                    surface,
                };
                let control = draw(IDS[k][col], at, Box::new(|_, _| {}), window, cx);
                cells.push(cell(k + 1, control));
            }
            columns.push(column(cells).into_any_element());
        }
        let entity = cx.entity();
        let seg = |ix: usize, options: &[&'static str], focus: &FocusHandle| {
            let entity = entity.clone();
            ui::segmented(
                ("seg", ix),
                options,
                self.modes[ix],
                focus,
                move |chosen, _, cx| {
                    entity.update(cx, |sheet, cx| {
                        sheet.modes[ix] = chosen;
                        cx.notify();
                    })
                },
                window,
                cx,
            )
        };
        let quiet_seg = cx.focus_handle().tab_stop(false);
        v_flex()
            .child(h_flex().gap(px(24.)).items_start().children(columns))
            .child(
                h_flex()
                    .mt(px(24.))
                    .gap(px(16.))
                    .child(seg(0, &["Command", "URL"], &self.segmented))
                    .child(seg(1, &["All", "Messages", "As you"], &quiet_seg)),
            )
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
                        // Two behind, in the words the sidebar uses: "2 sources are behind".
                        text(
                            12.,
                            400,
                            muted,
                            armageddon::bridges::words::health_line(&[
                                "GitLab".into(),
                                "Splunk".into(),
                            ])
                            .unwrap_or_default(),
                        )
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
        let fields = self.fields(window, cx).into_any_element();
        let choices = self.choices(window, cx).into_any_element();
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
            .child(
                v_flex()
                    .h(px(FIELDS_HEIGHT))
                    .flex_none()
                    .child(h2("Fields"))
                    .child(fields),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap(px(48.))
                    .h(px(CHOICES_ROW_HEIGHT))
                    .flex_none()
                    .child(column(HALF).child(h2("Choices")).child(choices))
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

/// A row's name in the buttons' grid.
fn label(s: &'static str, muted: Hsla) -> AnyElement {
    div()
        .w(px(COLUMN))
        .flex_none()
        .flex()
        .items_center()
        .child(text(12., 400, muted, s))
        .into_any_element()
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
                let sheet = cx.new(|cx| Sheet::new(window, cx));
                window.focus(&sheet.read(cx).focus.clone(), cx);
                cx.new(|cx| Root::new(sheet, window, cx))
            })
            .detach();
        });
}
