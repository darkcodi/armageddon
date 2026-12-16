//! Icons and fonts.
//!
//! Icons: our five custom SVGs, the Lucide icons the screens use (chosen at
//! compile time from gpui-kit-assets' catalogue), then gpui-kit-assets' own
//! component icons. Lucide draws with `stroke-width="2"`; DESIGN wants 1.75 at
//! 16 px, 2 at 14, 1.5 at 20 and 1.25 at 28 (the same ~1.2 px line at every
//! size), and the mock draws the 12 px window-control glyphs at 2.5. GPUI rasterises the SVG as it is, so a sized path
//! (`icons/16/inbox.svg`) serves the bytes with the stroke rewritten.

use std::borrow::Cow;

use anyhow::Result;
use gpui::{App, AssetSource, SharedString};
use gpui_kit_assets::{Assets as KitAssets, icon_assets};

// Lucide 1.43.0 names. Nine of the mock's names were renamed upstream:
// history → rotate-ccw-clock, filter → funnel, file-json → file-braces,
// trash-2 → trash, text → text-align-start, circle-help → circle-question-mark,
// message-circle-question → message-circle-question-mark,
// shield-question → shield-question-mark, smile-plus → face-slightly-smiling-plus.
icon_assets!(
    Lucide,
    [
        ArrowUpRight,
        Bell,
        Cable,
        Check,
        ChevronRight,
        Circle,
        CircleCheck,
        CircleDashed,
        Clock,
        Ellipsis,
        Inbox,
        LayoutGrid,
        ListChecks,
        ListFilter,
        MessageCircle,
        Minus,
        Moon,
        PanelLeft,
        RotateCcwClock,
        Search,
        Settings,
        ShieldCheck,
        Square,
        SquareTerminal,
        SunMoon,
        X,
    ]
);

/// The custom icons of `docs/design/mock/src/icons/`, on the same 24 grid.
const CUSTOM: &[(&str, &[u8])] = &[
    (
        "icons/app-mark.svg",
        include_bytes!("../../../docs/design/mock/src/icons/app-mark.svg"),
    ),
    (
        "icons/dot.svg",
        include_bytes!("../../../docs/design/mock/src/icons/dot.svg"),
    ),
    (
        "icons/needs.svg",
        include_bytes!("../../../docs/design/mock/src/icons/needs.svg"),
    ),
    (
        "icons/ws-doing.svg",
        include_bytes!("../../../docs/design/mock/src/icons/ws-doing.svg"),
    ),
    (
        "icons/ws-next.svg",
        include_bytes!("../../../docs/design/mock/src/icons/ws-next.svg"),
    ),
];

/// The icon sizes DESIGN names, with the stroke each one draws at.
/// 12 is the Linux window controls' glyph, drawn heavier (2.5) as the mock does.
const SIZES: &[(u32, &str)] = &[
    (12, "2.5"),
    (14, "2"),
    (16, "1.75"),
    (20, "1.5"),
    (28, "1.25"),
];

pub struct Assets;

impl Assets {
    fn load_plain(path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = CUSTOM.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some(bytes) = Lucide.load(path)? {
            return Ok(Some(bytes));
        }
        // The kit's source answers an unknown path with an error; GPUI only
        // needs to know it isn't there.
        Ok(KitAssets.load(path).ok().flatten())
    }
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match sized(path) {
            Some((stroke, plain)) => {
                Ok(Self::load_plain(&plain)?.map(|svg| restroke(&svg, stroke)))
            }
            None => Self::load_plain(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all: Vec<SharedString> = CUSTOM
            .iter()
            .map(|(p, _)| *p)
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect();
        all.extend(Lucide.list(path)?);
        all.extend(KitAssets.list(path)?);
        all.sort();
        all.dedup();
        Ok(all)
    }
}

/// `icons/16/inbox.svg` → the stroke for 16 and `icons/inbox.svg`.
fn sized(path: &str) -> Option<(&'static str, String)> {
    let rest = path.strip_prefix("icons/")?;
    let (size, name) = rest.split_once('/')?;
    let size: u32 = size.parse().ok()?;
    let stroke = SIZES.iter().find(|(s, _)| *s == size)?.1;
    Some((stroke, format!("icons/{name}")))
}

/// Rewrites the 24-grid stroke of 2 (and only that) to `stroke`.
fn restroke(svg: &[u8], stroke: &str) -> Cow<'static, [u8]> {
    let text = String::from_utf8_lossy(svg);
    Cow::Owned(
        text.replace("stroke-width=\"2\"", &format!("stroke-width=\"{stroke}\""))
            .into_bytes(),
    )
}

/// The path of icon `name` (a Lucide or custom file name) drawn at `size`.
pub fn icon_path(name: &str, size: u32) -> SharedString {
    format!("icons/{size}/{name}.svg").into()
}

/// The text families: Inter up to 15 px, Inter Display from 20 px (titles,
/// figures), JetBrains Mono for code.
///
/// Static files, not InterVariable.ttf: GPUI's Linux text system opens every
/// face at weight 400 (`get_font(id, Weight::NORMAL)` in gpui_renderer_wgpu's
/// cosmic_text_system.rs), so a variable font's weight axis is never set and
/// 500 and 600 draw as 400. The variable file's family is also "Inter
/// Variable", not "Inter".
pub const SANS: &str = "Inter";
pub const DISPLAY: &str = "Inter Display";

/// Inter 4.1 and JetBrains Mono 2.304, both SIL OFL 1.1; see
/// crates/app/assets/fonts/SOURCES.md (moved there in M3-shell).
pub const FONT_FILES: &[&[u8]] = &[
    include_bytes!("../../../crates/app/assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../crates/app/assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../crates/app/assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../../crates/app/assets/fonts/InterDisplay-SemiBold.ttf"),
    include_bytes!("../../../crates/app/assets/fonts/JetBrainsMono-Regular.ttf"),
];

pub fn load_fonts(cx: &mut App) -> Result<()> {
    cx.text_system()
        .add_fonts(FONT_FILES.iter().map(|f| Cow::Borrowed(*f)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(path: &str) -> String {
        let bytes = Assets
            .load(path)
            .unwrap()
            .unwrap_or_else(|| panic!("{path} missing"));
        String::from_utf8(bytes.into_owned()).unwrap()
    }

    #[test]
    fn sized_paths_get_the_stroke_for_their_size() {
        assert!(load("icons/16/inbox.svg").contains("stroke-width=\"1.75\""));
        assert!(load("icons/14/inbox.svg").contains("stroke-width=\"2\""));
        assert!(load("icons/20/inbox.svg").contains("stroke-width=\"1.5\""));
        assert!(load("icons/28/inbox.svg").contains("stroke-width=\"1.25\""));
        assert!(!load("icons/16/inbox.svg").contains("stroke-width=\"2\""));
        // The unsized path is the file as it ships.
        assert!(load("icons/inbox.svg").contains("stroke-width=\"2\""));
    }

    #[test]
    fn every_icon_the_screens_use_resolves() {
        for name in crate::shell::ICONS {
            for (size, _) in SIZES {
                load(&icon_path(name, *size));
            }
        }
    }

    #[test]
    fn custom_icons_resolve_and_keep_other_strokes() {
        // app-mark draws at 2.4 on purpose: not a Lucide stroke, left alone.
        assert!(load("icons/16/app-mark.svg").contains("stroke-width=\"2.4\""));
        assert!(load("icons/16/ws-doing.svg").contains("stroke-width=\"1.75\""));
    }

    #[test]
    fn component_icons_still_resolve() {
        // gpui-component draws its own icons from these paths (window controls, chevrons).
        load("icons/window-close.svg");
        load("icons/chevron-down.svg");
    }

    #[test]
    fn unknown_sizes_and_names_are_not_found() {
        assert!(Assets.load("icons/16/not-an-icon.svg").unwrap().is_none());
        assert!(Assets.load("icons/15/inbox.svg").unwrap().is_none());
    }

    #[test]
    fn fonts_are_truetype() {
        for font in FONT_FILES {
            assert_eq!(&font[..4], &[0, 1, 0, 0], "TrueType outlines (sfnt 1.0)");
        }
    }
}
