use super::{Key, Owner};
use crate::{keys::Dismiss, theme::States, ui};
use gpui::{AnyElement, App, MouseButton, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex};

fn dismiss(key: Key, cx: &mut App) {
    cx.global::<Owner>()
        .0
        .clone()
        .update(cx, |center, cx| center.dismiss(key, cx));
}

fn view(key: Key, cx: &mut App) {
    // Give GPUI the window back before inspecting either window.
    cx.defer(move |cx| {
        cx.global::<Owner>()
            .0
            .clone()
            .update(cx, |center, cx| center.view(key, cx));
    });
}

pub(crate) fn overlay(window: &mut Window, cx: &mut App, left: f32) -> Option<AnyElement> {
    if !cx.has_global::<Owner>() || window.has_active_dialog(cx) {
        return None;
    }
    let center = cx.try_global::<Owner>()?.0.read(cx);
    let t = center.current.as_ref()?;
    let key = t.key;
    if window.window_handle().window_id() != key.window {
        return None;
    }
    let theme = cx.theme();
    let icon = if t.success {
        ui::icon("circle-check", 16, States::current(cx).good.foreground.0)
    } else {
        ui::icon("info", 16, theme.muted_foreground)
    };
    let focus = t.focus.clone();
    let button = div()
        .id(format!("notice-view-{}-{}", key.connection, key.seq))
        .debug_selector(|| "notice-view".into())
        .track_focus(&focus)
        .relative()
        .flex()
        .items_center()
        .h(px(24.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(theme.secondary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.secondary_hover))
        .active(|s| s.bg(theme.secondary_active))
        .child(ui::text(12., 500, theme.foreground, "View"))
        .when(ui::ring_shown(&focus, window), |s| {
            s.child(ui::focus_ring_over(6., theme.popover, cx))
        })
        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
            focus.focus(w, cx);
            cx.stop_propagation()
        })
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            view(key, cx)
        })
        .on_action(move |_: &Dismiss, _, cx| {
            cx.stop_propagation();
            dismiss(key, cx)
        })
        // In capture, with prevent_default, so GPUI never also clicks View on the key's release.
        .capture_key_down(move |e, w, cx| {
            if !e.keystroke.modifiers.modified() {
                match e.keystroke.key.as_str() {
                    "enter" | "space" => {
                        w.prevent_default();
                        cx.stop_propagation();
                        if !e.is_held {
                            view(key, cx)
                        }
                    }
                    "escape" => {
                        cx.stop_propagation();
                        dismiss(key, cx)
                    }
                    _ => {}
                }
            }
        });
    Some(
        div()
            .absolute()
            .left(px(left))
            .right_0()
            .bottom(px(24.))
            .flex()
            .justify_center()
            .child(
                h_flex()
                    .id("notice")
                    .occlude()
                    .min_h(px(44.))
                    .pl(px(16.))
                    .pr(px(8.))
                    .py(px(8.))
                    .gap(px(12.))
                    .rounded(px(12.))
                    .bg(theme.popover)
                    .shadow_lg()
                    .child(icon)
                    .child(ui::text(13., 400, theme.foreground, t.line.clone()))
                    .when(!t.unavailable, |s| s.child(button)),
            )
            .into_any_element(),
    )
}
