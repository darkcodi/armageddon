//! The theme (plan §3.6): `armageddon-theme.json` into gpui-component's registry, and
//! `armageddon-states.json` (states, identity palette, chrome, surface, diff) as a global. Both
//! are embedded, so the app needs no file at run time. Armageddon always uses the Light theme.

use anyhow::{Context as _, Result, anyhow};
use gpui::{App, Global, Hsla, WindowAppearance};
use gpui_component::{Theme, ThemeMode, ThemeRegistry, ThemeSet};
use serde::Deserialize;

pub const THEME_JSON: &str = include_str!("../../../docs/design/tokens/armageddon-theme.json");
pub const STATES_JSON: &str = include_str!("../../../docs/design/tokens/armageddon-states.json");

pub const LIGHT: &str = "Armageddon Light";

/// Registers the Light theme, sets the [`States`] global, forces the platform window chrome to
/// Light, and switches gpui-component to Light mode.
pub fn init(cx: &mut App) -> Result<()> {
    ThemeRegistry::global_mut(cx).load_themes_from_str(THEME_JSON)?;
    let light = ThemeRegistry::global(cx)
        .themes()
        .get(LIGHT)
        .cloned()
        .ok_or_else(|| anyhow!("theme {LIGHT:?} missing from the registry"))?;
    let theme = Theme::global_mut(cx);
    theme.light_theme = light.clone();
    theme.dark_theme = light;

    cx.set_global(States::parse_with_theme(STATES_JSON, THEME_JSON)?);
    cx.set_window_appearance(Some(WindowAppearance::Light));
    Theme::change(ThemeMode::Light, None, cx);
    Ok(())
}

/// The colours gpui-component has no slot for, in the Light theme.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct States {
    #[allow(
        dead_code,
        reason = "the file's own description, kept by the strict parse"
    )]
    name: String,
    #[allow(
        dead_code,
        reason = "the file's own description, kept by the strict parse"
    )]
    note: String,
    pub light: Tokens,
}

impl Global for States {}

impl States {
    pub fn parse(json: &str) -> Result<Self> {
        serde_json::from_str(json).context("armageddon-states.json")
    }

    /// Also keeps the theme's own `list.active.background`. gpui-component caps that colour's
    /// alpha at 0.2 as it loads a theme, so an opaque selected row would come out as a faint
    /// tint (spike S1). We paint selected rows with the value as written.
    pub fn parse_with_theme(states: &str, theme: &str) -> Result<Self> {
        let mut parsed = Self::parse(states)?;
        let set: ThemeSet = serde_json::from_str(theme).context("armageddon-theme.json")?;
        let raw = set
            .themes
            .iter()
            .find(|t| t.name == LIGHT)
            .and_then(|t| t.colors.list_active.clone())
            .with_context(|| format!("{LIGHT}: no list.active.background"))?;
        parsed.light.selected_row = Color::try_from(raw.to_string()).map_err(|e| anyhow!(e))?;
        Ok(parsed)
    }

    /// The extension tokens.
    pub fn current(cx: &App) -> &Tokens {
        &cx.global::<States>().light
    }
}

/// Every token of the states file, used yet or not: parsing them all keeps the file and the app
/// in step (an unknown key fails).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tokens {
    #[serde(rename = "state.needs_you")]
    pub needs_you: StateColors,
    #[serde(rename = "state.working")]
    pub working: StateColors,
    #[serde(rename = "state.good")]
    pub good: StateColors,
    #[serde(rename = "state.waiting")]
    pub waiting: StateColors,
    #[serde(rename = "state.degraded")]
    pub degraded: StateColors,
    #[serde(rename = "state.failed")]
    pub failed: StateColors,
    #[serde(rename = "state.quiet")]
    pub quiet: StateColors,
    pub chrome: Color,
    pub surface: Color,
    #[serde(rename = "code.background")]
    pub code_background: Color,
    #[serde(rename = "foreground.subtle")]
    pub foreground_subtle: Color,
    #[serde(rename = "border.subtle")]
    pub border_subtle: Color,
    #[serde(rename = "border.strong")]
    pub border_strong: Color,
    #[serde(rename = "input.background")]
    pub input_background: Color,
    #[serde(rename = "status_bar.background")]
    pub status_bar_background: Color,
    #[serde(rename = "status_bar.foreground")]
    pub status_bar_foreground: Color,
    #[serde(rename = "diff.add.background")]
    pub diff_add_background: Color,
    #[serde(rename = "diff.del.background")]
    pub diff_del_background: Color,
    #[serde(rename = "diff.add.foreground")]
    pub diff_add_foreground: Color,
    #[serde(rename = "diff.del.foreground")]
    pub diff_del_foreground: Color,
    #[serde(rename = "line.highlight")]
    pub line_highlight: Color,
    pub identity: [Color; 8],
    /// From the theme file, not this one: see [`States::parse_with_theme`].
    #[serde(skip)]
    pub selected_row: Color,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateColors {
    pub background: Color,
    /// AA as text on every surface.
    pub foreground: Color,
    pub border: Color,
    /// Dots, rings, fills.
    pub solid: Color,
    pub solid_foreground: Color,
}

/// A `#rrggbb` or `#rrggbbaa` colour.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(try_from = "String")]
pub struct Color(pub Hsla);

impl TryFrom<String> for Color {
    type Error = String;

    fn try_from(hex: String) -> Result<Self, Self::Error> {
        let digits = hex
            .strip_prefix('#')
            .filter(|d| (d.len() == 6 || d.len() == 8) && d.is_ascii())
            .ok_or_else(|| format!("not a #rrggbb[aa] colour: {hex:?}"))?;
        let value = u32::from_str_radix(digits, 16).map_err(|e| format!("{hex:?}: {e}"))?;
        let rgba = if digits.len() == 6 {
            (value << 8) | 0xff
        } else {
            value
        };
        Ok(Color(gpui::rgba(rgba).into()))
    }
}

impl From<Color> for Hsla {
    fn from(color: Color) -> Self {
        color.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Color {
        Color::try_from(s.to_string()).unwrap()
    }

    #[test]
    fn the_theme_file_has_only_light_mode_with_the_f1_values() {
        let set: ThemeSet = serde_json::from_str(THEME_JSON).unwrap();
        let names: Vec<_> = set.themes.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, [LIGHT]);
        let theme = &set.themes[0];
        assert_eq!(theme.radius, Some(8), "{} radius", theme.name);
        assert_eq!(theme.radius_lg, Some(12), "{} radius.lg", theme.name);
        assert_eq!(
            theme.window_radius,
            Some(12),
            "{} window.radius",
            theme.name
        );
        assert_eq!(theme.shadow, Some(true), "{} shadow", theme.name);
        assert_eq!(theme.font_family.as_deref(), Some("Inter"));
        assert_eq!(theme.mono_font_family.as_deref(), Some("JetBrains Mono"));
    }

    #[test]
    fn the_switch_track_is_the_off_colour() {
        // gpui-component draws switch.background as the *off* track (on is primary), so it must
        // be secondary.active, as the mock's .switch draws it.
        let set: ThemeSet = serde_json::from_str(THEME_JSON).unwrap();
        let theme = &set.themes[0];
        let colors = &theme.colors;
        assert!(colors.switch.is_some(), "{}", theme.name);
        assert_eq!(colors.switch, colors.secondary_active, "{}", theme.name);
        assert_ne!(colors.switch, colors.primary, "{}", theme.name);
    }

    /// What gpui-component holds after `init`, not just what the file says.
    #[gpui::test]
    fn the_loaded_theme_is_always_light_and_carries_f1_and_the_switch_fix(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            init(cx).unwrap();
            let theme = Theme::global(cx);
            assert_eq!(theme.mode, ThemeMode::Light);
            assert_eq!(theme.light_theme.name.as_ref(), LIGHT);
            assert_eq!(theme.dark_theme.name.as_ref(), LIGHT);
            assert_eq!(theme.radius, gpui::px(8.));
            assert_eq!(theme.radius_lg, gpui::px(12.));
            assert_eq!(theme.window_radius, gpui::px(12.));
            assert!(theme.shadow);
            assert_eq!(theme.switch, theme.secondary_active);
            assert_ne!(theme.switch, theme.primary);
        });
    }

    #[test]
    fn states_parse_in_light_mode_only() {
        let states = States::parse(STATES_JSON).unwrap();
        assert_eq!(states.light.needs_you.solid, hex("#ea580c"));
        assert!(
            !states
                .light
                .identity
                .contains(&states.light.needs_you.solid)
        );
        assert_eq!(states.light.identity.len(), 8);
        assert!(!STATES_JSON.contains("\"dark\""));
    }

    #[test]
    fn the_selected_row_keeps_its_opaque_colour() {
        let states = States::parse_with_theme(STATES_JSON, THEME_JSON).unwrap();
        assert_eq!(states.light.selected_row, hex("#e7e5e4"));
        assert!((states.light.selected_row.0.a - 1.0).abs() < 1e-6);
    }

    #[gpui::test]
    fn warm_surfaces_neutral_actions_and_blue_focus_in_light_mode(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            init(cx).unwrap();
            let t = Theme::global(cx);
            assert_eq!(t.background, hex("#ffffff").0);
            assert_eq!(t.foreground, hex("#1c1917").0);
            assert_eq!(t.button_primary, t.foreground);
            assert_eq!(t.button_primary_foreground, t.background);
            assert_eq!(States::current(cx).chrome, hex("#f5f5f4"));
            assert_eq!(t.ring, hex("#2563eb").0);
            assert_eq!(t.link, hex("#1d4ed8").0);
        });
    }

    #[test]
    fn states_refuse_an_unknown_key() {
        let json = STATES_JSON.replacen("\"chrome\"", "\"chrome.new\"", 1);
        assert!(States::parse(&json).is_err());
    }

    #[test]
    fn colours_parse_with_and_without_alpha() {
        assert!((hex("#ff0000").0.a - 1.0).abs() < 1e-6);
        assert!(hex("#ff000000").0.a.abs() < 1e-6);
        assert!(Color::try_from("ff0000".to_string()).is_err());
        assert!(Color::try_from("#ff00".to_string()).is_err());
        assert!(Color::try_from("#ffé000".to_string()).is_err());
    }
}
