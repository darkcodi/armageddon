//! The theme: `armageddon-theme.json` into gpui-component's registry, and
//! `armageddon-states.json` as an app global (plan §3.6).

use anyhow::{Context as _, Result, anyhow};
use gpui::{App, Global, Hsla, Window};
use gpui_component::{Theme, ThemeMode, ThemeRegistry, ThemeSet};
use serde::Deserialize;

/// The design's tokens, embedded so the app needs no file at run time.
pub const THEME_JSON: &str = include_str!("../../../docs/design/tokens/armageddon-theme.json");
pub const STATES_JSON: &str = include_str!("../../../docs/design/tokens/armageddon-states.json");

pub const LIGHT: &str = "Armageddon Light";
pub const DARK: &str = "Armageddon Dark";

/// Registers both themes, makes them the light and dark themes, sets the
/// `States` global, and picks the mode the system asks for.
pub fn init(cx: &mut App) -> Result<()> {
    ThemeRegistry::global_mut(cx).load_themes_from_str(THEME_JSON)?;
    let (light, dark) = {
        let themes = ThemeRegistry::global(cx).themes();
        let get = |name: &str| {
            themes
                .get(name)
                .cloned()
                .ok_or_else(|| anyhow!("theme {name:?} missing from the registry"))
        };
        (get(LIGHT)?, get(DARK)?)
    };
    let theme = Theme::global_mut(cx);
    theme.light_theme = light;
    theme.dark_theme = dark;

    cx.set_global(States::parse_with_theme(STATES_JSON, THEME_JSON)?);
    Theme::change(
        forced_mode().unwrap_or_else(|| cx.window_appearance().into()),
        None,
        cx,
    );
    Ok(())
}

/// Follows the system's light or dark setting for as long as `window` lives.
pub fn follow_system(window: &mut Window, cx: &mut App) {
    if forced_mode().is_some() {
        return;
    }
    Theme::sync_system_appearance(Some(window), cx);
    window
        .observe_window_appearance(|window, cx| {
            eprintln!("s1: system appearance changed: {:?}", window.appearance());
            Theme::sync_system_appearance(Some(window), cx);
        })
        .detach();
}

/// Spike only: `S1_APPEARANCE=light|dark` pins the mode, for screenshots on a
/// screen that has no appearance setting to flip.
fn forced_mode() -> Option<ThemeMode> {
    match std::env::var("S1_APPEARANCE").ok()?.as_str() {
        "light" => Some(ThemeMode::Light),
        "dark" => Some(ThemeMode::Dark),
        _ => None,
    }
}

/// The colours gpui-component has no slot for, per mode.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct States {
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    note: String,
    pub dark: Tokens,
    pub light: Tokens,
}

impl Global for States {}

impl States {
    pub fn parse(json: &str) -> Result<Self> {
        serde_json::from_str(json).context("armageddon-states.json")
    }

    /// Also keeps the theme's own `list.active.background`: gpui-component
    /// caps that colour's alpha at 0.2 when it loads a theme, so an opaque
    /// selected-row colour comes out as a faint tint. We paint selected rows
    /// with the value as written.
    pub fn parse_with_theme(states: &str, theme: &str) -> Result<Self> {
        let mut parsed = Self::parse(states)?;
        let set: ThemeSet = serde_json::from_str(theme).context("armageddon-theme.json")?;
        for (name, tokens) in [(LIGHT, &mut parsed.light), (DARK, &mut parsed.dark)] {
            let raw = set
                .themes
                .iter()
                .find(|t| t.name == name)
                .and_then(|t| t.colors.list_active.clone())
                .with_context(|| format!("{name}: no list.active.background"))?;
            tokens.selected_row = Color::try_from(raw.to_string()).map_err(|e| anyhow!(e))?;
        }
        Ok(parsed)
    }

    /// The tokens of the current mode.
    pub fn current(cx: &App) -> &Tokens {
        let states = cx.global::<States>();
        if Theme::global(cx).mode.is_dark() {
            &states.dark
        } else {
            &states.light
        }
    }
}

/// Every token, read or not yet: the screens of M3 use the rest.
#[allow(dead_code)]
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
    /// From the theme file, not this one: see `States::parse_with_theme`.
    #[serde(skip)]
    pub selected_row: Color,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateColors {
    pub background: Color,
    pub foreground: Color,
    pub border: Color,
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

    #[test]
    fn theme_file_has_both_modes_with_the_f1_values() {
        let set: ThemeSet = serde_json::from_str(THEME_JSON).unwrap();
        let names: Vec<_> = set.themes.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        for theme in &set.themes {
            assert!(names.contains(&theme.name.to_string()));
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
        assert!(names.iter().any(|n| n == LIGHT) && names.iter().any(|n| n == DARK));
    }

    #[test]
    fn states_parse_in_both_modes() {
        let states = States::parse(STATES_JSON).unwrap();
        // Amber is the needs-you solid in both modes and nowhere in identity.
        let amber_dark = Color::try_from("#ff9f0a".to_string()).unwrap();
        assert_eq!(states.dark.needs_you.solid, amber_dark);
        assert!(!states.dark.identity.contains(&amber_dark));
        assert_eq!(states.light.identity.len(), 8);
    }

    #[test]
    fn the_selected_row_keeps_its_opaque_colour() {
        let states = States::parse_with_theme(STATES_JSON, THEME_JSON).unwrap();
        let light = Color::try_from("#e9e9ed".to_string()).unwrap();
        let dark = Color::try_from("#2c2c2f".to_string()).unwrap();
        assert_eq!(states.light.selected_row, light);
        assert_eq!(states.dark.selected_row, dark);
        assert!((states.light.selected_row.0.a - 1.0).abs() < 1e-6);
    }

    #[test]
    fn states_refuse_an_unknown_key() {
        let json = STATES_JSON.replacen("\"chrome\"", "\"chrome.new\"", 1);
        assert!(States::parse(&json).is_err());
    }

    #[test]
    fn colours_parse_with_and_without_alpha() {
        let opaque = Color::try_from("#ff0000".to_string()).unwrap().0;
        assert!((opaque.a - 1.0).abs() < 1e-6);
        let clear = Color::try_from("#ff000000".to_string()).unwrap().0;
        assert!(clear.a.abs() < 1e-6);
        assert!(Color::try_from("ff0000".to_string()).is_err());
        assert!(Color::try_from("#ff00".to_string()).is_err());
        assert!(Color::try_from("#ffé000".to_string()).is_err());
    }
}
