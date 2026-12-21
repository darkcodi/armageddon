//! The small pieces every screen draws with: text at DESIGN's sizes, icons at DESIGN's strokes,
//! the focus ring, the state glyphs and the source monogram.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, App, BoxShadow, FontFeatures, FontWeight, Hsla, IntoElement,
    ObjectFit, ParentElement as _, SharedString, Styled, StyledImage as _, Transformation, div,
    img, percentage, point, px, svg,
};
use gpui_component::Disableable as _;
use gpui_component::button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, FocusableExt, Sizable as _, Size, h_flex};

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
        14 => 21.,
        17 => 24.,
        22 | 24 => 30.,
        28 => 34.,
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

/// The measure a cut mono value's bubble fills its lines to.
pub const TIP_MEASURE: f32 = 480.;

/// How many characters of mono 12 fit [`TIP_MEASURE`].
pub fn tip_line(window: &gpui::Window) -> usize {
    let text = window.text_system();
    let advance = text
        .em_advance(text.resolve_font(&mono_font()), px(12.))
        .unwrap_or(px(7.2));
    (TIP_MEASURE / f32::from(advance)).floor().max(1.) as usize
}

/// `whole` in lines of `per_line` characters. gpui's wrap breaks where words do, after `--` or
/// `-`, which leaves a short first line and reads as a hyphen added; a value fills each. A line
/// that runs over (wide characters) still wraps.
pub fn filled_lines(whole: &str, per_line: usize) -> Vec<SharedString> {
    let chars: Vec<char> = whole.chars().collect();
    chars
        .chunks(per_line.max(1))
        .map(|line| line.iter().collect::<String>().into())
        .collect()
}

/// The hover bubble of a mono value cut with "…" (an argument's chip, Connection's program):
/// the whole of it, mono 12 on 16, each line filled to the measure, so gpui's placement keeps
/// it in the window. `selector` names the bubble for tests, and `{selector}-{n}` its lines.
pub fn whole_text_tip(
    selector: String,
    whole: impl Into<SharedString>,
) -> impl Fn(&mut gpui::Window, &mut App) -> gpui::AnyView + 'static {
    let whole: SharedString = whole.into();
    move |window, cx| {
        let (selector, whole) = (selector.clone(), whole.clone());
        gpui_component::tooltip::Tooltip::element(move |window, _| {
            use gpui::{InteractiveElement as _, ParentElement as _};
            let lines = filled_lines(&whole, tip_line(window));
            let each = selector.clone();
            div()
                .debug_selector({
                    let selector = selector.clone();
                    move || selector
                })
                .max_w(px(TIP_MEASURE))
                .mono()
                .text_size(px(12.))
                .line_height(px(16.))
                .children(lines.into_iter().enumerate().map(move |(n, line)| {
                    let each = each.clone();
                    div()
                        .debug_selector(move || format!("{each}-{n}"))
                        .child(line)
                }))
        })
        .build(window, cx)
    }
}

/// `StyledExt::mono`'s font, for text shaped by hand.
pub fn mono_font() -> gpui::Font {
    gpui::Font {
        features: FontFeatures::disable_ligatures(),
        ..gpui::font(crate::assets::MONO)
    }
}

pub trait StyledExt: Styled + Sized {
    /// A window's text: Inter 13, the theme's foreground, and the emoji font behind it.
    fn window_text(mut self, cx: &App) -> Self {
        self.text_style().font_fallbacks = Some(crate::assets::fallbacks());
        self.font_family(SANS)
            .text_size(px(13.))
            .text_color(cx.theme().foreground)
    }

    /// Mono that shows what it holds: JetBrains Mono with its ligatures off, so `>=`, `->` and
    /// `!=` read as typed, not as one glyph. Every mono text goes through it (or `mono_font`).
    fn mono(self) -> Self {
        self.font_family(crate::assets::MONO)
            .font_features(FontFeatures::disable_ligatures())
    }

    /// Sans that shows what it holds: Inter with its contextual alternates off, so `->` stays
    /// two characters, not an arrow (QA 9362966/01). Every input in the sans face goes through
    /// it; text the app writes itself keeps Inter's features.
    fn typed(self) -> Self {
        self.font_family(SANS)
            .font_features(FontFeatures::disable_ligatures())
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
/// Indicator when the entire parent row or card is the interactive target.
pub(crate) fn radio_mark(on: bool, cx: &App) -> gpui::Div {
    use gpui::prelude::FluentBuilder as _;
    let t = cx.theme();
    div()
        .flex()
        .size(px(15.))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(if on { t.foreground } else { t.muted_foreground })
        .when(on, |d| d.child(dot(t.foreground)))
}

pub(crate) fn app_mark(side: f32, _cx: &App) -> gpui::Div {
    div()
        .size(px(side))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            img(crate::assets::APP_LOGO)
                .size(px(side))
                .object_fit(ObjectFit::Contain),
        )
}

pub(crate) fn keycap(label: impl Into<SharedString>, cx: &App) -> gpui::Div {
    let st = States::current(cx);
    let dark = cx.theme().mode.is_dark();
    text(
        11.,
        500,
        if dark {
            cx.theme().muted_foreground
        } else {
            st.foreground_subtle.0
        },
        label,
    )
    .mono()
    .flex_none()
    .px(px(5.))
    .py(px(1.))
    .border_1()
    .border_color(if dark {
        st.border_strong.0
    } else {
        cx.theme().border
    })
    .bg(if dark {
        st.chrome.0
    } else {
        cx.theme().background
    })
    .rounded(px(4.))
}

fn badge_radius(side: f32) -> f32 {
    match side as u32 {
        ..=16 => 4.,
        17..=20 => 5.,
        21..=24 => 6.,
        25..=28 => 7.,
        29..=32 => 8.,
        _ => 10.,
    }
}

/// A source's monogram on its identity colour (PagerDuty → PD), `side` px square, with corners
/// and letters scaled to `side`.
pub fn monogram(name: &str, side: f32, cx: &App) -> gpui::Div {
    let font = match side as u32 {
        ..=16 => 8.,
        17..=20 => 9.,
        21..=24 => 10.,
        25..=28 => 11.,
        29..=32 => 12.,
        _ => 15.,
    };
    let display = identity::source_display_name(name);
    let colour = States::current(cx).identity[identity::source_colour(name)].0;
    badge(
        identity::monogram(&display).to_uppercase(),
        colour,
        side,
        badge_radius(side),
        font,
    )
}

/// The embedded logo for a native bridge (`gitlab`, `jira`, `sentry`, `slack`, `splunk`),
/// drawn inside a `side` px rounded tile matching [`monogram`]'s geometry.
pub fn builtin_logo(
    builtin: armageddon_proto::local_api::BuiltinBridge,
    side: f32,
    cx: &App,
) -> gpui::Div {
    logo_badge(builtin.as_str(), side, cx)
}

/// Resolves the logo slug for a registered [`armageddon_proto::local_api::Bridge`], if it is a
/// native bridge or represents one of the five native systems.
pub fn bridge_logo_slug(bridge: &armageddon_proto::local_api::Bridge) -> Option<&'static str> {
    use armageddon_proto::local_api::Mode;
    if let Mode::Builtin { builtin } = bridge.mode {
        return Some(builtin.as_str());
    }
    bridge
        .hello
        .as_ref()
        .and_then(|h| crate::assets::logo_slug(h.system.as_str()))
        .or_else(|| crate::assets::logo_slug(bridge.id.as_str()))
        .or_else(|| crate::assets::logo_slug(&bridge.name))
}

fn source_logo_slug(name: &str, cx: &App) -> Option<&'static str> {
    crate::assets::logo_slug(name).or_else(|| {
        crate::api::store::Store::global(cx).and_then(|store| {
            store
                .read(cx)
                .bridges()
                .iter()
                .find(|b| b.id.as_str() == name)
                .and_then(bridge_logo_slug)
        })
    })
}

/// A bridge's logo badge when one is bundled for it, otherwise its [`monogram`].
pub fn bridge_badge(
    bridge: &armageddon_proto::local_api::Bridge,
    side: f32,
    cx: &App,
) -> gpui::Div {
    match bridge_logo_slug(bridge) {
        Some(slug) => logo_badge(slug, side, cx),
        None => monogram(&identity::bridge_display_name(bridge), side, cx),
    }
}

/// A source's logo badge when `name` matches one of the bundled native logos (directly or via a
/// registered bridge in the store), otherwise its [`monogram`].
pub fn source_badge(name: &str, side: f32, cx: &App) -> gpui::Div {
    match source_logo_slug(name, cx) {
        Some(slug) => logo_badge(slug, side, cx),
        None => monogram(name, side, cx),
    }
}

fn logo_tile_colors(slug: &str, cx: &App) -> (Hsla, Hsla) {
    let dark = cx.theme().mode.is_dark();
    if slug == "sentry" {
        (
            gpui::rgb(0x362d59).into(),
            if dark {
                gpui::rgba(0xffffff22).into()
            } else {
                gpui::rgba(0x362d5920).into()
            },
        )
    } else if dark {
        (gpui::rgb(0x262422).into(), cx.theme().border)
    } else {
        (gpui::white(), cx.theme().border)
    }
}

fn logo_badge(slug: &str, side: f32, cx: &App) -> gpui::Div {
    let radius = badge_radius(side);
    let inner = (side * 0.72).round().max(10.);
    let (tile_bg, border) = logo_tile_colors(slug, cx);
    div()
        .size(px(side))
        .flex_none()
        .rounded(px(radius))
        .bg(tile_bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .child(
            img(crate::assets::logo_path(slug))
                .size(px(inner))
                .object_fit(ObjectFit::Contain),
        )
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

/// A person's initials on their identity colour as a message shows them (the mock's
/// `.msg .av`): 32 px, 8 round, 11 px letters.
pub fn message_avatar(handle: &str, full_name: &str, cx: &App) -> gpui::Div {
    let colour = States::current(cx).identity[identity::person_colour(handle)].0;
    badge(identity::initials(full_name), colour, 32., 8., 11.)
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

/// Most controls are 32 px high. Page and proposal actions have a little more room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonHeight {
    Regular,
    Main,
    /// The mock's `.btn.sm`: 24 tall with 8 a side, 12 px text, its corners 6.
    Small,
}

/// A labelled button's kind, as the mock's `.btn` classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// `.btn.primary`: one per view.
    Primary,
    /// A neutral outline around the page colour.
    Secondary,
    /// `.btn.plain`: no fill, muted text.
    Plain,
    /// `.btn.plain.fg`: no fill, the foreground's text ("Show log").
    PlainForeground,
    /// `.btn.plain.danger-t`: no fill, the failed colour's text ("Remove bridge…").
    PlainDanger,
    /// `.btn.danger`: a dialog's destructive action.
    Danger,
    /// `.btn.link`: inline, the link colour, no height or padding of its own.
    Link,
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

/// A labelled button as DESIGN draws it: 13 px medium text, 32 tall with 12 a side, or 34 with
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
        ButtonHeight::Regular => (32., 12.),
        ButtonHeight::Main => (34., 16.),
        ButtonHeight::Small => (24., 8.),
    };
    let theme = cx.theme();
    let none = gpui::transparent_black();
    let (bg, fg) = match kind {
        ButtonKind::Primary => (theme.button_primary, theme.button_primary_foreground),
        ButtonKind::Secondary => (theme.background, theme.foreground),
        ButtonKind::Plain => (none, theme.muted_foreground),
        ButtonKind::PlainForeground => (none, theme.foreground),
        ButtonKind::PlainDanger => (none, States::current(cx).failed.foreground.0),
        ButtonKind::Danger => (theme.danger, theme.danger_foreground),
        ButtonKind::Link => (none, theme.link),
    };
    let button = Button::new(id).with_size(Size::Large);
    let button = if kind == ButtonKind::Link {
        button.font_weight(FontWeight::NORMAL).h_auto().p_0()
    } else {
        button.font_weight(FontWeight::MEDIUM).h(px(h)).px(px(side))
    };
    // The library's own variants other than the primary draw what the mock doesn't: a tint for
    // the danger fill, an outline on the default, an underline on the link. The others are its
    // custom variant, with the mock's colours: hover and pressed as given, and the resting fill
    // (which the variant would tint) set over it.
    let (hover, pressed, hover_fg) = match kind {
        ButtonKind::Primary => (none, none, fg),
        ButtonKind::Secondary => (theme.secondary_hover, theme.secondary_active, fg),
        ButtonKind::Plain => (theme.accent, theme.accent, theme.foreground),
        ButtonKind::PlainForeground | ButtonKind::PlainDanger => (theme.accent, theme.accent, fg),
        ButtonKind::Danger => (theme.danger_hover, theme.danger_active, fg),
        ButtonKind::Link => (none, none, theme.link_hover),
    };
    let mut button = match kind {
        ButtonKind::Primary => button.primary(),
        _ => button
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(bg)
                    .foreground(fg)
                    .hover_foreground(hover_fg)
                    .hover(hover)
                    .active(pressed),
            )
            .bg(bg),
    };
    if kind == ButtonKind::Secondary {
        let border = States::current(cx).border_strong.0;
        button = button
            .border_1()
            .border_color(if state == ButtonState::Disabled {
                border.opacity(DISABLED_OPACITY)
            } else {
                border
            });
    }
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
    // No words: the caller draws its own content (an icon before words), with no label's gap.
    let labelled = |button: Button| {
        if label.is_empty() {
            button
        } else if small {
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
    spinner_sized(id, color, 14.)
}

/// [`spinner`] at `side` across: Add bridge's last step turns one of 28.
pub fn spinner_sized(id: impl Into<gpui::ElementId>, color: Hsla, side: f32) -> impl IntoElement {
    svg()
        .path("icons/spin.svg")
        .size(px(side))
        .flex_none()
        .text_color(color.opacity(0.9))
        .with_animation(id, Animation::new(SPIN).repeat(), |svg, turned| {
            svg.with_transformation(Transformation::rotate(percentage(turned)))
        })
}

/// A sidebar row (both windows' sidebars): 32 high, its icon or glyph and its words 10 apart,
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
        .h(px(crate::shell::ROW_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .cursor_pointer()
        .gap(px(10.))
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
    icon_button_sized(id, name, IconSize::Regular, focus, surface, window, cx)
}

/// An icon button's size: the mock's `.btn.icon` and `.btn.icon.sm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconSize {
    /// 32 square, rounded 8, a 16 px icon: a card's ⋯ (`.btn.icon.lg`).
    Large,
    /// 28 square, rounded 8, a 16 px icon.
    Regular,
    /// 24 square, rounded 6, a 14 px icon.
    Small,
    /// 20 square, rounded 6, a 14 px icon: in a field (the mock's `.strlist .btn.icon`).
    InField,
}

impl IconSize {
    /// Its side, its corners' radius and its icon's size.
    fn metrics(self) -> (f32, f32, u32) {
        match self {
            IconSize::Large => (32., 8., 16),
            IconSize::Regular => (28., 8., 16),
            IconSize::Small => (24., 6., 14),
            IconSize::InField => (20., 6., 14),
        }
    }
}

/// [`icon_button`] at `size`.
pub fn icon_button_sized(
    id: impl Into<gpui::ElementId>,
    name: &str,
    size: IconSize,
    focus: &gpui::FocusHandle,
    surface: Hsla,
    window: &gpui::Window,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    use gpui::prelude::FluentBuilder as _;
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};
    let theme = cx.theme();
    let (hover, pressed) = (theme.accent, theme.secondary_active);
    let radius = size.metrics().1;
    icon_button_body(name, size, cx)
        .id(id)
        .track_focus(focus)
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .when(ring_shown(focus, window), |s| {
            s.child(focus_ring_over(radius, surface, cx))
        })
}

/// Whether `focus`'s element shows the focus ring now: it has the focus, and the keyboard gave
/// it (a click shows none).
pub fn ring_shown(focus: &gpui::FocusHandle, window: &gpui::Window) -> bool {
    focus.is_focused(window) && window.last_input_was_keyboard()
}

/// Focus handles for a menu's items, as many as it can hold: item `n` tracks the `n`th.
pub fn menu_items(n: usize, cx: &App) -> Vec<gpui::FocusHandle> {
    (0..n).map(|_| cx.focus_handle().tab_stop(true)).collect()
}

/// A key as a menu takes it, over its items' handles in their order on screen: ↓ and ↑ move the
/// focus to the next and the previous item, round from either end, and Home and End to the first
/// and the last. With no item focused, ↓ and Home go to the first, ↑ and End to the last. Only
/// unmodified keys; true when it took the key (the caller then stops its propagation).
pub fn menu_key(
    e: &gpui::KeyDownEvent,
    items: &[gpui::FocusHandle],
    window: &mut gpui::Window,
    cx: &mut App,
) -> bool {
    let n = items.len();
    if n == 0 || e.keystroke.modifiers.modified() || e.prefer_character_input {
        return false;
    }
    let at = items.iter().position(|h| h.is_focused(window));
    let to = match e.keystroke.key.as_str() {
        "down" => at.map_or(0, |i| (i + 1) % n),
        "up" => at.map_or(n - 1, |i| (i + n - 1) % n),
        "home" => 0,
        "end" => n - 1,
        _ => return false,
    };
    items[to].focus(window, cx);
    true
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

/// The ring's priority while a dialog is open: over gpui-component's dialogs, which it defers at
/// 10 and one more for each dialog over another.
const OVER_DIALOGS: usize = 10 + 16;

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
        cx: &mut App,
    ) {
        use gpui_component::WindowExt as _;
        let child = std::mem::replace(&mut self.0, gpui::Empty.into_any_element());
        let clip = gpui::ContentMask {
            bounds: window.content_mask().bounds.dilate(px(RING_OUTSET)),
        };
        let offset = window.element_offset();
        // A dialog is itself deferred, above the window, so a ring at 0 would paint under it
        // (QA 8f779cc/03). With a dialog open the focus is in it, so the ring goes over them all.
        let in_root = matches!(window.root::<gpui_component::Root>(), Some(Some(_)));
        let priority = if in_root && window.has_active_dialog(cx) {
            OVER_DIALOGS
        } else {
            0
        };
        window.defer_draw(child, offset, priority, Some(clip));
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
    icon_button_disabled_sized(name, IconSize::Regular, cx)
}

/// [`icon_button_disabled`] at `size`.
pub fn icon_button_disabled_sized(name: &str, size: IconSize, cx: &App) -> gpui::Div {
    icon_button_body(name, size, cx).opacity(DISABLED_OPACITY)
}

/// The icon button's shape and glyph, the icon muted.
fn icon_button_body(name: &str, size: IconSize, cx: &App) -> gpui::Div {
    let (side, radius, glyph) = size.metrics();
    div()
        .size(px(side))
        .flex_none()
        .rounded(px(radius))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name, glyph, cx.theme().muted_foreground))
}

/// Whether a choice (switch, checkbox, radio) takes input now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Ready,
    /// As when ready, at [`DISABLED_OPACITY`] over what it sits on, with no id: neither click
    /// nor focus reaches it.
    Disabled,
}

/// `color` at [`DISABLED_OPACITY`] over `surface`, as one layer. GPUI fades each shape on its
/// own, so a faded thumb would show the faded track through it; a control is blended instead.
fn faded(color: Hsla, surface: Hsla, choice: Choice) -> Hsla {
    match choice {
        Choice::Ready => color,
        Choice::Disabled => surface.blend(color.opacity(DISABLED_OPACITY)),
    }
}

/// A choice as it is drawn: on or off, whether it takes input, its focus, and what it sits on
/// (for the focus ring, and the disabled fade).
#[derive(Clone, Copy)]
pub struct ChoiceAt<'a> {
    pub on: bool,
    pub choice: Choice,
    pub focus: &'a gpui::FocusHandle,
    pub surface: Hsla,
}

/// What a choice does when clicked, or when Space or Enter is pressed with its focus.
pub type OnChoice = Box<dyn Fn(&mut gpui::Window, &mut App)>;

/// A choice's body. Ready, it takes the focus and the click (Space and Enter click a focused
/// element), the click goes no further (a row it sits in takes none), and it shows the focus
/// ring over `surface`. Disabled, it has no id: nothing can make it clickable.
fn choice_body(
    id: impl Into<gpui::ElementId>,
    body: gpui::Div,
    radius: f32,
    at: ChoiceAt,
    on_click: OnChoice,
    window: &gpui::Window,
    cx: &App,
) -> gpui::AnyElement {
    use gpui::prelude::FluentBuilder as _;
    let ChoiceAt {
        choice,
        focus,
        surface,
        ..
    } = at;
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};
    let body = body.relative().flex_none();
    match choice {
        Choice::Ready => body
            .id(id)
            .track_focus(focus)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(window, cx);
            })
            .when(ring_shown(focus, window), |s| {
                s.child(focus_ring_over(radius, surface, cx))
            })
            .into_any_element(),
        Choice::Disabled => body.into_any_element(),
    }
}

/// The mock's `.switch`: 32 × 20, the primary fill when on and the pressed secondary off, a
/// white 16 px thumb with its shadow.
pub fn switch(
    id: impl Into<gpui::ElementId>,
    at: ChoiceAt,
    on_click: OnChoice,
    window: &gpui::Window,
    cx: &App,
) -> gpui::AnyElement {
    let ChoiceAt {
        on,
        choice,
        surface,
        ..
    } = at;
    let theme = cx.theme();
    let track = if on {
        theme.primary
    } else {
        theme.secondary_active
    };
    let thumb = div()
        .absolute()
        .top(px(2.))
        .left(px(if on { 14. } else { 2. }))
        .size(px(16.))
        .rounded_full()
        .bg(faded(
            if on {
                theme.primary_foreground
            } else {
                gpui::white()
            },
            surface,
            choice,
        ))
        .when_shadow(choice == Choice::Ready);
    let body = div()
        .w(px(32.))
        .h(px(20.))
        .rounded(px(10.))
        .bg(faded(track, surface, choice))
        .child(thumb);
    choice_body(id, body, 10., at, on_click, window, cx)
}

/// The mock's `.check`: 16 square, rounded 4, the field's fill in a 1 px line off, the primary
/// fill with a white tick on.
pub fn checkbox(
    id: impl Into<gpui::ElementId>,
    at: ChoiceAt,
    on_click: OnChoice,
    window: &gpui::Window,
    cx: &App,
) -> gpui::AnyElement {
    let ChoiceAt {
        on,
        choice,
        surface,
        ..
    } = at;
    let theme = cx.theme();
    let input = States::current(cx).input_background.0;
    let body = div()
        .size(px(16.))
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center();
    let body = if on {
        body.bg(faded(theme.primary, surface, choice)).child(icon(
            "check",
            12,
            faded(theme.primary_foreground, surface, choice),
        ))
    } else {
        body.bg(faded(input, surface, choice))
            .border_1()
            .border_color(faded(theme.input, surface, choice))
    };
    choice_body(id, body, 4., at, on_click, window, cx)
}

/// The mock's `.radio`: a 16 px circle, the field's fill in a 1 px line off, a 5 px ring of the
/// primary around white on.
pub fn radio(
    id: impl Into<gpui::ElementId>,
    at: ChoiceAt,
    on_click: OnChoice,
    window: &gpui::Window,
    cx: &App,
) -> gpui::AnyElement {
    let ChoiceAt {
        on,
        choice,
        surface,
        ..
    } = at;
    let theme = cx.theme();
    let input = States::current(cx).input_background.0;
    let body = div()
        .size(px(16.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center();
    let body = if on {
        body.bg(faded(theme.primary, surface, choice)).child(
            div()
                .size(px(6.))
                .rounded_full()
                .bg(faded(theme.primary_foreground, surface, choice)),
        )
    } else {
        body.bg(faded(input, surface, choice))
            .border_1()
            .border_color(faded(theme.input, surface, choice))
    };
    choice_body(id, body, 8., at, on_click, window, cx)
}

/// The mock's `.seg`: its options in a 2 px inset of the secondary fill, rounded 8; each 24 tall
/// with 10 a side, medium and muted, the selected one raised on the background. Focusable as
/// one control: Left and Right choose the one before or after, and a click chooses that one.
pub fn segmented(
    id: impl Into<gpui::ElementId>,
    options: &[&'static str],
    selected: usize,
    focus: &gpui::FocusHandle,
    on_select: impl Fn(usize, &mut gpui::Window, &mut App) + 'static,
    window: &gpui::Window,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    use gpui::prelude::FluentBuilder as _;
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};
    let theme = cx.theme();
    let raised = if theme.mode.is_dark() {
        gpui::rgb(0x48484c).into()
    } else {
        theme.background
    };
    let on_select = std::rc::Rc::new(on_select);
    let count = options.len();
    let keys = on_select.clone();
    let segments = options.iter().enumerate().map(|(ix, label)| {
        let on_select = on_select.clone();
        let chosen = ix == selected;
        div()
            .id(ix)
            .h(px(24.))
            .px(px(10.))
            .rounded(px(6.))
            .flex()
            .items_center()
            .when(chosen, |s| {
                s.bg(raised).shadow(vec![BoxShadow {
                    color: gpui::black().opacity(0.2),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                    inset: false,
                }])
            })
            .child(text(
                13.,
                500,
                if chosen {
                    theme.foreground
                } else {
                    theme.muted_foreground
                },
                *label,
            ))
            .on_click(move |_, window, cx| on_select(ix, window, cx))
    });
    div()
        .relative()
        .flex()
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(theme.secondary)
        .children(segments)
        .id(id)
        .track_focus(focus)
        .on_key_down(move |event, window, cx| {
            let next = match event.keystroke.key.as_str() {
                "left" => selected.checked_sub(1),
                "right" => (selected + 1 < count).then_some(selected + 1),
                _ => None,
            };
            if let Some(next) = next {
                keys(next, window, cx);
            }
        })
        .when(ring_shown(focus, window), |s| {
            s.child(focus_ring_over(8., theme.background, cx))
        })
}

trait ThumbShadow {
    fn when_shadow(self, ready: bool) -> Self;
}

impl ThumbShadow for gpui::Div {
    /// The mock's thumb shadow, `0 1px 2px` at a quarter black; none disabled, where it would
    /// darken the faded track.
    fn when_shadow(self, ready: bool) -> Self {
        if !ready {
            return self;
        }
        self.shadow(vec![BoxShadow {
            color: gpui::black().opacity(0.25),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: false,
        }])
    }
}

// The mock's fields: `.input` and what is built on it (DESIGN, Components › Fields).

/// A field's fill: the window's background in dark, the input background in light.
pub fn field_fill(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        cx.theme().background
    } else {
        States::current(cx).input_background.0
    }
}

/// How a field is drawn besides what it holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FieldLook {
    pub focused: bool,
    pub problem: bool,
    pub disabled: bool,
}

/// The mock's `.input`: 34 tall, rounded 8, 10 a side, the field's fill in a 1 px line, the
/// ring and the selection's halo while focused, the failed colour's line with a problem, and
/// DESIGN's disabled look. What it holds sits in a row 8 apart.
pub fn field_box(look: FieldLook, cx: &App) -> gpui::Div {
    use gpui::prelude::FluentBuilder as _;
    let theme = cx.theme();
    let line = if look.problem {
        States::current(cx).failed.solid.0
    } else if look.focused {
        theme.ring
    } else {
        theme.input
    };
    h_flex()
        .h(px(34.))
        .min_w_0()
        .gap(px(8.))
        // The mock's line is an inset shadow, inside its 10 px: here it takes 1 of them.
        .px(px(9.))
        .rounded(px(8.))
        .bg(field_fill(cx))
        .border_1()
        .border_color(line)
        .when(look.focused && !look.problem && !look.disabled, |s| {
            s.shadow(vec![BoxShadow {
                color: theme.selection,
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(3.),
                inset: false,
            }])
        })
        .when(look.disabled, |s| s.opacity(DISABLED_OPACITY))
}

/// A text field: `input` in a [`field_box`], 13 px (12 px mono), with what goes before it (a
/// search icon) and after it (a lock, a unit). The input pads and sizes itself, so what is set
/// on it comes last; a suffix goes after it, not in its own suffix, which keeps 11 px on its
/// right the frame doesn't have (QA 8f779cc/02).
pub fn text_field(
    input: &gpui::Entity<gpui_component::input::InputState>,
    mono: bool,
    look: FieldLook,
    prefix: Option<gpui::AnyElement>,
    suffix: Option<gpui::AnyElement>,
    window: &gpui::Window,
    cx: &App,
) -> gpui::Div {
    use gpui::Focusable as _;
    use gpui::prelude::FluentBuilder as _;
    use gpui_component::input::Input;
    let focused = input.focus_handle(cx).is_focused(window);
    let size = if mono { 12. } else { 13. };
    // The input inherits its face: mono, or sans as typed, both showing what it holds.
    let element = div()
        .flex_1()
        .min_w_0()
        .map(|s| if mono { s.mono() } else { s.typed() })
        .child(
            Input::new(input)
                .appearance(false)
                .disabled(look.disabled)
                .h(px(26.))
                .px_0()
                .py_0()
                .text_size(px(size)),
        );
    #[cfg(test)]
    let element = element.child(tests::FaceProbe(input.entity_id()));
    field_box(
        FieldLook {
            focused: focused || look.focused,
            ..look
        },
        cx,
    )
    .children(prefix)
    .child(element)
    .children(suffix.map(|s| div().flex_none().child(s)))
}

/// The mock's `.select`: what is chosen (or `placeholder`, subtle), and a chevron at the end.
pub fn select_box(
    shown: Option<SharedString>,
    placeholder: &str,
    look: FieldLook,
    cx: &App,
) -> gpui::Div {
    let theme = cx.theme();
    let subtle = States::current(cx).foreground_subtle.0;
    let label = match shown {
        Some(label) => text(13., 400, theme.foreground, label),
        None => text(13., 400, subtle, SharedString::from(placeholder.to_owned())),
    };
    field_box(look, cx)
        .child(
            label
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis(),
        )
        // Lucide's chevron sits inside its box; the mock's is drawn 1 px from the padding.
        .child(
            icon("chevron-down", 14, theme.muted_foreground)
                .flex_none()
                .relative()
                .left(px(3.5))
                .top(px(-0.5)),
        )
}

/// The mock's `.ferr`: a problem under its field, 12 px in the failed colour after
/// `circle-alert`.
pub fn field_problem(message: impl Into<SharedString>, cx: &App) -> gpui::Div {
    let red = States::current(cx).failed.foreground.0;
    gpui::InteractiveElement::debug_selector(h_flex(), || "field-problem".to_owned())
        .items_start()
        .gap(px(6.))
        .child(icon("circle-alert", 14, red).flex_none().mt(px(1.)))
        .child(text(12., 400, red, message).flex_1().min_w_0())
}

/// The mock's `.banner`: an icon, "**Title** · line" in the muted colour, and at most one small
/// button, on the surface, rounded 12.
pub fn notice_banner(
    icon_name: &str,
    title: impl Into<SharedString>,
    line: impl Into<SharedString>,
    action: Option<gpui::AnyElement>,
    cx: &App,
) -> gpui::Div {
    let theme = cx.theme();
    let subtle = States::current(cx).foreground_subtle.0;
    let title: SharedString = title.into();
    let bold = title.len();
    let words = {
        let words = gpui::StyledText::new(format!("{title} · {}", line.into()));
        words.with_highlights([(
            0..bold,
            gpui::HighlightStyle {
                color: Some(theme.foreground),
                font_weight: Some(gpui::FontWeight::MEDIUM),
                ..Default::default()
            },
        )])
    };
    h_flex()
        .gap(px(12.))
        .pl(px(16.))
        .pr(px(12.))
        .py(px(10.))
        .min_h(px(44.))
        .rounded(px(12.))
        .bg(States::current(cx).surface.0)
        .child(icon(icon_name, 16, subtle).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.))
                .line_height(px(line_height(13.)))
                .text_color(theme.muted_foreground)
                .child(words),
        )
        .children(action)
}

/// The mock's `.addlink`: `plus` and the label in the link colour, 24 tall.
pub fn add_link(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    focus: &gpui::FocusHandle,
    disabled: bool,
    on_click: impl Fn(&mut gpui::Window, &mut App) + 'static,
    window: &gpui::Window,
    cx: &App,
) -> gpui::AnyElement {
    use gpui::prelude::FluentBuilder as _;
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};
    let link = cx.theme().link;
    let body = h_flex()
        .relative()
        .h(px(24.))
        .gap(px(6.))
        .px(px(4.))
        .ml(px(-4.))
        .rounded(px(6.))
        .child(icon("plus", 14, link))
        .child(text(13., 400, link, label));
    if disabled {
        return body.opacity(DISABLED_OPACITY).into_any_element();
    }
    let ring = ring_shown(focus, window);
    body.id(id)
        .track_focus(focus)
        .cursor_pointer()
        .on_click(move |_, window, cx| on_click(window, cx))
        .when(ring, |s| s.child(focus_ring_over(6., field_fill(cx), cx)))
        .into_any_element()
}

/// A disclosure (the mock's `.disc`): a muted 13/500 label after a chevron, right when shut
/// and down when open, 28 tall.
pub fn disclosure(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    open: bool,
    focus: &gpui::FocusHandle,
    on_click: impl Fn(&mut gpui::Window, &mut App) + 'static,
    window: &gpui::Window,
    cx: &App,
) -> gpui::AnyElement {
    use gpui::StatefulInteractiveElement as _;
    disclosure_hinted(id, label, None, open, focus, window, cx)
        .on_click(move |_, window, cx| on_click(window, cx))
        .into_any_element()
}

/// [`disclosure`] with a quieter hint after its label (`.disc .hint`: "· 1 claim not checked"),
/// for its caller to give a click.
pub fn disclosure_hinted(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    hint: Option<String>,
    open: bool,
    focus: &gpui::FocusHandle,
    window: &gpui::Window,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    use gpui::prelude::FluentBuilder as _;
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};
    let theme = cx.theme();
    let (muted, hover) = (theme.muted_foreground, theme.accent);
    let subtle = States::current(cx).foreground_subtle.0;
    let ring = ring_shown(focus, window);
    h_flex()
        .id(id)
        .relative()
        .h(px(28.))
        .gap(px(6.))
        .pl(px(4.))
        .pr(px(8.))
        .ml(px(-4.))
        .rounded(px(6.))
        .track_focus(focus)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(
            if open {
                "chevron-down"
            } else {
                "chevron-right"
            },
            14,
            muted,
        ))
        .child(text(13., 500, muted, label))
        .when_some(hint, |s, hint| {
            s.child(text(13., 400, subtle, "·"))
                .child(text(13., 400, subtle, hint))
        })
        .when(ring, |s| {
            s.child(focus_ring_over(6., States::current(cx).surface.0, cx))
        })
        .on_click(|_, _, _| {})
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Context, Entity, InteractiveElement as _, Pixels, Render, Window};
    use gpui_component::{Theme, ThemeMode};

    use super::*;

    thread_local! {
        /// The face each input was last drawn in, by its state's entity: its family and
        /// whether contextual alternates are on.
        pub static FACES: RefCell<std::collections::HashMap<gpui::EntityId, (SharedString, Option<bool>)>> =
            RefCell::default();
    }

    /// Records the text style an input inherits where it is drawn (test builds only).
    #[derive(IntoElement)]
    pub struct FaceProbe(pub gpui::EntityId);

    impl gpui::RenderOnce for FaceProbe {
        fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
            let style = window.text_style();
            let calt = style.font_features.is_calt_enabled();
            FACES.with(|f| {
                f.borrow_mut()
                    .insert(self.0, (style.font_family.clone(), calt))
            });
            div().absolute().size_0()
        }
    }

    /// The face `input` was last drawn in.
    pub fn face_of<T: 'static>(input: &Entity<T>) -> Option<(SharedString, Option<bool>)> {
        FACES.with(|f| f.borrow().get(&input.entity_id()).cloned())
    }

    /// The sans twin of `mono`: Inter with its contextual alternates off.
    #[test]
    fn typed_is_inter_with_its_alternates_off() {
        let mut styled = gpui::div().typed();
        let text = &styled.style().text;
        assert_eq!(text.font_family.as_ref().map(|f| f.as_ref()), Some(SANS));
        let features = text.font_features.clone().unwrap_or_default();
        assert_eq!(features.is_calt_enabled(), Some(false));
    }

    /// Every input element's statement sets its face, `.mono()` or `.typed()`, so no input
    /// is drawn in a face (and features) set elsewhere.
    #[test]
    fn every_input_sets_its_face() {
        // Built, so this test's own text doesn't match.
        let makers = [
            ["Input", "::new("].concat(),
            ["Textarea", "::new("].concat(),
        ];
        let faces = [".mono()", ".typed()"];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src];
        let mut found = 0;
        let mut bare = Vec::new();
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for maker in &makers {
                for (at, _) in text.match_indices(maker.as_str()) {
                    // Its statement: from the `let` before it to the `;` after it.
                    let before = text.get(..at).unwrap_or_default();
                    let after = text.get(at..).unwrap_or_default();
                    let start = before.rfind("let ").unwrap_or(0);
                    let end = after.find(';').map_or(text.len(), |e| at + e);
                    let statement = text.get(start..end).unwrap_or_default();
                    found += 1;
                    if !faces.iter().any(|f| statement.contains(f)) {
                        let line = before.lines().count();
                        bare.push(format!("{}:{line}", path.display()));
                    }
                }
            }
        }
        assert!(
            bare.is_empty(),
            "an input with no face of its own: {bare:#?}"
        );
        assert!(found >= 3, "the scan found the inputs: {found}");
    }

    /// A long value fills each line of its bubble, its characters all there in order.
    #[test]
    fn a_long_value_fills_each_line() {
        let whole = format!("--cql={}", "x".repeat(194));
        let lines = filled_lines(&whole, 66);
        assert_eq!(
            lines.iter().map(|l| l.chars().count()).collect::<Vec<_>>(),
            [66, 66, 66, 2]
        );
        assert_eq!(lines.concat(), whole);
        assert_eq!(filled_lines("--site", 66), ["--site"]);
        assert_eq!(filled_lines("ab", 0), ["a", "b"]);
    }

    /// QA 453b516: mono shows what it holds. The helper sets the face with its ligatures off,
    /// so `>=` stays two characters.
    #[test]
    fn mono_is_the_mono_face_with_its_ligatures_off() {
        let mut styled = gpui::div().mono();
        let text = &styled.style().text;
        assert_eq!(
            text.font_family.as_ref().map(|f| f.as_ref()),
            Some(crate::assets::MONO)
        );
        let features = text.font_features.clone().unwrap_or_default();
        assert_eq!(features.is_calt_enabled(), Some(false));
        let font = mono_font();
        assert_eq!(font.family.as_ref(), crate::assets::MONO);
        assert_eq!(font.features.is_calt_enabled(), Some(false));
    }

    /// Every mono text goes through `StyledExt::mono` or `mono_font`: no other line of the app's
    /// source sets a font to the mono face.
    #[test]
    fn the_mono_face_is_set_only_through_the_helper() {
        // Built, so this test's own text doesn't match.
        let name = ["MO", "NO"].concat();
        let sets = [["font_", "family("].concat(), ["font", "("].concat()];
        let helpers = [
            ["..gpui::font(crate::assets::", &name, ")"].concat(),
            ["self.font_family(crate::assets::", &name, ")"].concat(),
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src];
        let mut found = Vec::new();
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for (n, line) in text.lines().enumerate() {
                if line.contains(&name) && sets.iter().any(|s| line.contains(s.as_str())) {
                    found.push((path.clone(), n + 1, line.trim().to_owned()));
                }
            }
        }
        let elsewhere: Vec<_> = found
            .iter()
            .filter(|(path, _, line)| !(path.ends_with("ui.rs") && helpers.contains(line)))
            .collect();
        assert!(
            elsewhere.is_empty(),
            "set mono with .mono() or mono_font(): {elsewhere:#?}"
        );
        assert_eq!(found.len(), 2, "the two helpers: {found:#?}");
    }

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

    pub(crate) fn bounds(
        cx: &mut gpui::VisualTestContext,
        selector: &'static str,
    ) -> gpui::Bounds<Pixels> {
        cx.debug_bounds(selector).unwrap()
    }

    /// The solid background painted exactly over `selector`'s bounds.
    pub(crate) fn fill(cx: &mut gpui::VisualTestContext, selector: &'static str) -> Option<Hsla> {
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
        assert_eq!(regular.height, px(32.));
        assert_eq!(regular.width, approve.width + px(2. * 12.));
        let main = bounds(cx, "main").size;
        assert_eq!(main.height, px(34.));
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
        assert_eq!(busy.height, px(32.));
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

    /// One ready button of each kind, labelled "Edit", beside the label alone.
    struct Kinds;

    const KINDS: [(&str, ButtonKind); 6] = [
        ("secondary", ButtonKind::Secondary),
        ("plain", ButtonKind::Plain),
        ("plain-fg", ButtonKind::PlainForeground),
        ("plain-danger", ButtonKind::PlainDanger),
        ("danger", ButtonKind::Danger),
        ("link", ButtonKind::Link),
    ];

    impl Render for Kinds {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            window.set_rem_size(cx.theme().font_size);
            let fg = cx.theme().foreground;
            let fit = |selector: &'static str| {
                div()
                    .flex()
                    .flex_none()
                    .debug_selector(move || selector.into())
            };
            div()
                .p(px(40.))
                .flex()
                .items_start()
                .gap(px(10.))
                .children(KINDS.map(|(selector, kind)| {
                    fit(selector).child(button(
                        selector,
                        "Edit",
                        kind,
                        ButtonHeight::Regular,
                        ButtonState::Ready,
                        cx,
                    ))
                }))
                .child(fit("edit").child(text(13., 400, fg, "Edit")))
        }
    }

    fn kinds(cx: &mut gpui::TestAppContext) -> &mut gpui::VisualTestContext {
        init(cx);
        let (_, cx) = cx.add_window_view(|_, _| Kinds);
        cx.run_until_parked();
        cx
    }

    /// The mock's fills, as the library would not draw them: its danger button is a 20 % tint,
    /// its default one a background with an outline.
    #[gpui::test]
    fn each_kind_rests_in_the_mocks_fill(cx: &mut gpui::TestAppContext) {
        let cx = kinds(cx);
        let (secondary, danger) = cx.update(|_, cx| (cx.theme().background, cx.theme().danger));
        assert_eq!(fill(cx, "secondary"), Some(secondary));
        assert_eq!(fill(cx, "danger"), Some(danger));
        for plain in ["plain", "plain-fg", "plain-danger", "link"] {
            let fill = fill(cx, plain);
            assert!(fill.is_none_or(|f| f.a == 0.), "{plain}: {fill:?}");
        }
    }

    #[gpui::test]
    fn under_the_pointer_each_kind_takes_the_mocks_hover(cx: &mut gpui::TestAppContext) {
        let cx = kinds(cx);
        let (secondary, accent, danger) = cx.update(|_, cx| {
            let t = cx.theme();
            (t.secondary_hover, t.accent, t.danger_hover)
        });
        for (selector, hover) in [
            ("secondary", secondary),
            ("plain", accent),
            ("danger", danger),
        ] {
            let centre = bounds(cx, selector).center();
            cx.simulate_mouse_move(centre, None, gpui::Modifiers::default());
            cx.run_until_parked();
            assert_eq!(fill(cx, selector), Some(hover), "{selector}");
        }
    }

    /// The mock's `.btn.link`: the label alone, no height or padding of its own.
    #[gpui::test]
    fn a_link_is_its_label(cx: &mut gpui::TestAppContext) {
        let cx = kinds(cx);
        let edit = bounds(cx, "edit").size;
        let link = bounds(cx, "link").size;
        assert_eq!(link.width, edit.width);
        assert!(link.height < px(28.), "{link:?}");
    }

    /// A switch, a checkbox and a radio, ready, then the same disabled, and both segmented
    /// controls, each counting what it is given.
    struct Choices {
        focus: Vec<gpui::FocusHandle>,
        on: Rc<RefCell<Vec<&'static str>>>,
        selected: Rc<RefCell<usize>>,
    }

    const CHOICES: [&str; 6] = [
        "switch",
        "check",
        "radio",
        "switch-off",
        "check-off",
        "radio-off",
    ];

    impl Render for Choices {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let surface = cx.theme().background;
            let mut row = div().p(px(40.)).flex().items_start().gap(px(10.));
            for (ix, id) in CHOICES.into_iter().enumerate() {
                let choice = if ix < 3 {
                    Choice::Ready
                } else {
                    Choice::Disabled
                };
                let draw = match ix % 3 {
                    0 => switch,
                    1 => checkbox,
                    _ => radio,
                };
                let on = self.on.clone();
                let on_click: OnChoice = Box::new(move |_, _| on.borrow_mut().push(id));
                let at = ChoiceAt {
                    on: true,
                    choice,
                    focus: &self.focus[ix],
                    surface,
                };
                let control = draw(id, at, on_click, window, cx);
                row = row.child(
                    div()
                        .flex()
                        .flex_none()
                        .debug_selector(move || id.into())
                        .child(control),
                );
            }
            let selected = self.selected.clone();
            let now = *self.selected.borrow();
            row.child(
                segmented(
                    "seg",
                    &["All", "Messages", "As you"],
                    now,
                    &self.focus[6],
                    move |ix, _, _| *selected.borrow_mut() = ix,
                    window,
                    cx,
                )
                .debug_selector(|| "seg".into()),
            )
        }
    }

    /// The choices clicked, in order.
    type Clicked = Rc<RefCell<Vec<&'static str>>>;

    fn choices(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<Choices>,
        Clicked,
        Rc<RefCell<usize>>,
        &mut gpui::VisualTestContext,
    ) {
        init(cx);
        let on = Rc::new(RefCell::new(Vec::new()));
        let selected = Rc::new(RefCell::new(0));
        let (view, cx) = cx.add_window_view({
            let (on, selected) = (on.clone(), selected.clone());
            move |_, cx| Choices {
                focus: (0..7)
                    .map(|ix| cx.focus_handle().tab_index(ix).tab_stop(true))
                    .collect(),
                on,
                selected,
            }
        });
        cx.run_until_parked();
        (view, on, selected, cx)
    }

    /// Draws the window again: the views here keep their state outside GPUI, so nothing
    /// notifies.
    fn redraw(cx: &mut gpui::VisualTestContext) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    fn press(cx: &mut gpui::VisualTestContext, key: &'static str) {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        redraw(cx);
    }

    /// The mock's `.switch.on`: 32 × 20 in the primary, the thumb 2 in from its right edge.
    #[gpui::test]
    fn a_switch_is_the_mocks(cx: &mut gpui::TestAppContext) {
        let (_, _, _, cx) = choices(cx);
        let primary = cx.update(|_, cx| cx.theme().primary);
        let track = bounds(cx, "switch");
        assert_eq!(track.size, gpui::size(px(32.), px(20.)));
        assert_eq!(fill(cx, "switch"), Some(primary));
        // In the window's device pixels.
        let (thumb, track) = cx.update(|window, cx| {
            let track = track.scale(window.scale_factor());
            let thumb = window
                .painted_quads()
                .iter()
                .find(|q| {
                    q.background.as_solid() == Some(cx.theme().primary_foreground)
                        && track.contains(&q.bounds.origin)
                })
                .map(|q| q.bounds);
            (thumb, track)
        });
        let thumb = thumb.unwrap();
        let scale = track.size.width.0 / 32.;
        assert_eq!(thumb.size.width.0, 16. * scale);
        assert_eq!(thumb.size.height.0, 16. * scale);
        assert_eq!(thumb.right().0, track.right().0 - 2. * scale);
        assert_eq!(thumb.top().0, track.top().0 + 2. * scale);
        // Disabled, as when ready over the window, at 40 %: one colour, blended.
        let surface = cx.update(|_, cx| cx.theme().background);
        assert_eq!(
            fill(cx, "switch-off"),
            Some(surface.blend(primary.opacity(DISABLED_OPACITY)))
        );
    }

    /// Ready, a choice takes the click, and Space or Enter with the focus; disabled, neither,
    /// and Tab passes it by.
    #[gpui::test]
    fn a_disabled_choice_takes_no_click_and_no_focus(cx: &mut gpui::TestAppContext) {
        let (view, on, _, cx) = choices(cx);
        for id in CHOICES {
            let centre = bounds(cx, id).center();
            cx.simulate_click(centre, gpui::Modifiers::default());
        }
        assert_eq!(*on.borrow(), vec!["switch", "check", "radio"]);
        on.borrow_mut().clear();
        // The last click gave the radio the focus; Tab passes the three disabled ones for the
        // segmented control, then comes round to the ready ones.
        let focus = view.read_with(cx, |view, _| view.focus.clone());
        cx.update(|window, cx| {
            assert!(focus[2].is_focused(window));
            window.focus_next(cx);
            assert!(focus[6].is_focused(window));
        });
        for key in ["space", "enter", "space"] {
            cx.update(|window, cx| {
                window.focus_next(cx);
                window.draw(cx).clear(cx);
            });
            press(cx, key);
        }
        assert_eq!(*on.borrow(), vec!["switch", "check", "radio"]);
    }

    #[gpui::test]
    fn a_segmented_control_chooses_by_click_and_by_arrow(cx: &mut gpui::TestAppContext) {
        let (_, _, selected, cx) = choices(cx);
        let seg = bounds(cx, "seg");
        // The last option, near the control's right end.
        let point = gpui::point(seg.right() - px(12.), seg.center().y);
        cx.simulate_click(point, gpui::Modifiers::default());
        redraw(cx);
        assert_eq!(*selected.borrow(), 2);
        cx.simulate_click(seg.center(), gpui::Modifiers::default());
        redraw(cx);
        assert_eq!(*selected.borrow(), 1, "the middle option");
        press(cx, "right");
        assert_eq!(*selected.borrow(), 2);
        press(cx, "right");
        assert_eq!(*selected.borrow(), 2, "no option past the last");
        press(cx, "left");
        press(cx, "left");
        press(cx, "left");
        assert_eq!(*selected.borrow(), 0, "none before the first");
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
    pub(crate) fn key_focus(cx: &mut gpui::VisualTestContext, focus: gpui::FocusHandle) {
        cx.update(|window, cx| window.focus(&focus, cx));
        cx.simulate_keystrokes("x");
        cx.run_until_parked();
    }

    /// The hollow quad painted `by` pixels outside `selector`'s bounds: its border colour,
    /// border widths, and its place in the drawing. Quads are drawn by draw order, and those
    /// sharing one in the order of the scene's list, which is the order compared here.
    pub(crate) fn outline(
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

    #[gpui::test]
    fn native_bridges_render_logo_tiles_in_light_and_dark(cx: &mut gpui::TestAppContext) {
        use armageddon_proto::local_api::{Bridge, BuiltinBridge};
        use gpui_component::ThemeMode;

        let renamed_jira: Bridge = serde_json::from_value(serde_json::json!({
            "id": "eng-tickets",
            "name": "Eng Tickets",
            "mode": { "mode": "builtin", "builtin": "jira" },
            "enabled": true,
            "registered_at": "2026-12-15T09:00:00Z",
            "status": { "state": "ok", "since": "2026-12-15T09:00:00Z" },
            "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
        }))
        .unwrap();

        struct Badges(Bridge);
        impl Render for Badges {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .p(px(20.))
                    .flex()
                    .gap(px(8.))
                    .child(
                        builtin_logo(BuiltinBridge::Gitlab, 24., cx)
                            .debug_selector(|| "logo-gitlab".into()),
                    )
                    .child(
                        builtin_logo(BuiltinBridge::Jira, 24., cx)
                            .debug_selector(|| "logo-jira".into()),
                    )
                    .child(
                        builtin_logo(BuiltinBridge::Sentry, 24., cx)
                            .debug_selector(|| "logo-sentry".into()),
                    )
                    .child(
                        builtin_logo(BuiltinBridge::Slack, 24., cx)
                            .debug_selector(|| "logo-slack".into()),
                    )
                    .child(
                        builtin_logo(BuiltinBridge::Splunk, 24., cx)
                            .debug_selector(|| "logo-splunk".into()),
                    )
                    .child(
                        bridge_badge(&self.0, 32., cx).debug_selector(|| "bridge-renamed".into()),
                    )
                    .child(source_badge("slack", 20., cx).debug_selector(|| "source-slack".into()))
                    .child(
                        source_badge("pagerduty", 20., cx)
                            .debug_selector(|| "source-pagerduty".into()),
                    )
            }
        }

        init(cx);
        let (_, cx) = cx.add_window_view(move |_, _| Badges(renamed_jira));
        cx.run_until_parked();

        for (mode, expected_tile) in [
            (ThemeMode::Light, gpui::white()),
            (ThemeMode::Dark, gpui::rgb(0x262422).into()),
        ] {
            cx.update(|_, cx| gpui_component::Theme::change(mode, None, cx));
            cx.run_until_parked();

            for selector in ["logo-gitlab", "logo-jira", "logo-slack", "logo-splunk"] {
                assert_eq!(bounds(cx, selector).size, gpui::size(px(24.), px(24.)));
                assert_eq!(fill(cx, selector), Some(expected_tile), "{selector}");
            }
            assert_eq!(bounds(cx, "logo-sentry").size, gpui::size(px(24.), px(24.)));
            assert_eq!(
                fill(cx, "logo-sentry"),
                Some(gpui::rgb(0x362d59).into()),
                "Sentry logo uses its purple brand tile so its white mark stays visible"
            );
            assert_eq!(
                bounds(cx, "bridge-renamed").size,
                gpui::size(px(32.), px(32.))
            );
            assert_eq!(fill(cx, "bridge-renamed"), Some(expected_tile));
            assert_eq!(
                bounds(cx, "source-slack").size,
                gpui::size(px(20.), px(20.))
            );
            assert_eq!(fill(cx, "source-slack"), Some(expected_tile));
            assert_eq!(
                bounds(cx, "source-pagerduty").size,
                gpui::size(px(20.), px(20.))
            );

            // Unknown custom bridges keep their hashed identity colour monogram.
            let pd_colour = cx.update(|_, cx| {
                States::current(cx).identity[identity::source_colour("pagerduty")].0
            });
            assert_eq!(fill(cx, "source-pagerduty"), Some(pd_colour));
        }
    }

    #[test]
    fn bridge_logo_slug_resolves_native_and_named_bridges() {
        use armageddon_proto::local_api::{Bridge, BuiltinBridge};
        let make =
            |id: &str, name: &str, mode: serde_json::Value, system: Option<&str>| -> Bridge {
                let mut value = serde_json::json!({
                    "id": id,
                    "name": name,
                    "mode": mode,
                    "enabled": true,
                    "registered_at": "2026-12-15T09:00:00Z",
                    "status": { "state": "ok", "since": "2026-12-15T09:00:00Z" },
                    "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
                });
                if let Some(sys) = system {
                    value["hello"] = serde_json::json!({
                        "at": "2026-12-15T09:00:00Z",
                        "protocol": "1.0",
                        "name": format!("{sys}-bridge"),
                        "version": "1.0.0",
                        "system": sys,
                        "scopes": [],
                        "event_kinds": [],
                        "action_kinds": [],
                        "request_kinds": [],
                        "has_settings": false,
                    });
                }
                serde_json::from_value(value).unwrap()
            };

        for builtin in BuiltinBridge::ALL {
            let renamed = make(
                "work-instance",
                "Work Instance",
                serde_json::json!({ "mode": "builtin", "builtin": builtin.as_str() }),
                None,
            );
            assert_eq!(bridge_logo_slug(&renamed), Some(builtin.as_str()));
        }

        let by_system = make(
            "ops-logs",
            "Ops Logs",
            serde_json::json!({ "mode": "url", "base_url": "http://127.0.0.1:9999" }),
            Some("splunk"),
        );
        assert_eq!(bridge_logo_slug(&by_system), Some("splunk"));

        let custom = make(
            "linear",
            "Linear",
            serde_json::json!({ "mode": "url", "base_url": "http://127.0.0.1:9999" }),
            Some("linear"),
        );
        assert_eq!(bridge_logo_slug(&custom), None);
    }
}
