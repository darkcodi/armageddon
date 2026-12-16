//! The small pieces every screen draws with: text at DESIGN's sizes, icons at DESIGN's strokes,
//! the focus ring, the state glyphs and the source monogram.

use std::sync::Arc;

use gpui::{
    App, BoxShadow, FontFeatures, FontWeight, Hsla, IntoElement, ParentElement as _, SharedString,
    Styled, div, point, px, svg,
};
use gpui_component::ActiveTheme as _;

use crate::assets::{DISPLAY, SANS, icon_path};
use crate::identity;
use crate::model::WorkstreamState;
use crate::theme::States;

/// Text at one of DESIGN's sizes (13/20, 12/16, 15/22, 22/28, 28/32) and a weight. From 20 px it
/// is set in Inter Display (DESIGN §Type).
pub fn text(size: f32, weight: u16, color: Hsla, s: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(size))
        .line_height(px(line_height(size)))
        .font_weight(FontWeight(f32::from(weight)))
        .font_family(if size >= 20. { DISPLAY } else { SANS })
        .text_color(color)
        .child(s.into())
}

/// DESIGN §Type's line height for a size.
pub fn line_height(size: f32) -> f32 {
    match size as u32 {
        12 => 16.,
        13 => 20.,
        15 => 22.,
        22 => 28.,
        28 => 32.,
        _ => (size * 1.4).round(),
    }
}

/// An icon at one of DESIGN's sizes (12, 14, 16, 20, 28), in `color`.
pub fn icon(name: &str, size: u32, color: Hsla) -> gpui::Svg {
    svg()
        .path(icon_path(name, size))
        .size(px(size as f32))
        .flex_none()
        .text_color(color)
}

pub trait StyledExt: Styled + Sized {
    /// A window's text: Inter 13, the theme's foreground, and the emoji font behind it.
    fn window_text(mut self, cx: &App) -> Self {
        self.text_style().font_fallbacks = Some(crate::assets::fallbacks());
        self.font_family(SANS)
            .text_size(px(13.))
            .text_color(cx.theme().foreground)
    }

    /// Tabular figures, for numbers that line up.
    fn tabular(self) -> Self {
        self.font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
    }

    /// DESIGN §Accessibility's focus ring, 2 px of `ring` outside a 2 px gap, shown while the
    /// element has keyboard focus (focus that came from a click shows none).
    fn focus_ring(self, cx: &App) -> Self
    where
        Self: gpui::InteractiveElement,
    {
        let theme = cx.theme();
        let (ring, gap) = (theme.ring, theme.background);
        self.focus_visible(move |s| s.shadow(ring_shadows(ring, gap)))
    }
}

/// The focus ring as two hard shadows, painted in order: the ring, then the gap over its inner
/// half.
pub fn ring_shadows(ring: Hsla, gap: Hsla) -> Vec<BoxShadow> {
    let hard = |color: Hsla, spread: f32| BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(spread),
        inset: false,
    };
    vec![hard(ring, 4.), hard(gap, 2.)]
}

impl<T: Styled> StyledExt for T {}

/// A workstream's state glyph, in a 16 px box (DESIGN §Icons).
pub fn state_glyph(state: WorkstreamState, cx: &App) -> gpui::Div {
    let colour = state_colour(state, cx);
    let inner = match state {
        WorkstreamState::NeedsYou => dot(colour).into_any_element(),
        WorkstreamState::Working => icon("ws-doing", 16, colour).into_any_element(),
        WorkstreamState::Waiting => icon("clock", 16, colour).into_any_element(),
        WorkstreamState::Next => icon("circle", 16, colour).into_any_element(),
        WorkstreamState::Done => icon("circle-check", 16, colour).into_any_element(),
    };
    glyph_box().child(inner)
}

/// A state glyph's colour, wherever it's drawn: its state's (the needs-you dot is the solid
/// amber; the working glyph the working colour), and muted for waiting, next and done, as the
/// frames draw them.
pub fn state_colour(state: WorkstreamState, cx: &App) -> Hsla {
    let states = States::current(cx);
    match state {
        WorkstreamState::NeedsYou => states.needs_you.solid.0,
        WorkstreamState::Working => states.working.foreground.0,
        WorkstreamState::Waiting | WorkstreamState::Next | WorkstreamState::Done => {
            cx.theme().muted_foreground
        }
    }
}

/// The 16 px box a glyph sits in, centred.
pub fn glyph_box() -> gpui::Div {
    div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
}

/// An 8 px filled dot.
pub fn dot(color: Hsla) -> gpui::Div {
    div().size(px(8.)).flex_none().rounded_full().bg(color)
}

/// A badge's sizes, as the mock's `.src` and `.av` classes draw them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeSize {
    /// Source 16 (radius 4, 8 px letters); person 20 (9 px).
    Small,
    /// Source 20 (radius 5, 9 px); person 24 (10 px).
    Regular,
    /// Source 32 (radius 8, 12 px); person 28 (11 px).
    Large,
}

/// A source's monogram on its identity colour: GitLab → GL.
pub fn monogram(name: &str, size: BadgeSize, cx: &App) -> gpui::Div {
    let states = States::current(cx);
    let display = identity::source_display_name(name);
    let colour = states.identity[identity::source_colour(name)].0;
    let (side, radius, font) = match size {
        BadgeSize::Small => (16., 4., 8.),
        BadgeSize::Regular => (20., 5., 9.),
        BadgeSize::Large => (32., 8., 12.),
    };
    badge(identity::monogram(&display), colour, side, radius, font)
}

/// A person's initials on their identity colour, round.
pub fn avatar(handle: &str, full_name: &str, size: BadgeSize, cx: &App) -> gpui::Div {
    let states = States::current(cx);
    let colour = states.identity[identity::person_colour(handle)].0;
    let (side, font) = match size {
        BadgeSize::Small => (20., 9.),
        BadgeSize::Regular => (24., 10.),
        BadgeSize::Large => (28., 11.),
    };
    badge(identity::initials(full_name), colour, side, side / 2., font)
}

fn badge(letters: String, colour: Hsla, side: f32, radius: f32, font: f32) -> gpui::Div {
    div()
        .size(px(side))
        .flex_none()
        .rounded(px(radius))
        .bg(colour)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(font))
        .line_height(px(font))
        .font_weight(FontWeight::SEMIBOLD)
        .font_family(SANS)
        .text_color(gpui::white())
        .child(letters)
}

#[cfg(test)]
mod tests {
    use gpui_component::{Theme, ThemeMode};

    use super::*;

    #[gpui::test]
    fn state_glyphs_take_their_state_colour(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                Theme::change(mode, None, cx);
                let states = States::current(cx);
                let (needs, working) = (states.needs_you.solid.0, states.working.foreground.0);
                let muted = cx.theme().muted_foreground;
                assert_eq!(
                    state_colour(WorkstreamState::NeedsYou, cx),
                    needs,
                    "{mode:?}"
                );
                assert_eq!(
                    state_colour(WorkstreamState::Working, cx),
                    working,
                    "{mode:?}"
                );
                assert_ne!(working, muted, "{mode:?}");
                for quiet in [
                    WorkstreamState::Waiting,
                    WorkstreamState::Next,
                    WorkstreamState::Done,
                ] {
                    assert_eq!(state_colour(quiet, cx), muted, "{mode:?} {quiet:?}");
                }
            }
        });
    }
}
