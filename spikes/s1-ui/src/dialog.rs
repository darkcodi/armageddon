//! A confirmation dialog, as frame `dialogs` draws them: a short title, one
//! sentence, Cancel and the action, right-aligned, no icon.

use gpui::{App, ParentElement as _, Styled as _, Window, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex};

use crate::shell::text;

pub fn open(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, _, cx| {
        let theme = cx.theme();
        dialog
            .w(px(400.))
            .close_button(false)
            .title(text(15., 600, theme.foreground, "Remove GitLab?"))
            .child(text(
                13.,
                400,
                theme.muted_foreground,
                "Armageddon stops watching pay/api and pay/web and deletes the bridge's settings \
                 and token.",
            ))
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("cancel")
                            .label("Cancel")
                            .secondary()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("remove")
                            .label("Remove")
                            .danger()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    });
}
