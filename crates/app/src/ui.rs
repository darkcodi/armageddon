//! The small pieces every screen draws with: text at DESIGN's sizes, icons at DESIGN's strokes,
//! the focus ring, the state glyphs and the source monogram.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, App, BoxShadow, FontFeatures, FontWeight, Hsla, IntoElement,
    ParentElement as _, SharedString, Styled, Transformation, div, percentage, point, px, svg,
};
use gpui_component::Disableable as _;
use gpui_component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, FocusableExt, Sizable as _, Size};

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

    /// DESIGN §Accessibility's focus ring for a filled control (a labelled button), 2 px of
    /// `ring` outside a 2 px gap, as shadows, shown while the element has keyboard focus (focus
    /// that came from a click shows none). A shadow fills under the control, so a control with no
    /// fill of its own takes [`focus_ring_over`] instead.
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

/// A source's monogram on its identity colour (GitLab → GL), `side` px square: 16, 20, 32 or
/// 44, as the mock's `.src` sizes, with their corners and letters.
pub fn monogram(name: &str, side: f32, cx: &App) -> gpui::Div {
    let states = States::current(cx);
    let display = identity::source_display_name(name);
    let colour = states.identity[identity::source_colour(name)].0;
    let (radius, font) = match side as u32 {
        ..=16 => (4., 8.),
        17..=20 => (5., 9.),
        21..=32 => (8., 12.),
        _ => (10., 15.),
    };
    badge(identity::monogram(&display), colour, side, radius, font)
}

/// A person's initials on their identity colour, round, `side` px: 20, 24, 28 or 36, as the
/// mock's `.av` sizes.
pub fn avatar(handle: &str, full_name: &str, side: f32, cx: &App) -> gpui::Div {
    let states = States::current(cx);
    let colour = states.identity[identity::person_colour(handle)].0;
    let font = match side as u32 {
        ..=20 => 9.,
        21..=24 => 10.,
        25..=28 => 11.,
        _ => 13.,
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

/// A button's height as DESIGN gives it: 28 for most, 32 for a card's or a page's main button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonHeight {
    Regular,
    Main,
    /// The mock's `.btn.sm`: 24 tall with 8 a side, 12 px text, its corners 6.
    Small,
}

/// A labelled button's kind. M3 draws only the primary; DESIGN's others come with the items
/// that draw them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
}

/// What a labelled button can do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonState {
    /// It takes the click.
    Ready,
    /// It can't act: drawn as when ready, at [`DISABLED_OPACITY`], out of the pointer's and the
    /// keyboard's reach.
    Disabled,
    /// It is acting: its own colours, the spinner before its label, and no click.
    Busy,
}

/// DESIGN's disabled look, one rule for every control: the control as it is when enabled, at
/// 40 % opacity as one layer, label and icon included (the mock's `.btn[disabled]`).
pub const DISABLED_OPACITY: f32 = 0.4;

/// A labelled button as DESIGN draws it: 13 px medium text, 28 tall with 12 a side, or 32 with
/// 16; small, 12 px text, 24 tall with 8 a side. The library sizes buttons in rem (13 px here) and sets a medium button's label at 0.875
/// rem; its large size has 1 rem text, and the height and padding are set over it. Its focus
/// ring is DESIGN's, as on every other control, in place of the library's own.
///
/// Disabled and busy, it is the library's disabled button for behaviour (no pointer, no Enter
/// or Space, out of the tab order, and disabled to a screen reader) but not for looks: the
/// library tints a disabled button to 15 % and fades a loading one to 80 % with Lucide's
/// loader. Its disabled state replays the caller's style, so the kind's own colours set here
/// hold there.
pub fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    height: ButtonHeight,
    state: ButtonState,
    cx: &App,
) -> Button {
    let label = label.into();
    let (h, side) = match height {
        ButtonHeight::Regular => (28., 12.),
        ButtonHeight::Main => (32., 16.),
        ButtonHeight::Small => (24., 8.),
    };
    let theme = cx.theme();
    let (bg, fg) = match kind {
        ButtonKind::Primary => (theme.button_primary, theme.button_primary_foreground),
    };
    let button = Button::new(id)
        .with_size(Size::Large)
        .font_weight(FontWeight::MEDIUM)
        .h(px(h))
        .px(px(side));
    let button = match kind {
        ButtonKind::Primary => button.primary(),
    };
    // The library's sizes set no 12 px label: a small button's label is its own text in the
    // button's colours, and the label its name.
    let small = height == ButtonHeight::Small;
    let button = if small {
        button
            .rounded(ButtonRounded::Size(px(6.)))
            .accessibility_label(label.clone())
    } else {
        button
    };
    // On its own element: the library sets its size's text inside the button.
    let small_label = || {
        div()
            .text_size(px(12.))
            .line_height(px(16.))
            .child(label.clone())
    };
    let labelled = |button: Button| {
        if small {
            button.child(small_label())
        } else {
            button.label(label.clone())
        }
    };
    let button = match state {
        ButtonState::Ready => labelled(button),
        // GPUI fades each shape on its own, where CSS's opacity fades the button as one layer:
        // a faded label would show the faded fill through it. So the fill is faded, and the label
        // takes the colour the faded button gives it over the window's background.
        ButtonState::Disabled => labelled(button)
            .disabled(true)
            .bg(bg.opacity(DISABLED_OPACITY))
            .text_color(theme.background.blend(fg.opacity(DISABLED_OPACITY))),
        ButtonState::Busy => button
            .disabled(true)
            .bg(bg)
            .text_color(fg)
            .accessibility_label(label.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(spinner("spinner", fg))
                    .child(if small {
                        small_label()
                    } else {
                        div().child(label.clone())
                    }),
            ),
    };
    StyledExt::focus_ring(FocusableExt::focus_ring(button, false), cx)
}

/// How long the spinner takes to turn once.
pub const SPIN: Duration = Duration::from_secs(1);

/// DESIGN's spinner, drawn (DESIGN §Icons): the mock's `.spin` as it sits in a button, a 270°
/// arc 14 px across in 90 % of `color`, turning once every [`SPIN`]. It turns on GPUI's
/// animation, so under reduced motion it holds still where the frames draw it, its gap at the
/// top left (DESIGN §Accessibility).
pub fn spinner(id: impl Into<gpui::ElementId>, color: Hsla) -> impl IntoElement {
    svg()
        .path("icons/spin.svg")
        .size(px(14.))
        .flex_none()
        .text_color(color.opacity(0.9))
        .with_animation(id, Animation::new(SPIN).repeat(), |svg, turned| {
            svg.with_transformation(Transformation::rotate(percentage(turned)))
        })
}

/// A sidebar row (both windows' sidebars): 28 high, its icon or glyph and its words 8 apart,
/// the selected colour when selected and the hover colour under the pointer, and the focus ring
/// over the sidebar's chrome. `focus` is the row's place in the tab order; `radius` its corners,
/// 6 for a row and 8 for an icon in a row's place (Settings).
pub fn nav_row(
    id: impl Into<gpui::ElementId>,
    focus: &gpui::FocusHandle,
    selected: bool,
    radius: f32,
    window: &gpui::Window,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    use gpui::{InteractiveElement as _, prelude::FluentBuilder as _};
    let theme = cx.theme();
    let (active, hover) = (theme.sidebar_primary, theme.sidebar_accent);
    let chrome = States::current(cx).chrome.0;
    div()
        .id(id)
        .track_focus(focus)
        .h(px(28.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .rounded(px(radius))
        .min_w_0()
        .when(selected, |s| s.bg(active))
        .when(!selected, |s| s.hover(move |s| s.bg(hover)))
        .when(ring_shown(focus, window), |s| {
            s.child(focus_ring_over(radius, chrome, cx))
        })
}

/// A 28 px icon button (the sidebar toggle, Settings): muted, the accent under the pointer and
/// the pressed colour while held, as the mock's `.btn.icon`, with the focus ring over
/// `surface`, what the button sits on.
pub fn icon_button(
    id: impl Into<gpui::ElementId>,
    name: &str,
    focus: &gpui::FocusHandle,
    surface: Hsla,
    window: &gpui::Window,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    use gpui::prelude::FluentBuilder as _;
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};
    let theme = cx.theme();
    let (hover, pressed) = (theme.accent, theme.secondary_active);
    icon_button_body(name, cx)
        .id(id)
        .track_focus(focus)
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .when(ring_shown(focus, window), |s| {
            s.child(focus_ring_over(8., surface, cx))
        })
}

/// Whether `focus`'s element shows the focus ring now: it has the focus, and the keyboard gave
/// it (a click shows none).
pub fn ring_shown(focus: &gpui::FocusHandle, window: &gpui::Window) -> bool {
    focus.is_focused(window) && window.last_input_was_keyboard()
}

/// How far the focus ring reaches outside its control: the 2 px gap and the 2 px ring.
pub const RING_OUTSET: f32 = 4.;

/// DESIGN §Accessibility's focus ring for a control with no fill of its own (rows, icon
/// buttons), as a child of the control: 2 px of `ring` outside a 2 px gap of `surface`, what
/// the control sits on, both hollow, so the control's own fill shows through unchanged. It is
/// painted after everything else in the window, so a neighbour drawn later (the selected row
/// below) can't cover its edge, and clipped where the control is clipped, widened by the ring
/// itself: a row scrolled under a sidebar's head takes its ring with it. `radius` is the
/// control's corner radius.
pub fn focus_ring_over(radius: f32, surface: Hsla, cx: &App) -> impl IntoElement {
    let ring = cx.theme().ring;
    OverNeighbours(
        div()
            .absolute()
            .top(px(-RING_OUTSET))
            .left(px(-RING_OUTSET))
            .right(px(-RING_OUTSET))
            .bottom(px(-RING_OUTSET))
            .rounded(px(radius + RING_OUTSET))
            .border_2()
            .border_color(ring)
            .child(
                div()
                    .size_full()
                    .rounded(px(radius + 2.))
                    .border_2()
                    .border_color(surface),
            )
            .into_any_element(),
    )
}

/// GPUI's `deferred`, painted after everything else, but kept inside the clip it is laid out in
/// (widened by [`RING_OUTSET`]), where `deferred` drops every clip.
struct OverNeighbours(gpui::AnyElement);

impl gpui::Element for OverNeighbours {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut gpui::Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        (self.0.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        window: &mut gpui::Window,
        _: &mut App,
    ) {
        let child = std::mem::replace(&mut self.0, gpui::Empty.into_any_element());
        let clip = gpui::ContentMask {
            bounds: window.content_mask().bounds.dilate(px(RING_OUTSET)),
        };
        let offset = window.element_offset();
        window.defer_draw(child, offset, 0, Some(clip));
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut gpui::Window,
        _: &mut App,
    ) {
    }
}

/// The icon button, disabled: as it is enabled, at [`DISABLED_OPACITY`]. A plain `Div` with no
/// id, so it can take neither a click handler nor the focus, and nothing under the pointer
/// changes it.
pub fn icon_button_disabled(name: &str, cx: &App) -> gpui::Div {
    icon_button_body(name, cx).opacity(DISABLED_OPACITY)
}

/// The icon button's shape and glyph: 28 square, rounded 8, the 16 px icon muted.
fn icon_button_body(name: &str, cx: &App) -> gpui::Div {
    div()
        .size(px(28.))
        .flex_none()
        .rounded(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name, 16, cx.theme().muted_foreground))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Context, Entity, InteractiveElement as _, Pixels, Render, Window};
    use gpui_component::{Theme, ThemeMode};

    use super::*;

    /// Primary buttons in each height and state, each beside the label set as DESIGN sets a
    /// button's text, and each counting its clicks.
    struct Buttons(Rc<RefCell<Vec<&'static str>>>);

    impl Render for Buttons {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            // As the library's Root sets it in every window of the app's.
            window.set_rem_size(cx.theme().font_size);
            let fg = cx.theme().foreground;
            let fit = |selector: &'static str| {
                div()
                    .flex()
                    .flex_none()
                    .debug_selector(move || selector.into())
            };
            let clicks = self.0.clone();
            let counted = |selector: &'static str, label, height, state| {
                let clicks = clicks.clone();
                fit(selector).child(
                    button(selector, label, ButtonKind::Primary, height, state, cx)
                        .on_click(move |_, _, _| clicks.borrow_mut().push(selector)),
                )
            };
            // Away from (0, 0), where the test's pointer starts.
            div()
                .p(px(40.))
                .flex()
                .items_start()
                .gap(px(10.))
                .child(counted(
                    "regular",
                    "Approve",
                    ButtonHeight::Regular,
                    ButtonState::Ready,
                ))
                .child(counted(
                    "main",
                    "Approve",
                    ButtonHeight::Main,
                    ButtonState::Ready,
                ))
                .child(counted(
                    "disabled",
                    "Approve",
                    ButtonHeight::Regular,
                    ButtonState::Disabled,
                ))
                .child(counted(
                    "busy",
                    "Sending",
                    ButtonHeight::Regular,
                    ButtonState::Busy,
                ))
                .child(counted(
                    "small",
                    "Start",
                    ButtonHeight::Small,
                    ButtonState::Ready,
                ))
                .child(counted(
                    "small-busy",
                    "Start",
                    ButtonHeight::Small,
                    ButtonState::Busy,
                ))
                .child(fit("start").child(text(12., 500, fg, "Start")))
                .child(fit("approve").child(text(13., 500, fg, "Approve")))
                .child(fit("sending").child(text(13., 500, fg, "Sending")))
        }
    }

    fn init(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
        });
    }

    fn buttons(
        cx: &mut gpui::TestAppContext,
    ) -> (Rc<RefCell<Vec<&'static str>>>, &mut gpui::VisualTestContext) {
        init(cx);
        let clicks = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, _| Buttons(clicks)
        });
        cx.run_until_parked();
        (clicks, cx)
    }

    fn bounds(cx: &mut gpui::VisualTestContext, selector: &'static str) -> gpui::Bounds<Pixels> {
        cx.debug_bounds(selector).unwrap()
    }

    /// The solid background painted exactly over `selector`'s bounds.
    fn fill(cx: &mut gpui::VisualTestContext, selector: &'static str) -> Option<Hsla> {
        let at = bounds(cx, selector);
        cx.update(|window, _| {
            let at = at.scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .find(|q| q.bounds == at)
                .and_then(|q| q.background.as_solid())
        })
    }

    #[gpui::test]
    fn buttons_take_designs_text_height_and_padding(cx: &mut gpui::TestAppContext) {
        let (_, cx) = buttons(cx);
        let approve = bounds(cx, "approve").size;
        assert!(approve.width > px(0.));
        let regular = bounds(cx, "regular").size;
        assert_eq!(regular.height, px(28.));
        assert_eq!(regular.width, approve.width + px(2. * 12.));
        let main = bounds(cx, "main").size;
        assert_eq!(main.height, px(32.));
        assert_eq!(main.width, approve.width + px(2. * 16.));
        // The mock's `.btn.sm`: 12 px text, 24 tall, 8 a side.
        let start = bounds(cx, "start").size;
        let small = bounds(cx, "small").size;
        assert_eq!(small.height, px(24.));
        assert_eq!(small.width, start.width + px(2. * 8.));
        // Busy, the spinner and its gap before the same 12 px label.
        let busy = bounds(cx, "small-busy").size;
        assert_eq!(busy.width, start.width + px(14. + 6. + 2. * 8.));
    }

    #[gpui::test]
    fn buttons_draw_designs_focus_ring_not_the_librarys(cx: &mut gpui::TestAppContext) {
        init(cx);
        cx.update(|cx| {
            for state in [ButtonState::Ready, ButtonState::Disabled, ButtonState::Busy] {
                let b = button(
                    "b",
                    "Approve",
                    ButtonKind::Primary,
                    ButtonHeight::Main,
                    state,
                    cx,
                );
                assert!(!b.is_focus_ring_enabled(), "{state:?}");
            }
        });
    }

    #[gpui::test]
    fn a_disabled_button_is_the_ready_one_at_forty_percent(cx: &mut gpui::TestAppContext) {
        let (_, cx) = buttons(cx);
        let primary = cx.update(|_, cx| cx.theme().button_primary);
        assert_eq!(fill(cx, "regular"), Some(primary));
        assert_eq!(
            fill(cx, "disabled"),
            Some(primary.opacity(DISABLED_OPACITY))
        );
        assert_eq!(bounds(cx, "disabled").size, bounds(cx, "regular").size);
    }

    #[gpui::test]
    fn a_busy_button_keeps_its_colour_and_sets_the_spinner_before_its_label(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = buttons(cx);
        let primary = cx.update(|_, cx| cx.theme().button_primary);
        assert_eq!(fill(cx, "busy"), Some(primary));
        let busy = bounds(cx, "busy").size;
        assert_eq!(busy.height, px(28.));
        assert_eq!(
            busy.width,
            bounds(cx, "sending").size.width + px(12. + 14. + 6. + 12.)
        );
    }

    #[gpui::test]
    fn disabled_and_busy_buttons_take_no_click_and_no_key(cx: &mut gpui::TestAppContext) {
        let (clicks, cx) = buttons(cx);
        for selector in ["regular", "disabled", "busy"] {
            let centre = bounds(cx, selector).center();
            cx.simulate_click(centre, gpui::Modifiers::default());
        }
        assert_eq!(*clicks.borrow(), vec!["regular"]);
        // Tab, then Enter, six times: only the three ready buttons take the focus, in turn.
        for _ in 0..6 {
            cx.update(|window, cx| {
                window.focus_next(cx);
                window.draw(cx).clear(cx);
            });
            let enter = gpui::Keystroke::parse("enter").unwrap();
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: enter.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
        }
        assert_eq!(
            *clicks.borrow(),
            vec![
                "regular", "regular", "main", "small", "regular", "main", "small"
            ]
        );
    }

    /// The spinner alone.
    struct Spinning;

    impl Render for Spinning {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().child(spinner("spinner", cx.theme().foreground))
        }
    }

    /// How many frames the spinner asks for after its first.
    fn frames_asked(cx: &mut gpui::TestAppContext, reduce_motion: bool) -> usize {
        init(cx);
        cx.update(|cx| cx.set_reduce_motion(reduce_motion));
        let window = cx.add_window(|_, _| Spinning);
        cx.run_until_parked();
        let asked = window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        asked
    }

    #[gpui::test]
    fn the_spinner_turns(cx: &mut gpui::TestAppContext) {
        assert_eq!(frames_asked(cx, false), 1);
    }

    #[gpui::test]
    fn under_reduced_motion_the_spinner_holds_still(cx: &mut gpui::TestAppContext) {
        assert_eq!(frames_asked(cx, true), 0);
    }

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

    /// Two touching sidebar rows on the chrome, as in the sidebar: Agents, then Pins, selected.
    struct Rows {
        agents: gpui::FocusHandle,
        pins: gpui::FocusHandle,
    }

    impl Render for Rows {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            window.set_rem_size(cx.theme().font_size);
            let fg = cx.theme().sidebar_foreground;
            div().p(px(40.)).bg(States::current(cx).chrome.0).child(
                div()
                    .w(px(220.))
                    .flex()
                    .flex_col()
                    .child(
                        nav_row("agents", &self.agents, false, 6., window, cx)
                            .debug_selector(|| "agents".into())
                            .child(text(13., 400, fg, "Agents")),
                    )
                    .child(
                        nav_row("pins", &self.pins, true, 6., window, cx)
                            .debug_selector(|| "pins".into())
                            .child(text(13., 400, fg, "Pins")),
                    ),
            )
        }
    }

    fn rows(cx: &mut gpui::TestAppContext) -> (Entity<Rows>, &mut gpui::VisualTestContext) {
        init(cx);
        let (rows, cx) = cx.add_window_view(|_, cx| Rows {
            agents: cx.focus_handle(),
            pins: cx.focus_handle(),
        });
        cx.run_until_parked();
        (rows, cx)
    }

    /// Focuses a row as the keyboard does.
    fn key_focus(cx: &mut gpui::VisualTestContext, focus: gpui::FocusHandle) {
        cx.update(|window, cx| window.focus(&focus, cx));
        cx.simulate_keystrokes("x");
        cx.run_until_parked();
    }

    /// The hollow quad painted `by` pixels outside `selector`'s bounds: its border colour,
    /// border widths, and its place in the drawing. Quads are drawn by draw order, and those
    /// sharing one in the order of the scene's list, which is the order compared here.
    fn outline(
        cx: &mut gpui::VisualTestContext,
        selector: &'static str,
        by: f32,
    ) -> Option<(Hsla, [f32; 4], (u32, usize))> {
        let at = bounds(cx, selector).dilate(px(by));
        cx.update(|window, _| {
            let at = at.scale(window.scale_factor());
            let scale = window.scale_factor();
            window
                .painted_quads()
                .iter()
                .enumerate()
                .find(|(_, q)| q.bounds == at && q.background.as_solid().is_none_or(|c| c.a == 0.))
                .map(|(ix, q)| {
                    let w = q.border_widths;
                    (
                        q.border_color,
                        [w.top, w.right, w.bottom, w.left].map(|w| w.0 / scale),
                        (q.order, ix),
                    )
                })
        })
    }

    /// The place in the drawing of the solid fill painted exactly over `selector`.
    fn fill_order(
        cx: &mut gpui::VisualTestContext,
        selector: &'static str,
    ) -> Option<(u32, usize)> {
        let at = bounds(cx, selector);
        cx.update(|window, _| {
            let at = at.scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .enumerate()
                .find(|(_, q)| q.bounds == at && q.background.as_solid().is_some_and(|c| c.a > 0.))
                .map(|(ix, q)| (q.order, ix))
        })
    }

    #[gpui::test]
    fn a_focused_row_keeps_its_own_fill_and_a_whole_ring_over_its_neighbour(
        cx: &mut gpui::TestAppContext,
    ) {
        let (rows, cx) = rows(cx);
        let (ring, chrome, selected) = cx.update(|_, cx| {
            (
                cx.theme().ring,
                States::current(cx).chrome.0,
                cx.theme().sidebar_primary,
            )
        });
        let agents = cx.update(|_, cx| rows.read(cx).agents.clone());
        key_focus(cx, agents);

        // No fill of its own, focused or not: only Pins, selected, is filled.
        assert_eq!(fill(cx, "agents"), None);
        assert_eq!(fill(cx, "pins"), Some(selected));
        // 2 px of ring outside 2 px of the chrome it sits on, both whole on all four sides, and
        // painted after the selected row below, whose fill would otherwise cover their bottom.
        let (colour, widths, ring_order) = outline(cx, "agents", 4.).expect("the ring");
        assert_eq!((colour, widths), (ring, [2.; 4]));
        let (colour, widths, gap_order) = outline(cx, "agents", 2.).expect("the gap");
        assert_eq!((colour, widths), (chrome, [2.; 4]));
        let pins = fill_order(cx, "pins").expect("Pins' fill");
        assert!(
            ring_order > pins && gap_order > pins,
            "{ring_order:?} {gap_order:?} {pins:?}"
        );
    }

    #[gpui::test]
    fn a_focused_selected_row_keeps_the_selected_fill(cx: &mut gpui::TestAppContext) {
        let (rows, cx) = rows(cx);
        let selected = cx.update(|_, cx| cx.theme().sidebar_primary);
        let pins = cx.update(|_, cx| rows.read(cx).pins.clone());
        key_focus(cx, pins);
        assert_eq!(fill(cx, "pins"), Some(selected));
        assert!(outline(cx, "pins", 4.).is_some());
    }

    #[gpui::test]
    fn a_click_gives_the_focus_and_no_ring(cx: &mut gpui::TestAppContext) {
        let (rows, cx) = rows(cx);
        let agents = cx.update(|_, cx| rows.read(cx).agents.clone());
        key_focus(cx, agents.clone());
        assert!(outline(cx, "agents", 4.).is_some());
        let at = bounds(cx, "agents").center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.update(|window, _| agents.is_focused(window)));
        assert_eq!(outline(cx, "agents", 4.), None);
    }
}
