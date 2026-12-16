//! Confirmation dialogs (frame `dialogs`): a short title, one sentence, Cancel and the action,
//! which names what happens. Drawn on gpui-component's dialog layer (its overlay, Escape and
//! focus trap), in the mock's `.dialog`: 440 wide, 24 in, rounded 14, the popover's fill and
//! the window's shadow.

use std::rc::Rc;

use gpui::{
    App, BoxShadow, InteractiveElement as _, ParentElement as _, Styled as _, Window, hsla, point,
    px,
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
fn shadow(dark: bool) -> Vec<BoxShadow> {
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
pub fn confirm(confirm: Confirm, window: &mut Window, cx: &mut App) {
    let confirm = Rc::new(confirm);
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
        .on_click(move |_, window, cx| {
            window.close_dialog(cx);
            act(window, cx);
        });
        dialog
            .w(px(440.))
            .close_button(false)
            .centered()
            .p(px(24.))
            .bg(theme.popover)
            .border_0()
            .rounded(px(14.))
            .shadow(shadow(theme.mode.is_dark()))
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
}
