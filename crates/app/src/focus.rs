//! Focus belongs to the daemon. Only an Inbox snapshot or push can change
//! which rows are held. The clock just paints the time left in the tools.
use super::*;
use crate::{
    api::{client::CallError, inbox::Period},
    clock::Clock,
};
use armageddon_proto::local_api::{
    Capability,
    attention::{StartFocus, StopFocus},
};
use gpui::{MouseButton, Task};
use gpui_component::WindowExt as _;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct State {
    connection: u64,
    epoch: u64,
    period: Option<Period>,
    start: bool,
    stop: bool,
}

fn live(cx: &App) -> Option<State> {
    let s = Store::global(cx)?;
    let s = s.read(cx);
    if !s.has_inbox_snapshot() {
        return None;
    }
    let inbox = s.inbox()?;
    Some(State {
        connection: s.client().connection()?,
        epoch: inbox.epoch(),
        period: inbox.period(),
        start: s.can(Capability::Decide),
        stop: s.can(Capability::Operate),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Start(Option<u32>),
    End,
}

impl State {
    fn choices(self) -> Vec<(Choice, &'static str, &'static str)> {
        let mut items = vec![];
        let active = self.period.is_some();
        if active && self.stop {
            items.push((Choice::End, "focus-stop", "End focus"));
        }
        if self.start {
            items.push((
                Choice::Start(None),
                "focus-default",
                if active {
                    "Restart with default duration"
                } else {
                    "Start focus"
                },
            ));
            for (minutes, id, label, restart) in [
                (30, "focus-30", "Focus for 30 min", "Restart for 30 min"),
                (60, "focus-60", "Focus for 1 h", "Restart for 1 h"),
                (120, "focus-120", "Focus for 2 h", "Restart for 2 h"),
            ] {
                items.push((
                    Choice::Start(Some(minutes)),
                    id,
                    if active { restart } else { label },
                ));
            }
        }
        items
    }
}

pub(super) struct Tool {
    button: FocusHandle,
    panel: FocusHandle,
    previous: Option<FocusHandle>,
    menu: Option<State>,
    index: usize,
    visit: u64,
    request: u64,
    pending: Option<State>,
    error: Option<&'static str>,
    tick: Option<(jiff::Timestamp, Task<()>)>,
}

impl Tool {
    pub fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            button: cx.focus_handle().tab_index(4).tab_stop(true),
            panel: cx.focus_handle(),
            previous: None,
            menu: None,
            index: 0,
            visit: 0,
            request: 0,
            pending: None,
            error: None,
            tick: None,
        }
    }
}

pub(super) fn modal(w: &mut Window, cx: &mut App) -> bool {
    matches!(w.root::<gpui_component::Root>(), Some(Some(_))) && w.has_active_dialog(cx)
}

fn minutes(until: jiff::Timestamp, now: jiff::Timestamp) -> (String, Duration) {
    let ns = until.as_nanosecond() - now.as_nanosecond();
    if ns <= 0 {
        return ("Checking…".into(), Duration::from_secs(60));
    }
    const MIN: i128 = 60_000_000_000;
    let m = (ns - 1) / MIN + 1;
    let text = match (m / 60, m % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    };
    (text, Duration::from_nanos(((ns - 1) % MIN + 1) as u64))
}

impl Shell {
    pub(super) fn watch_attention(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        cx.observe_window_activation(w, |s, w, cx| {
            if s.focus_menu_open() && !w.is_window_active() {
                s.close_focus(w, cx);
            }
        })
        .detach();
        cx.on_blur(&self.attention.panel, w, |s, w, cx| {
            if s.focus_menu_open() {
                s.close_focus(w, cx);
            }
        })
        .detach();
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, w, |s, _, w, cx| {
                let now = live(cx);
                if s.attention.pending.is_some() && s.attention.pending != now {
                    s.attention.pending = None;
                }
                if s.attention.menu.is_some() && s.attention.menu != now {
                    s.close_focus(w, cx);
                }
            })
            .detach();
        }
    }

    pub(crate) fn focus_menu_open(&self) -> bool {
        self.attention.menu.is_some()
    }

    fn close_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let tool = &mut self.attention;
        tool.menu = None;
        tool.error = None;
        if let Some(old) = tool.previous.take()
            && tool.panel.is_focused(w)
            && !modal(w, cx)
        {
            old.focus(w, cx);
        }
        cx.notify();
    }

    pub(super) fn show_focus(&mut self, _: &ShowFocus, w: &mut Window, cx: &mut Context<Self>) {
        if self.focus_menu_open() {
            self.close_focus(w, cx);
            return;
        }
        let Some(state) = live(cx) else { return };
        if self.palette_open() || modal(w, cx) || state.choices().is_empty() || self.overlay_open {
            return;
        }
        let tool = &mut self.attention;
        tool.visit += 1;
        tool.menu = Some(state);
        tool.index = 0;
        tool.previous = w.focused(cx);
        tool.panel.focus(w, cx);
        cx.notify();
    }

    pub(super) fn two_hours(&self, cx: &App) -> Option<(State, &'static str)> {
        let state = live(cx)?;
        (state.start && self.attention.pending.is_none()).then_some((
            state,
            if state.period.is_some() {
                "Restart focus for 2 h"
            } else {
                "Focus for 2 h"
            },
        ))
    }

    pub(super) fn start_two_hours(&mut self, state: State, w: &mut Window, cx: &mut Context<Self>) {
        if live(cx) == Some(state) && !self.focus_menu_open() {
            self.show_focus(&ShowFocus, w, cx);
            self.choose_focus(self.attention.visit, Choice::Start(Some(120)), w, cx);
        }
    }

    fn choose_focus(&mut self, visit: u64, choice: Choice, w: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let Some(state) = self.attention.menu else {
            return;
        };
        if self.attention.visit != visit
            || !self.attention.panel.is_focused(w)
            || self.attention.pending.is_some()
            || live(cx) != Some(state)
            || modal(w, cx)
            || !state.choices().iter().any(|(c, _, _)| choice == *c)
        {
            return;
        }
        self.attention.pending = Some(state);
        self.attention.error = None;
        self.attention.request += 1;
        let request = self.attention.request;
        cx.notify();
        let call = store.update(cx, |s, _| match choice {
            Choice::Start(minutes) => {
                futures::future::Either::Left(s.call(&StartFocus { minutes }))
            }
            Choice::End => futures::future::Either::Right(s.call(&StopFocus {})),
        });
        cx.spawn_in(w, async move |this, cx| {
            use futures::future::Either;
            let result = match call {
                Either::Left(f) => f.await.map(drop),
                Either::Right(f) => f.await.map(drop),
            };
            // A Push can precede or follow the reply. Never install an answer
            // over it, and never leave an unconfirmed change spinning forever.
            let message = match result {
                Ok(()) => {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    "Couldn't confirm Focus. Check the Inbox."
                }
                Err(CallError::Api(e))
                    if e.code == armageddon_proto::local_api::ApiErrorCode::Forbidden =>
                {
                    "You don't have permission to change Focus."
                }
                Err(_) => "Couldn't confirm the change. Check Focus before trying again.",
            };
            this.update_in(cx, |s, _, cx| {
                let t = &mut s.attention;
                if t.request == request && t.pending == Some(state) {
                    t.pending = None;
                    if t.menu == Some(state) && t.visit == visit {
                        t.error = Some(message);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn tools(
        &mut self,
        w: &mut Window,
        offline: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = live(cx);
        let until = state.and_then(|s| s.period).map(|p| p.until);
        let label = until.map(|end| {
            let (label, wait) = minutes(end, Clock::current(cx));
            if self.attention.tick.as_ref().map(|t| t.0) != Some(end) {
                self.attention.tick = Some((
                    end,
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        this.update(cx, |s, cx| {
                            s.attention.tick = None;
                            cx.notify();
                        })
                        .ok();
                    }),
                ));
            }
            label
        });
        if until.is_none() {
            self.attention.tick = None;
        }
        let home = self.place == Place::Home;
        let controls = chrome::draws_controls(w);
        let toggle = Self::is_narrow(w) || !self.sidebar_shown;
        if !home && !controls && !toggle && !offline && label.is_none() {
            return None;
        }
        let drag = chrome::drag_area("content-bar", w, cx);
        let enabled = state.is_some_and(|s| s.start || s.stop && s.period.is_some());
        let t = cx.theme();
        let fg = t.sidebar_foreground;
        let expanded = home && !offline;
        let show_focus = home || label.is_some();
        let tool = h_flex()
            .id("focus-tool")
            .debug_selector(|| "focus-tool".into())
            .h(px(34.))
            .min_w(px(34.))
            .flex_none()
            .justify_center()
            .gap(px(8.))
            .rounded(px(8.))
            .when(expanded || label.is_some(), |d| {
                d.px(px(12.)).border_1().border_color(t.border)
            })
            .child(icon("moon", 15, fg))
            .when(expanded && label.is_none(), |d| {
                d.child(text(13., 400, fg, "Start focus"))
            })
            .when_some(label, |d, s| {
                let name = s.clone();
                d.bg(t.secondary).child(
                    text(13., 500, fg, format!("Focus · {s} left"))
                        .tabular()
                        .debug_selector(move || name),
                )
            })
            .when(enabled, |b| {
                b.track_focus(&self.attention.button)
                    .focus_ring(cx)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.secondary_hover))
                    .on_mouse_down(MouseButton::Left, |_, w, cx| {
                        w.prevent_default();
                        cx.stop_propagation()
                    })
                    .on_click(cx.listener(|s, _, w, cx| s.show_focus(&ShowFocus, w, cx)))
            })
            .when(!enabled, |b| b.opacity(0.5));
        Some(
            h_flex()
                .relative()
                .flex_none()
                .h(px(if home { 59. } else { BAR_HEIGHT }))
                .pl(px(if toggle { PAST_TOGGLE } else { 28. }))
                .pr(px(if controls { 12. } else { 28. }))
                .gap(px(12.))
                .when(home, |row| {
                    row.border_b_1()
                        .border_color(States::current(cx).border_subtle.0)
                })
                .child(drag)
                .when(home, |row| row.child(self.search_button(w, expanded, cx)))
                .child(div().flex_grow(1.))
                .when(show_focus, |row| row.child(tool))
                .when(controls, |row| row.child(chrome::window_controls(w, cx)))
                .into_any_element(),
        )
    }

    pub(super) fn focus_menu(&self, w: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tool = &self.attention;
        let state = tool.menu?;
        if modal(w, cx) {
            return None;
        }
        let visit = tool.visit;
        let t = cx.theme();
        let items = state.choices();
        let n = items.len();
        let mut panel = v_flex()
            .id("focus-menu")
            .debug_selector(|| "focus-menu".into())
            .key_context("FocusMenu")
            .track_focus(&tool.panel)
            .absolute()
            .top(px(52.))
            .right(px(if chrome::draws_controls(w) { 100. } else { 12. }))
            .w(px(232.))
            .p(px(4.))
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .bg(t.popover)
            .shadow_lg()
            .occlude()
            .on_action(cx.listener(|s, _: &Dismiss, w, cx| s.close_focus(w, cx)))
            .on_action(cx.listener(move |s, _: &FocusNext, _, cx| s.move_focus(1, n, cx)))
            .on_action(cx.listener(move |s, _: &FocusPrevious, _, cx| s.move_focus(n - 1, n, cx)))
            .on_key_down(cx.listener(move |s, e: &gpui::KeyDownEvent, w, cx| {
                if s.attention.visit != visit
                    || e.keystroke.modifiers.modified()
                    || e.prefer_character_input
                {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "up" => s.move_focus(n - 1, n, cx),
                    "down" => s.move_focus(1, n, cx),
                    // Home and End, as every menu: the first and the last.
                    "home" => s.focus_at(0, cx),
                    "end" => s.focus_at(n - 1, cx),
                    "enter" | "space" if !e.is_held => {
                        if let Some(&(choice, _, _)) = state.choices().get(s.attention.index) {
                            s.choose_focus(visit, choice, w, cx)
                        }
                    }
                    _ => {}
                }
                cx.stop_propagation();
            }));
        if tool.pending.is_some() {
            panel = panel.child(
                text(13., 400, t.muted_foreground, "Updating Focus…")
                    .debug_selector(|| "focus-pending".into())
                    .p(px(8.)),
            );
        } else {
            for (i, (choice, id, label)) in items.into_iter().enumerate() {
                panel = panel.child(
                    h_flex()
                        .id((id, visit as usize))
                        .debug_selector(move || id.into())
                        .h(px(30.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(i == tool.index, |b| b.bg(t.accent))
                        .hover(|b| b.bg(t.secondary_hover))
                        .child(text(13., 400, t.foreground, label))
                        .on_mouse_down(MouseButton::Left, |_, w, cx| {
                            w.prevent_default();
                            cx.stop_propagation()
                        })
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.choose_focus(visit, choice, w, cx)),
                        ),
                );
            }
        }
        if let Some(msg) = tool.error {
            panel = panel.child(
                text(13., 400, States::current(cx).failed.foreground.0, msg)
                    .p(px(8.))
                    .debug_selector(|| "focus-error".into()),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .id("focus-outside")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, w, cx| {
                            w.prevent_default();
                            cx.stop_propagation()
                        })
                        .on_click(cx.listener(|s, _, w, cx| s.close_focus(w, cx))),
                )
                .child(panel)
                .into_any_element(),
        )
    }

    fn focus_at(&mut self, index: usize, cx: &mut Context<Self>) {
        self.attention.index = index;
        cx.notify();
    }

    fn move_focus(&mut self, delta: usize, n: usize, cx: &mut Context<Self>) {
        self.attention.index = (self.attention.index + delta) % n;
        cx.notify();
    }
}

#[test]
fn clock_rounds_up_and_never_goes_negative() {
    let end = "2026-12-15T12:56:00Z".parse().unwrap();
    for (at, label) in [
        ("10:56:00", "2 h"),
        ("11:24:01", "1 h 32 min"),
        ("12:55:59", "1 min"),
        ("12:56:00", "Checking…"),
        ("12:57:00", "Checking…"),
    ] {
        assert_eq!(
            minutes(end, format!("2026-12-15T{at}Z").parse().unwrap()).0,
            label
        );
    }
}
