//! Settings → Appearance. The previews use the actual light and dark palette.
//! A choice applies across windows immediately and is kept on this machine.
use gpui::{
    App, Context, FocusHandle, IntoElement, Render, Window, div, linear_color_stop,
    linear_gradient, prelude::*, px, rgb,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::appearance::Appearance;
use crate::theme::{self, Chosen, States};
use crate::ui::{self, text};

/// Under the group when the last choice couldn't be kept.
pub const NOT_KEPT: &str = "Couldn't keep this choice. It lasts until Armageddon quits.";

pub(super) struct Page {
    focus: FocusHandle,
}

impl Page {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
        }
    }
}

fn chosen(cx: &App) -> (Appearance, bool) {
    cx.try_global::<Chosen>()
        .map_or((Appearance::System, true), |c| (c.appearance, c.kept))
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (appearance, kept) = chosen(cx);
        let selected = Appearance::ALL
            .iter()
            .position(|a| *a == appearance)
            .unwrap_or(0);
        let t = cx.theme();
        let control = h_flex()
            .id("appearance-theme")
            .relative()
            .w_full()
            .gap(px(14.))
            .track_focus(&self.focus)
            .debug_selector(|| "appearance-theme".into())
            .on_key_down(move |event, _, cx| {
                let next = match event.keystroke.key.as_str() {
                    "left" => selected.checked_sub(1),
                    "right" => (selected + 1 < Appearance::ALL.len()).then_some(selected + 1),
                    _ => None,
                };
                if let Some(ix) = next {
                    theme::choose(Appearance::ALL[ix], cx);
                }
            })
            .children(Appearance::ALL.into_iter().enumerate().map(|(i, kind)| {
                let chosen = kind == appearance;
                let dark = kind == Appearance::Dark;
                let line = rgb(if dark { 0x3a3734 } else { 0xe7e5e4 });
                let ink = rgb(match kind {
                    Appearance::Light => 0x1c1917,
                    Appearance::Dark => 0xf5f5f4,
                    Appearance::System => 0x78716c,
                });
                let preview = h_flex()
                    .h(px(96.))
                    .w_full()
                    .border_1()
                    .border_color(line)
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(rgb(if dark { 0x161514 } else { 0xffffff }))
                    .when(kind == Appearance::System, |d| {
                        d.bg(linear_gradient(
                            135.,
                            linear_color_stop(rgb(0xffffff), 0.5),
                            linear_color_stop(rgb(0x161514), 0.501),
                        ))
                    })
                    .child(
                        v_flex()
                            .w(gpui::relative(0.30))
                            .h_full()
                            .gap(px(5.))
                            .px(px(8.))
                            .py(px(10.))
                            .bg(rgb(if dark { 0x1f1e1c } else { 0xf5f5f4 }))
                            .children([1., 0.72, 0.84].map(|n| {
                                div()
                                    .w(gpui::relative(n))
                                    .h(px(5.))
                                    .rounded(px(3.))
                                    .bg(line)
                            })),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .px(px(10.))
                            .py(px(12.))
                            .gap(px(6.))
                            .child(
                                div()
                                    .w(gpui::relative(0.6))
                                    .h(px(7.))
                                    .rounded(px(3.))
                                    .bg(ink),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(30.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(line),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(20.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(line),
                            ),
                    );
                v_flex()
                    .id(("theme", i))
                    .debug_selector(move || format!("theme-{i}"))
                    .flex_1()
                    .min_w_0()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(if chosen { t.foreground } else { t.border })
                    .cursor_pointer()
                    .hover(|s| s.bg(t.list_hover))
                    .child(preview)
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .px(px(2.))
                            .child(ui::radio_mark(chosen, cx))
                            .child(text(13., 500, t.foreground, kind.label())),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.focus.focus(w, cx);
                        theme::choose(kind, cx);
                    }))
            }))
            .when(ui::ring_shown(&self.focus, window), |s| {
                s.child(ui::focus_ring_over(12., t.background, cx))
            });
        v_flex()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px(px(32.))
            .pb(px(56.))
            .debug_selector(|| "appearance-page".into())
            .child(text(
                14.,
                400,
                t.muted_foreground,
                "The theme applies to all windows at once.",
            ))
            .child(
                text(15., 600, t.foreground, "Theme")
                    .mt(px(24.))
                    .mb(px(10.)),
            )
            .child(control)
            .when(!kept, |s| {
                s.child(
                    h_flex().mt(px(8.)).mx(px(16.)).child(
                        text(12., 400, States::current(cx).failed.foreground.0, NOT_KEPT)
                            .debug_selector(|| "appearance-not-kept".into()),
                    ),
                )
            })
    }
}

#[cfg(test)]
mod tests;
