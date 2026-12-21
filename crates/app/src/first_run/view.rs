use super::*;
use crate::{
    api::store::Starting,
    chrome, keys, offline,
    theme::States,
    ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, icon, text},
};
use armageddon_proto::local_api::{BridgeStatus, BuiltinBridge, Mode, autonomy::Level};
use gpui::{AnyElement, Div, IntoElement, Render, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Begin,
    Add,
    Connect(BuiltinBridge),
    Later,
    Continue,
    Back,
    Check,
    Settings,
    Finish,
    Retry,
    Bypass,
    Service,
    Start,
    Wait,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Begin => "Get started",
            Self::Add => "Add bridge…",
            Self::Connect(_) => "Connect",
            Self::Back => "Back",
            Self::Check => "Check again",
            Self::Settings => "Check Settings",
            Self::Later => "Add later",
            Self::Continue => "Continue",
            Self::Finish | Self::Bypass => "Open Armageddon",
            Self::Retry => "Check again",
            Self::Service => "Set up…",
            Self::Start => "Start",
            Self::Wait => "Starting…",
        }
    }
}

impl Setup {
    fn actions(&self, cx: &App) -> (Option<Action>, Option<Action>) {
        use Action::*;
        let store = self.store.read(cx);
        match self.step {
            Step::Welcome => (Some(Begin), None),
            Step::Offline => {
                let action = match store.pill() {
                    Some(Pill::Offline {
                        start: Starting::Setup,
                        ..
                    }) => Service,
                    Some(Pill::Offline {
                        start: Starting::Starting,
                        ..
                    }) => Wait,
                    _ => Start,
                };
                (Some(action), Some(Bypass))
            }
            Step::Bridges if !store.has_bridges_snapshot() => (Some(Retry), Some(Bypass)),
            Step::Bridges => (Some(Continue), store.bridges().is_empty().then_some(Later)),
            Step::Review => (Some(Continue), Some(Back)),
            Step::Ready => (Some(Finish), Some(Check)),
            Step::Problem => (Some(Retry), Some(Bypass)),
            Step::Checking | Step::Done => (None, None),
        }
    }

    fn act(&mut self, epoch: u64, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let (main, other) = self.actions(cx);
        let extra = match action {
            Action::Connect(_) | Action::Add => {
                self.step == Step::Bridges && self.store.read(cx).has_bridges_snapshot()
            }
            Action::Settings => self.step == Step::Ready,
            _ => false,
        };
        if self.epoch != epoch
            || self.task.is_some()
            || window.has_active_dialog(cx)
            || !(extra || [main, other].contains(&Some(action)))
        {
            return;
        }
        match action {
            Action::Wait => {}
            Action::Start => self.store.update(cx, |s, cx| s.start_daemon(cx)),
            Action::Service => offline::confirm_service(&self.store, window, cx),
            Action::Bypass => self.show(Step::Done, cx),
            Action::Retry => {
                if self.current(epoch, cx) {
                    self.show(Step::Checking, cx);
                    self.read(Read::Status, cx);
                } else {
                    self.show(Step::Offline, cx);
                }
            }
            _ if !self.current(epoch, cx) => self.sync(cx),
            Action::Begin => self.show(Step::Bridges, cx),
            Action::Back => {
                self.show(Step::Bridges, cx);
                window.focus(&self.primary, cx);
            }
            Action::Connect(builtin) => {
                let Some(connection) = self.connection else {
                    return;
                };
                window.defer(cx, move |_, cx| {
                    if super::can_add(connection, cx) {
                        crate::app::open_settings(
                            Some(crate::settings_window::Page::NativeBridge(builtin)),
                            cx,
                        );
                    }
                });
            }
            Action::Settings => {
                window.defer(cx, |_, cx| {
                    crate::app::open_settings(Some(crate::settings_window::Page::Bridges), cx)
                });
            }
            Action::Add => {
                let Some(connection) = self.connection else {
                    return;
                };
                let view = cx.weak_entity();
                window.defer(cx, move |_, cx| {
                    if !super::can_add(connection, cx)
                        || !view
                            .upgrade()
                            .is_some_and(|v| v.read(cx).current(epoch, cx))
                    {
                        return;
                    }
                    if !crate::app::first_bridge(connection, cx) {
                        let _ = view.update(cx, |s, cx| {
                            s.message =
                                Some("Finish in Settings, then choose Bridges to add another.");
                            cx.notify();
                        });
                    }
                });
            }
            Action::Check | Action::Continue if matches!(self.step, Step::Review | Step::Ready) => {
                window.focus(&self.primary, cx);
                self.read(Read::Check, cx);
            }
            Action::Later | Action::Continue | Action::Check => {
                window.focus(&self.primary, cx);
                self.read(Read::Rules, cx);
            }
            Action::Finish => self.read(Read::Finish, cx),
        }
    }

    fn button(&self, action: Action, primary: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = if primary { "setup-next" } else { "setup-other" };
        let label = action.label();
        let focus = if primary {
            &self.primary
        } else {
            &self.secondary
        };
        let kind = if primary {
            ButtonKind::Primary
        } else {
            ButtonKind::Plain
        };
        let state = if action == Action::Wait || self.task.is_some() {
            if primary {
                ButtonState::Busy
            } else {
                ButtonState::Disabled
            }
        } else {
            ButtonState::Ready
        };
        let epoch = self.epoch;
        div()
            .debug_selector(move || id.into())
            .child(
                ui::button(id, label, kind, ButtonHeight::Main, state, cx)
                    .h(px(if action == Action::Begin { 40. } else { 36. }))
                    .px(px(if action == Action::Begin { 22. } else { 18. }))
                    .track_focus(focus)
                    .on_click(cx.listener(move |s, e: &gpui::ClickEvent, w, cx| {
                        if e.click_count() <= 1 {
                            s.act(epoch, action, w, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    fn heading(&self, cx: &App) -> (&'static str, &'static str, Option<&'static str>) {
        match self.step {
            Step::Checking => ("Checking setup…", "", None),
            Step::Ready => (
                "Setting up",
                "The background service starts and checks each tool.",
                None,
            ),
            Step::Welcome => (
                "Welcome to Armageddon",
                "It reads your tools, sorts what happens into workstreams and prepares replies and actions for you. Nothing goes out until you approve it.",
                Some("app-mark"),
            ),
            Step::Bridges if self.returning => (
                "Welcome back",
                "Your bridges and rules are still in place. Review how Armageddon can act before opening Home.",
                None,
            ),
            Step::Bridges => (
                "Connect your first tool",
                "Armageddon reads it in the background. You can add more later.",
                None,
            ),
            Step::Review => {
                let automated = self.review.as_ref().is_some_and(|r| {
                    r.rules
                        .kinds
                        .iter()
                        .map(|r| r.level)
                        .chain(r.rules.overrides.iter().map(|r| r.level))
                        .any(|l| matches!(l, Level::Auto | Level::Countdown { .. }))
                });
                if automated {
                    (
                        "Your automation settings",
                        "Always allow sends without asking. Countdown sends when the timer ends unless you cancel.",
                        None,
                    )
                } else {
                    (
                        "You approve every action",
                        "New actions start at Ask. An agent prepares the action, you see exactly what goes out, and you approve it. You can change this for each kind of action in Settings, Autonomy.",
                        None,
                    )
                }
            }
            Step::Offline => {
                let lead = match self.store.read(cx).pill() {
                    Some(Pill::Offline {
                        start: Starting::Failed,
                        ..
                    }) => {
                        "Couldn’t start the service. Check armctl service status or start armageddond yourself."
                    }
                    _ => {
                        "Connect to the background service to check setup. If you run armageddond yourself, the app reconnects automatically."
                    }
                };
                ("Armageddon is offline", lead, Some("app-mark"))
            }
            Step::Problem => ("Setup is incomplete", self.message.unwrap_or(FAILED), None),
            Step::Done => ("", "", None),
        }
    }

    fn rows(&self, cx: &App) -> Vec<Div> {
        let muted = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;
        if let Some(review) = &self.review
            && self.step == Step::Review
        {
            return review
                .rows
                .iter()
                .cloned()
                .enumerate()
                .map(|(i, (title, subtitle, level))| {
                    row(i, cx)
                        .child(
                            v_flex()
                                .min_w_0()
                                .flex_1()
                                .child(text(13., 400, fg, title).truncate())
                                .child(text(12., 400, muted, subtitle).truncate()),
                        )
                        .child(text(13., 400, muted, level).flex_none())
                })
                .collect();
        }
        if !matches!(self.step, Step::Bridges | Step::Ready)
            || !self.store.read(cx).has_bridges_snapshot()
        {
            return vec![];
        }
        self.store
            .read(cx)
            .bridges()
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let name = armageddon_proto::text::cleaned(&b.name, 100);
                let connected =
                    b.enabled && b.hello.is_some() && matches!(b.status, BridgeStatus::Ok { .. });
                let label = match b.status {
                    _ if connected => "Connected",
                    BridgeStatus::Stopped { .. } => "Stopped",
                    BridgeStatus::Starting { .. } => "Starting",
                    BridgeStatus::Degraded { .. } => "Degraded",
                    BridgeStatus::Removing { .. } => "Removing",
                    _ => "Check Settings",
                };
                let status = if connected {
                    States::current(cx).good.foreground.0
                } else {
                    muted
                };
                row(i + usize::from(self.step == Step::Ready), cx)
                    .child(ui::bridge_badge(b, 28., cx))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(text(13., 500, fg, name).truncate())
                            .child(text(13., 400, muted, facts(b)).truncate()),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .flex_none()
                            .when(connected, |s| s.child(icon("circle-check", 16, status)))
                            .child(
                                text(13., 400, status, label).debug_selector(move || label.into()),
                            ),
                    )
            })
            .collect()
    }
    fn tool_button(&self, action: Action, cx: &Context<Self>) -> AnyElement {
        let id = match action {
            Action::Connect(tool) => tool.as_str(),
            Action::Settings => "setup-settings",
            _ => "setup-add",
        };
        let epoch = self.epoch;
        let enabled = self.task.is_none() && self.store.read(cx).can(Capability::Decide);
        div()
            .debug_selector(move || id.into())
            .child(
                ui::button(
                    id,
                    action.label(),
                    ButtonKind::Secondary,
                    ButtonHeight::Regular,
                    if enabled {
                        ButtonState::Ready
                    } else {
                        ButtonState::Disabled
                    },
                    cx,
                )
                .on_click(cx.listener(move |s, _, window, cx| s.act(epoch, action, window, cx))),
            )
            .into_any_element()
    }

    fn tool_rows(&self, rows: &mut Vec<Div>, cx: &Context<Self>) {
        let t = cx.theme();
        let tool = |index, mark, name: &'static str, description: &'static str, action| {
            row(index, cx)
                .min_h(px(57.))
                .child(mark)
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(text(14., 500, t.foreground, name))
                        .child(text(12., 400, t.muted_foreground, description).truncate()),
                )
                .child(self.tool_button(action, cx))
        };
        for builtin in BuiltinBridge::ALL {
            if self
                .store
                .read(cx)
                .bridges()
                .iter()
                .any(|b| b.mode == Mode::Builtin { builtin })
            {
                continue;
            }
            rows.push(tool(
                rows.len(),
                ui::builtin_logo(builtin, 28., cx),
                builtin.label(),
                builtin.description(),
                Action::Connect(builtin),
            ));
        }
        rows.push(tool(
            rows.len(),
            h_flex()
                .size(px(28.))
                .justify_center()
                .rounded(px(7.))
                .border_1()
                .border_color(t.input)
                .child(icon("plus", 16, t.muted_foreground)),
            "Another tool",
            "A program Armageddon runs, or a URL",
            Action::Add,
        ));
    }
}

/// The sample on the approval step is an illustration. No request can originate here.
fn sample(cx: &App) -> Div {
    let t = cx.theme();
    v_flex()
        .w_full()
        .gap(px(12.))
        .py(px(16.))
        .px(px(18.))
        .rounded(px(12.))
        .border_1()
        .border_color(t.border)
        .bg(t.background)
        .debug_selector(|| "setup-preview".into())
        .child(text(15., 600, t.foreground, "Reply to Priya in #payments"))
        .child(
            h_flex()
                .p(px(12.))
                .gap(px(10.))
                .rounded(px(10.))
                .border_1()
                .border_color(States::current(cx).border_subtle.0)
                .child(
                    h_flex()
                        .size(px(28.))
                        .justify_center()
                        .rounded(px(7.))
                        .bg(t.primary)
                        .child(text(11., 600, t.primary_foreground, "Me")),
                )
                .child(
                    text(
                        13.,
                        400,
                        t.foreground,
                        "yep, we see it too. checking the gateway timeouts now",
                    )
                    .min_w_0()
                    .flex_1(),
                ),
        )
        .child(
            h_flex()
                .gap(px(8.))
                .child(
                    h_flex()
                        .h(px(32.))
                        .px(px(14.))
                        .rounded(px(8.))
                        .bg(t.primary)
                        .child(text(13., 500, t.primary_foreground, "Approve")),
                )
                .child(
                    h_flex()
                        .h(px(32.))
                        .px(px(12.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(t.input)
                        .child(text(13., 400, t.foreground, "Edit")),
                ),
        )
}

fn facts(b: &Bridge) -> String {
    let Some(hello) = b.hello.as_ref() else {
        return b.id.to_string();
    };
    let mut parts = Vec::new();
    if let Some(account) = hello.account.as_ref() {
        let name = account
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(account.id.as_str());
        parts.push(format!(
            "Acts as @{}",
            armageddon_proto::text::cleaned(name.trim_start_matches('@'), 100)
        ));
    }
    let n = hello.scopes.len();
    if n != 0 {
        parts.push(if n == 1 {
            "1 scope".into()
        } else {
            format!("{n} scopes")
        });
    }
    if parts.is_empty() {
        b.id.to_string()
    } else {
        parts.join(" · ")
    }
}

fn row(index: usize, cx: &App) -> Div {
    h_flex()
        .relative()
        .min_h(px(44.))
        .flex_none()
        .w_full()
        .px(px(16.))
        .py(px(10.))
        .gap(px(12.))
        .when(index > 0, |s| {
            s.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(1.))
                    .bg(States::current(cx).border_subtle.0),
            )
        })
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, lead, mark) = self.heading(cx);
        let (main, other) = self.actions(cx);
        let (fg, muted, bg) = (
            cx.theme().foreground,
            cx.theme().muted_foreground,
            cx.theme().background,
        );
        let welcome = self.step == Step::Welcome;
        let page: usize = match self.step {
            Step::Bridges => 1,
            Step::Review => 2,
            Step::Ready => 3,
            _ => 0,
        };
        let surface = States::current(cx).surface.0;
        let subtle = States::current(cx).foreground_subtle.0;
        let border = cx.theme().border;
        let mut rows = self.rows(cx);
        if self.step == Step::Bridges && self.store.read(cx).has_bridges_snapshot() {
            self.tool_rows(&mut rows, cx);
        }
        if self.step == Step::Ready {
            let good = States::current(cx).good.foreground.0;
            rows.insert(
                0,
                row(0, cx)
                    .child(icon("check", 16, good))
                    .child(text(13., 500, fg, "Background service").flex_1())
                    .child(text(13., 400, good, "Running")),
            );
        }
        let note = match self.step {
            Step::Bridges if !self.store.read(cx).has_bridges_snapshot() => {
                Some("Waiting for the current bridge list.")
            }
            Step::Bridges => self.message,
            Step::Review
                if self.review.as_ref().is_some_and(|r| {
                    r.rules.kinds.iter().any(|row| row.previous_level.is_some())
                        || r.rules
                            .overrides
                            .iter()
                            .any(|row| row.previous_level.is_some())
                }) =>
            {
                Some(
                    "Review earlier grants in Settings → Autonomy. Only the levels shown here are active.",
                )
            }
            Step::Review if rows.is_empty() => Some("New actions default to Ask."),
            _ => None,
        };
        let epoch = self.epoch;
        let actions = h_flex()
            .mt(px(28.))
            .w_full()
            .when(welcome, |r| r.justify_center())
            .gap(px(8.))
            .children(other.map(|a| self.button(a, false, cx)))
            .when(self.step == Step::Ready, |r| {
                r.child(self.tool_button(Action::Settings, cx))
            })
            .when(!welcome, |r| r.child(div().flex_1()))
            .children(main.map(|a| self.button(a, true, cx)));
        let column = v_flex()
            .w(px(560.))
            .max_w_full()
            .debug_selector(|| "setup-column".into())
            .when(welcome, |s| s.items_center())
            .when(mark.is_some(), |s| {
                s.child(ui::app_mark(56., cx).mb(px(20.)))
            })
            .when(matches!(page, 1 | 2), |s| {
                s.child(text(12., 500, subtle, format!("Step {page} of 2")).mb(px(8.)))
            })
            .child(
                text(if welcome { 28. } else { 24. }, 600, fg, title)
                    .when(welcome, |s| s.text_center())
                    .debug_selector(move || title.into()),
            )
            .when(!lead.is_empty(), |s| {
                s.child(
                    text(if welcome { 15. } else { 14. }, 400, muted, lead)
                        .mt(px(if welcome { 20. } else { 8. }))
                        .w_full()
                        .when(welcome, |s| {
                            s.max_w(px(460.)).line_height(px(23.)).text_center()
                        })
                        .whitespace_normal(),
                )
            })
            .when(self.step == Step::Review && rows.is_empty(), |s| {
                s.child(sample(cx).mt(px(28.)))
            })
            .when(!rows.is_empty(), |s| {
                s.child(
                    v_flex()
                        .id(("setup-rows", page))
                        .w_full()
                        .mt(px(28.))
                        .max_h(px(if page == 2 {
                            240.
                        } else {
                            (f32::from(window.viewport_size().height) - 284.).max(140.)
                        }))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .rounded(px(12.))
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .children(rows),
                )
            })
            .when_some(note, |s, n| {
                s.child(
                    text(13., 400, muted, n)
                        .w_full()
                        .mt(px(12.))
                        .whitespace_normal(),
                )
            })
            .when(main.is_some(), |s| s.child(actions));
        keys::tab_order(v_flex().id("setup"))
            .size_full()
            .window_text(cx)
            .relative()
            .bg(surface)
            .justify_center()
            .items_center()
            .capture_key_down(cx.listener(move |s, e: &gpui::KeyDownEvent, w, cx| {
                if e.keystroke.modifiers != gpui::Modifiers::default() || w.has_active_dialog(cx) {
                    return;
                }
                let mut at = s.scroll.offset();
                let max = s.scroll.max_offset().y;
                match e.keystroke.key.as_str() {
                    "home" => at.y = px(0.),
                    "end" => at.y = -max,
                    "up" => at.y += px(44.),
                    "down" => at.y -= px(44.),
                    "pageup" => at.y += px(200.),
                    "pagedown" => at.y -= px(200.),
                    "enter" | "space" if s.primary.is_focused(w) || s.secondary.is_focused(w) => {
                        w.prevent_default();
                        cx.stop_propagation();
                        if !e.is_held
                            && let Some(action) = if s.secondary.is_focused(w) {
                                other
                            } else {
                                main
                            }
                        {
                            s.act(epoch, action, w, cx);
                        }
                        return;
                    }
                    _ => return,
                }
                at.y = at.y.clamp(-max, px(0.));
                s.scroll.set_offset(at);
                cx.notify();
            }))
            .child(column)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(52.))
                    .child(chrome::drag_area("setup-bar", window, cx)),
            )
    }
}
