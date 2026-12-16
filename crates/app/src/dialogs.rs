//! Confirmation dialogs (frame `dialogs`): a short title, one sentence, Cancel and the action,
//! which names what happens. Drawn on gpui-component's dialog layer (its overlay, Escape and
//! focus trap), in the mock's `.dialog`: 440 wide, 24 in, rounded 14, the popover's fill and
//! the window's shadow.

use std::rc::Rc;

use gpui::{
    App, BoxShadow, FocusHandle, InteractiveElement as _, ParentElement as _, Styled as _, Window,
    hsla, point, px,
};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};

use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, text};

/// What the action does once confirmed.
pub type OnConfirm = Rc<dyn Fn(&mut Window, &mut App)>;

/// Whether the action's button takes the click, asked at every draw.
pub type StateNow = Rc<dyn Fn(&App) -> ButtonState>;

pub struct Confirm {
    pub title: String,
    pub body: String,
    /// The action's button, which names what happens: "Remove", "Regenerate".
    pub action: &'static str,
    /// Whether the action's button takes the click (see `store::acting`), asked each time the
    /// dialog draws: the daemon can go, or the capability be lost, while it is open.
    pub state: StateNow,
    pub on_confirm: OnConfirm,
}

/// The mock's `--shadow-window`: a hairline ring, and a long soft drop.
pub(crate) fn shadow(dark: bool) -> Vec<BoxShadow> {
    let (ring, drop) = if dark { (0.6, 0.55) } else { (0.14, 0.2) };
    vec![
        BoxShadow {
            color: hsla(0., 0., 0., ring),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(0.5),
            inset: false,
        },
        BoxShadow {
            color: hsla(0., 0., 0., drop),
            offset: point(px(0.), px(24.)),
            blur_radius: px(64.),
            spread_radius: px(0.),
            inset: false,
        },
    ]
}

/// The mock's `--shadow-popover`: a hairline ring, and a shorter soft drop.
pub(crate) fn popover_shadow(dark: bool) -> Vec<BoxShadow> {
    let (ring, drop) = if dark { (0.6, 0.45) } else { (0.12, 0.14) };
    vec![
        BoxShadow {
            color: hsla(0., 0., 0., ring),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(0.5),
            inset: false,
        },
        BoxShadow {
            color: hsla(0., 0., 0., drop),
            offset: point(px(0.), px(12.)),
            blur_radius: px(32.),
            spread_radius: px(0.),
            inset: false,
        },
    ]
}

/// The dialog's box, as the frame draws it: title, sentence and the two buttons.
pub fn body(confirm: &Confirm, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    v_flex()
        .child(text(15., 600, theme.foreground, confirm.title.clone()).line_height(px(22.)))
        .child(
            text(13., 400, theme.muted_foreground, confirm.body.clone())
                .mt(px(8.))
                .whitespace_normal(),
        )
}

/// Opens `confirm` over the window. Cancel or Escape closes it; the action closes it and acts.
///
/// The keyboard: the dialog opens with the focus on Cancel, the safe one (gpui-component focuses
/// the first button, with no ring until Tab moves it), and Tab goes on to the action. Enter
/// presses the focused button: the action only when it is Ready, as a click would; an action
/// that isn't Ready takes no Enter, and the dialog stays. Gives the buttons' focus, Cancel's
/// first.
pub fn confirm(confirm: Confirm, window: &mut Window, cx: &mut App) -> [FocusHandle; 2] {
    let confirm = Rc::new(confirm);
    let cancel_focus = cx.focus_handle().tab_stop(true);
    let action_focus = cx.focus_handle().tab_stop(true);
    let focus = [cancel_focus.clone(), action_focus.clone()];
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let cancel = ui::button(
            "dialog-cancel",
            "Cancel",
            ButtonKind::Secondary,
            ButtonHeight::Regular,
            ButtonState::Ready,
            cx,
        )
        .track_focus(&cancel_focus)
        .on_click(|_, window, cx| window.close_dialog(cx));
        let act = confirm.on_confirm.clone();
        let action = ui::button(
            "dialog-action",
            confirm.action,
            ButtonKind::Danger,
            ButtonHeight::Regular,
            (confirm.state)(cx),
            cx,
        )
        .track_focus(&action_focus)
        .on_click(move |_, window, cx| {
            window.close_dialog(cx);
            act(window, cx);
        });
        // Enter: the dialog's own binding, answered for the focused button.
        let enter = {
            let confirm = confirm.clone();
            let action_focus = action_focus.clone();
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                if !action_focus.is_focused(window) {
                    // Cancel, or nothing of the dialog's: it closes, and nothing is done.
                    return true;
                }
                if (confirm.state)(cx) != ButtonState::Ready {
                    return false;
                }
                // The dialog closes once this answers true; the action runs after, as a
                // click's does.
                let act = confirm.on_confirm.clone();
                window.defer(cx, move |window, cx| act(window, cx));
                true
            }
        };
        dialog
            .w(px(440.))
            .close_button(false)
            .centered()
            .p(px(24.))
            .bg(theme.popover)
            .border_0()
            .rounded(px(14.))
            .shadow(shadow(theme.mode.is_dark()))
            .on_ok(enter)
            .child(body(&confirm, cx).debug_selector(|| "dialog-body".into()))
            .footer(
                h_flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        gpui::div()
                            .debug_selector(|| "dialog-cancel".into())
                            .child(cancel),
                    )
                    .child(
                        gpui::div()
                            .debug_selector(|| "dialog-action".into())
                            .child(action),
                    ),
            )
    });
    focus
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use gpui::{AppContext as _, IntoElement, Render, TestAppContext, VisualTestContext};
    use gpui_component::Root;

    use super::*;

    struct Behind;

    impl Render for Behind {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            gpui::div().size_full()
        }
    }

    struct Opened<'a> {
        cx: &'a mut VisualTestContext,
        acted: Rc<Cell<u32>>,
        /// The action's state, read as the dialog reads it.
        state: Rc<Cell<ButtonState>>,
        cancel: FocusHandle,
        action: FocusHandle,
    }

    /// A window with a confirm dialog open over it.
    fn opened(cx: &mut TestAppContext) -> Opened<'_> {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let behind = cx.new(|_| Behind);
            Root::new(behind, window, cx)
        });
        let acted = Rc::new(Cell::new(0));
        let state = Rc::new(Cell::new(ButtonState::Ready));
        let (count, now) = (acted.clone(), state.clone());
        let [cancel, action] = cx.update(|window, cx| {
            confirm(
                Confirm {
                    title: "Remove GitLab?".into(),
                    body: "Its scopes stop being watched.".into(),
                    action: "Remove",
                    state: Rc::new(move |_| now.get()),
                    on_confirm: Rc::new(move |_, _| count.set(count.get() + 1)),
                },
                window,
                cx,
            )
        });
        cx.run_until_parked();
        Opened {
            cx,
            acted,
            state,
            cancel,
            action,
        }
    }

    impl Opened<'_> {
        fn press(&mut self, keys: &str) {
            self.cx.simulate_keystrokes(keys);
            self.cx.run_until_parked();
        }

        fn open(&mut self) -> bool {
            self.cx.update(|window, cx| window.has_active_dialog(cx))
        }

        fn focused(&mut self, focus: &FocusHandle) -> bool {
            self.cx.update(|window, _| focus.is_focused(window))
        }
    }

    #[gpui::test]
    fn tab_to_the_action_then_enter_acts_once(cx: &mut TestAppContext) {
        let mut o = opened(cx);
        o.press("tab");
        o.press("enter");
        assert_eq!(o.acted.get(), 1);
        assert!(!o.open());
    }

    /// It opens with the focus on Cancel: Enter then closes it and does nothing.
    #[gpui::test]
    fn enter_on_opening_cancels(cx: &mut TestAppContext) {
        let mut o = opened(cx);
        o.press("enter");
        assert_eq!(o.acted.get(), 0);
        assert!(!o.open());
    }

    /// Cancel has the focus on opening, and the first Tab goes to the action: the order they
    /// are drawn in.
    #[gpui::test]
    fn the_first_tab_reaches_the_action(cx: &mut TestAppContext) {
        let mut o = opened(cx);
        let (cancel, action) = (o.cancel.clone(), o.action.clone());
        assert!(o.focused(&cancel));
        o.press("tab");
        assert!(o.focused(&action));
        assert_eq!(o.acted.get(), 0);
    }

    /// An action that isn't Ready takes no Enter, as it takes no click: the dialog stays. The
    /// state can change while the action has the focus (the daemon goes, a call is out).
    #[gpui::test]
    fn an_action_not_ready_takes_no_enter(cx: &mut TestAppContext) {
        let mut o = opened(cx);
        let action = o.action.clone();
        o.press("tab");
        for state in [ButtonState::Disabled, ButtonState::Busy] {
            o.state.set(state);
            assert!(o.focused(&action));
            o.press("enter");
            assert_eq!(o.acted.get(), 0, "{state:?}");
            assert!(o.open(), "{state:?}");
        }
    }
}
