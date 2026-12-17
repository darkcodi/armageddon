//! The terminal occupies the session pane. Tab and Escape belong to the
//! program; the platform focus key moves to the button without pressing it.
use super::{live, session::Session, state};
use crate::{
    keys::FocusLiveControls,
    theme::States,
    ui::{self, ButtonHeight, ButtonKind, ButtonState, text},
};
use gpui::{AnyElement, Context, Focusable as _, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

pub(super) const FOCUS_TIP: &str = if cfg!(target_os = "macos") {
    "⌘F6 moves focus between the terminal and Hand back"
} else {
    "Super+F6 moves focus between the terminal and Hand back"
};

impl Session {
    pub(super) fn live_panel(
        &mut self,
        panel: live::Panel,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let terminal = panel.terminal;
        if let Some(t) = &terminal {
            let focus = self.terminal_style.is_none() && !self.controls.is_focused(w);
            let style = live::style(cx);
            if self.terminal_style.as_ref() != Some(&style) {
                self.terminal_style = Some(style.clone());
                t.update(cx, |term, cx| term.set_style(style, w, cx));
            }
            if focus {
                w.focus(&t.focus_handle(cx), cx);
            }
        } else {
            self.terminal_style = None;
        }
        self.in_terminal = true;
        let theme = cx.theme();
        let tokens = States::current(cx);
        let key = panel.key;
        let controls = ui::button(
            "hand-back",
            "Hand back",
            ButtonKind::Primary,
            ButtonHeight::Main,
            state(panel.closing, true),
            cx,
        )
        .tooltip(FOCUS_TIP)
        .track_focus(&self.controls)
        .debug_selector(|| "hand-back".into())
        .on_click(cx.listener(move |_, _, _, cx| {
            if let Some(owner) = live::owner(cx) {
                owner.update(cx, |s, cx| s.hand_back(&key, cx));
            }
        }));
        let banner = h_flex()
            .w_full()
            .flex_none()
            .gap(px(12.))
            .rounded(px(12.))
            .bg(tokens.surface.0)
            .pl(px(16.))
            .pr(px(12.))
            .py(px(10.))
            .mb(px(12.))
            .child(ui::icon("keyboard", 16, theme.foreground))
            .child(
                h_flex()
                    .flex_1()
                    .gap(px(4.))
                    .child(text(13., 500, theme.foreground, "You're driving"))
                    .child(text(
                        13.,
                        400,
                        theme.muted_foreground,
                        "· the agent is paused",
                    )),
            )
            .child(controls);
        let focused = terminal
            .as_ref()
            .is_some_and(|t| t.focus_handle(cx).is_focused(w));
        let body = div()
            .id("terminal-panel")
            .debug_selector(|| "terminal-panel".into())
            .w_full()
            .min_h_0()
            .flex_1()
            .bg(tokens.code_background.0)
            .rounded(px(12.))
            .border_1()
            .border_color(tokens.border_subtle.0)
            .py(px(16.))
            .px(px(20.))
            .overflow_hidden()
            .when(focused, |v| {
                v.shadow(ui::ring_shadows(theme.ring, theme.background))
            })
            .children(terminal.clone());
        let mut pane = v_flex()
            .size_full()
            .px(px(40.))
            .pb(px(24.))
            .track_focus(&self.focus)
            .key_context("LivePanel")
            .on_action(cx.listener(move |s, _: &FocusLiveControls, w, cx| {
                if let Some(term) = &terminal
                    && s.controls.is_focused(w)
                {
                    w.focus(&term.focus_handle(cx), cx);
                } else {
                    s.controls.focus(w, cx);
                }
                cx.notify();
            }));
        if let Some(page) = super::session::get(&self.id, cx) {
            pane = pane.child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .pt(px(28.))
                    .pb(px(24.))
                    .child(self.title(&page.head, true, cx))
                    .child(ui::button(
                        "session-menu",
                        "…",
                        ButtonKind::Plain,
                        ButtonHeight::Regular,
                        ButtonState::Disabled,
                        cx,
                    )),
            );
        }
        pane.child(banner)
            .when_some(panel.note, |v, note| {
                v.child(text(13., 400, theme.muted_foreground, note).mb(px(12.)))
            })
            .child(body)
            .into_any_element()
    }
}
