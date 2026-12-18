//! Settings → Appearance (frame `settings-appearance`): one row, Theme, with System, Light and
//! Dark. A choice re-themes every open window at once and is kept on this machine
//! ([`crate::appearance`]); one that couldn't be kept says so under the group.

use gpui::{App, Context, FocusHandle, IntoElement, Render, Window, prelude::*, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::bridge_pages::{group, group_row};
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
        let labels = Appearance::ALL.map(Appearance::label);
        let control = ui::segmented(
            "appearance-theme",
            &labels,
            selected,
            &self.focus,
            |ix, _, cx| theme::choose(Appearance::ALL[ix], cx),
            window,
            cx,
        )
        .debug_selector(|| "appearance-theme".into());
        let row = group_row(true, cx)
            .child(
                text(13., 400, cx.theme().foreground, "Theme")
                    .flex_1()
                    .min_w_0(),
            )
            .child(control);
        v_flex()
            .w_full()
            .max_w(px(super::COLUMN_WIDTH + 80.))
            .mx_auto()
            .px(px(40.))
            .pt(px(12.))
            .pb(px(48.))
            .debug_selector(|| "appearance-page".into())
            .child(group(cx).child(row))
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
