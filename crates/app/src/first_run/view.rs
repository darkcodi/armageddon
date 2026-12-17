use super::*;
use crate::{
    api::store::Starting,
    chrome, keys, offline,
    theme::States,
    ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, icon, text},
};
use armageddon_proto::local_api::{BridgeStatus, autonomy::Level};
use gpui::{AnyElement, Div, IntoElement, Render, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Begin,
    Add,
    Later,
    Continue,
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
            Self::Later => "Add later",
            Self::Continue => "Continue",
            Self::Finish | Self::Bypass => "Open Inbox",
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
            Step::Bridges if store.bridges().is_empty() => (Some(Add), Some(Later)),
            Step::Bridges => (Some(Continue), Some(Add)),
            Step::Review => (Some(Finish), None),
            Step::Problem => (Some(Retry), Some(Bypass)),
            Step::Checking | Step::Done => (None, None),
        }
    }

    fn act(&mut self, epoch: u64, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let (main, other) = self.actions(cx);
        if self.epoch != epoch
            || self.task.is_some()
            || window.has_active_dialog(cx)
            || ![main, other].contains(&Some(action))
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
            Action::Later | Action::Continue => {
                window.focus(&self.primary, cx);
                self.read(Read::Rules, cx);
            }
            Action::Finish => self.read(Read::Finish, cx),
        }
    }

    fn button(&self, action: Action, primary: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = if primary { "setup-next" } else { "setup-other" };
        let label = if !primary && action == Action::Add {
            "Add another"
        } else {
            action.label()
        };
        let focus = if primary {
            &self.primary
        } else {
            &self.secondary
        };
        let kind = if primary {
            ButtonKind::Primary
        } else {
            ButtonKind::Secondary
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
            Step::Welcome => (
                "Welcome to Armageddon",
                "Connect Slack, Jira, GitLab and more. By default, Armageddon asks before sending anything.",
                Some("app-mark"),
            ),
            Step::Bridges if self.returning => (
                "Welcome back",
                "Your bridges and rules are still in place. Review how Armageddon can act before opening the Inbox.",
                None,
            ),
            Step::Bridges => (
                "Add your first bridge",
                "A bridge connects one system. Start with the one you use most.",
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
                        "Auto sends without asking. Countdown sends when the timer ends unless you cancel.",
                        Some("shield-check"),
                    )
                } else {
                    (
                        "Approval starts at Ask",
                        "Ask waits for your approval. You can change each action in Settings → Autonomy.",
                        Some("shield-check"),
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
        if let Some(review) = &self.review {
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
        if self.step != Step::Bridges || !self.store.read(cx).has_bridges_snapshot() {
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
                row(i, cx)
                    .child(ui::monogram(&name, 32., cx))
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
                    .left(px(16.))
                    .right_0()
                    .h(px(1.))
                    .bg(cx.theme().border),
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
        let states = States::current(cx);
        let (surface, weak) = (states.surface.0, states.border_strong.0);
        let page: usize = match self.step {
            Step::Review => 2,
            Step::Bridges => 1,
            _ => 0,
        };
        let rows = self.rows(cx);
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
            .mt(px(32.))
            .gap(px(8.))
            .children(other.map(|a| self.button(a, false, cx)))
            .children(main.map(|a| self.button(a, true, cx)));
        let column = v_flex()
            .items_center()
            .w(px(440.))
            .debug_selector(|| "setup-column".into())
            .when_some(mark, |s, name| {
                s.child(
                    h_flex()
                        .justify_center()
                        .size(px(64.))
                        .rounded(px(16.))
                        .bg(surface)
                        .mb(px(24.))
                        .child(icon(name, 28, fg)),
                )
            })
            .child(
                text(22., 600, fg, title)
                    .text_center()
                    .debug_selector(move || title.into()),
            )
            .when(!lead.is_empty(), |s| {
                s.child(
                    text(15., 400, muted, lead)
                        .mt(px(8.))
                        .w_full()
                        .text_center()
                        .whitespace_normal(),
                )
            })
            .when(!rows.is_empty(), |s| {
                s.child(
                    v_flex()
                        .id(("setup-rows", page))
                        .w_full()
                        .mt(px(32.))
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .rounded(px(12.))
                        .bg(surface)
                        .children(rows),
                )
            })
            .when_some(note, |s, n| {
                s.child(
                    text(13., 400, muted, n)
                        .w_full()
                        .mt(px(12.))
                        .text_center()
                        .whitespace_normal(),
                )
            })
            .when(main.is_some(), |s| s.child(actions));
        keys::tab_order(v_flex().id("setup"))
            .size_full()
            .window_text(cx)
            .relative()
            .bg(bg)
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
                    "enter" | "space" => {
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
                h_flex()
                    .absolute()
                    .bottom(px(40.))
                    .gap(px(8.))
                    .children((0..3).map(|i| {
                        div()
                            .size(px(6.))
                            .rounded_full()
                            .bg(if i == page { fg } else { weak })
                    })),
            )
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
