//! Icons and fonts, all embedded.
//!
//! Icons come from three places, looked up in this order:
//! 1. ours, from docs/design/mock/src/icons (the build script embeds that folder);
//! 2. the Lucide icons the screens name, chosen at compile time from gpui-kit-assets;
//! 3. gpui-kit-assets' own set, which gpui-component's controls draw (chevrons, checks, …).
//!
//! Lucide draws at `stroke-width="2"` on a 24 grid. DESIGN wants the same ~1.2 px line at every
//! size: 1.75 at 16 px, 2 at 14, 1.5 at 20, 1.25 at 28, and the mock's Linux window controls draw
//! their 12 px glyphs at 2.5. GPUI rasterises an SVG as it is, so a sized path
//! (`icons/16/inbox.svg`) serves the file with its stroke rewritten.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use gpui::{App, AssetSource, Result, SharedString};
use gpui_kit_assets::{Assets as KitAssets, icon_assets};

// Lucide 1.43.0. Nine of the mock's names were renamed upstream (spike S1): history →
// rotate-ccw-clock, filter → funnel, file-json → file-braces, trash-2 → trash, text →
// text-align-start, circle-help → circle-question-mark, message-circle-question →
// message-circle-question-mark, shield-question → shield-question-mark, smile-plus →
// face-slightly-smiling-plus.
icon_assets!(
    Lucide,
    [
        Activity,
        Archive,
        ArrowDown,
        ArrowRight,
        ArrowUp,
        ArrowUpRight,
        Bell,
        BellRing,
        Bug,
        Cable,
        Check,
        ChevronDown,
        ChevronRight,
        ChevronUp,
        Circle,
        CircleAlert,
        CircleCheck,
        CircleDashed,
        CircleMinus,
        CirclePause,
        CircleSlash,
        CircleX,
        Clock,
        Copy,
        Ellipsis,
        ExternalLink,
        Eye,
        EyeOff,
        FileText,
        Folder,
        Footprints,
        Funnel,
        GitCommitHorizontal,
        GitCompare,
        GitMerge,
        GitPullRequest,
        Hash,
        Handshake,
        House,
        Inbox,
        Info,
        Keyboard,
        Layers,
        LayoutGrid,
        ListChecks,
        ListFilter,
        Lock,
        LockOpen,
        Minus,
        MessageCircle,
        MessageSquare,
        Moon,
        PanelLeft,
        PenLine,
        Pencil,
        Plus,
        Power,
        RefreshCw,
        Reply,
        RotateCcwClock,
        RotateCw,
        Search,
        SearchCode,
        Send,
        Settings,
        ShieldCheck,
        Square,
        SquareTerminal,
        SunMoon,
        Terminal,
        ThumbsUp,
        Ticket,
        TimerOff,
        Trash,
        TriangleAlert,
        User,
        UserRoundPlus,
        X,
    ]
);

/// Ours: `("icons/<name>.svg", bytes)`, from docs/design/mock/src/icons.
const CUSTOM: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/custom_icons.rs"));

/// Full-color Armageddon comet/asteroid app mark rendered via `gpui::img`.
pub const APP_LOGO: &str = "logos/armageddon.svg";
const APP_LOGO_BYTES: &[u8] = include_bytes!("../assets/logos/armageddon.svg");

/// Embedded PNG of the app icon for the macOS Dock and About panel when running unbundled.
pub const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon/256.png");

/// Embedded 128×128 PNG decoded once into an RGBA image for Linux window icons (X11 `_NET_WM_ICON`
/// and Wayland `xdg_toplevel_icon_v1`).
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../assets/icon/128.png");

/// Decoded RGBA window icon for X11 and Wayland taskbars/switchers.
pub fn window_icon() -> Option<Arc<image::RgbaImage>> {
    static ICON: OnceLock<Option<Arc<image::RgbaImage>>> = OnceLock::new();
    ICON.get_or_init(|| {
        image::load_from_memory_with_format(WINDOW_ICON_PNG, image::ImageFormat::Png)
            .ok()
            .map(|decoded| Arc::new(decoded.into_rgba8()))
    })
    .clone()
}

/// Full-color SVG logos for the five native bridges, rendered via `gpui::img`.
const LOGOS: &[(&str, &[u8])] = &[
    (
        "logos/gitlab.svg",
        include_bytes!("../assets/logos/gitlab.svg"),
    ),
    ("logos/jira.svg", include_bytes!("../assets/logos/jira.svg")),
    (
        "logos/sentry.svg",
        include_bytes!("../assets/logos/sentry.svg"),
    ),
    (
        "logos/slack.svg",
        include_bytes!("../assets/logos/slack.svg"),
    ),
    (
        "logos/splunk.svg",
        include_bytes!("../assets/logos/splunk.svg"),
    ),
];

/// The icon sizes DESIGN names, with the stroke each one draws at.
pub const SIZES: &[(u32, &str)] = &[
    (12, "2.5"),
    (14, "2"),
    (15, "1.8"),
    (16, "1.75"),
    (18, "1.8"),
    (20, "1.5"),
    (28, "1.25"),
];

/// The app's asset source: icons only (fonts are loaded into the text system at start).
pub struct Assets;

impl Assets {
    /// Whether `slug` resolves to an embedded icon asset in this app.
    pub fn has_icon(slug: &str) -> bool {
        if slug.is_empty()
            || !slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
        Self::load_plain(&format!("icons/{slug}.svg"))
            .ok()
            .flatten()
            .is_some()
    }

    fn load_plain(path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_LOGO {
            return Ok(Some(Cow::Borrowed(APP_LOGO_BYTES)));
        }
        if let Some((_, bytes)) = CUSTOM.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some((_, bytes)) = LOGOS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some(bytes) = Lucide.load(path)? {
            return Ok(Some(bytes));
        }
        // The kit answers an unknown path with an error; GPUI only needs to know it isn't there.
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
            .chain(LOGOS.iter())
            .chain(std::iter::once(&(APP_LOGO, APP_LOGO_BYTES)))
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

/// `icons/16/inbox.svg` → the stroke for 16, and `icons/inbox.svg`.
fn sized(path: &str) -> Option<(&'static str, String)> {
    let rest = path.strip_prefix("icons/")?;
    let (size, name) = rest.split_once('/')?;
    let size: u32 = size.parse().ok()?;
    let stroke = SIZES.iter().find(|(s, _)| *s == size)?.1;
    Some((stroke, format!("icons/{name}")))
}

/// Rewrites the 24-grid stroke of 2 (and only that) to `stroke`. Our own icons that draw at
/// another width on purpose (app-mark's 2.4) keep it.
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

/// Maps a bridge slug, system name, or display name to its embedded native logo slug, if one
/// exists.
pub fn logo_slug(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "gitlab" => Some("gitlab"),
        "jira" => Some("jira"),
        "sentry" => Some("sentry"),
        "slack" => Some("slack"),
        "splunk" => Some("splunk"),
        _ => None,
    }
}

/// The embedded asset path for a native bridge logo (`"logos/<slug>.svg"`).
pub fn logo_path(slug: &str) -> SharedString {
    format!("logos/{slug}.svg").into()
}

/// Inter for text up to 15 px, Inter Display from 20 px (DESIGN §Type). Static faces: GPUI can't
/// set a variable font's axes (spike S1).
pub const SANS: &str = "Inter";
pub const DISPLAY: &str = "Inter Display";
pub const MONO: &str = "JetBrains Mono";

/// Inter 4.1 and JetBrains Mono 2.304 (SIL OFL 1.1); see assets/fonts/SOURCES.md.
pub const FONT_FILES: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/InterDisplay-SemiBold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
];

/// The bundled fonts as GPUI takes them: on Linux, the emoji font too.
pub fn fonts() -> Vec<Cow<'static, [u8]>> {
    let mut fonts: Vec<_> = FONT_FILES.iter().map(|f| Cow::Borrowed(*f)).collect();
    #[cfg(target_os = "linux")]
    fonts.push(crate::emoji::prepare(crate::emoji::NOTO_COLOR_EMOJI));
    fonts.extend(armageddon_term::fonts().map(Cow::Borrowed));
    fonts
}

/// Fonts to try, in order, for a character the text's own font has no glyph for.
pub fn fallbacks() -> gpui::FontFallbacks {
    let mut families = Vec::new();
    if cfg!(target_os = "linux") {
        families.push(crate::emoji::FAMILY.to_string());
    }
    gpui::FontFallbacks::from_fonts(families)
}

/// Adds the bundled fonts to GPUI's text system. Call once, before the first window.
pub fn load_fonts(cx: &mut App) -> Result<()> {
    cx.text_system().add_fonts(fonts())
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
        assert!(load("icons/12/x.svg").contains("stroke-width=\"2.5\""));
        assert!(load("icons/14/inbox.svg").contains("stroke-width=\"2\""));
        assert!(load("icons/16/inbox.svg").contains("stroke-width=\"1.75\""));
        assert!(load("icons/20/inbox.svg").contains("stroke-width=\"1.5\""));
        assert!(load("icons/28/inbox.svg").contains("stroke-width=\"1.25\""));
        assert!(!load("icons/16/inbox.svg").contains("stroke-width=\"2\""));
        // The unsized path is the file as it ships.
        assert!(load("icons/inbox.svg").contains("stroke-width=\"2\""));
    }

    #[test]
    fn every_custom_icon_in_the_mock_folder_is_embedded() {
        let folder = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/design/mock/src/icons"
        );
        let mut on_disk: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| format!("icons/{}", e.unwrap().file_name().to_string_lossy()))
            .filter(|p| p.ends_with(".svg"))
            .collect();
        on_disk.sort();
        let embedded: Vec<String> = CUSTOM.iter().map(|(p, _)| p.to_string()).collect();
        assert_eq!(embedded, on_disk);
        assert!(embedded.contains(&"icons/ws-doing.svg".to_string()));
    }

    #[test]
    fn custom_icons_keep_their_own_strokes() {
        // app-mark draws at 2.4 on purpose: not a Lucide stroke, left alone.
        assert!(load("icons/16/app-mark.svg").contains("stroke-width=\"2.4\""));
        assert!(load("icons/16/ws-doing.svg").contains("stroke-width=\"1.75\""));
    }

    #[test]
    fn component_icons_still_resolve() {
        load("icons/chevron-down.svg");
        load("icons/check.svg");
    }

    /// Every name the app's code draws with `icon("…"` is in the set: a missing one draws
    /// nothing, with no error.
    #[test]
    fn every_icon_the_app_names_is_there() {
        let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let mut files = vec![std::path::PathBuf::from(src)];
        let mut names = Vec::new();
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for rest in text.split("icon(\"").skip(1) {
                let name = rest.split('"').next().unwrap_or_default();
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                {
                    names.push(name.to_owned());
                }
            }
        }
        assert!(names.iter().any(|n| n == "circle-pause"), "{names:?}");
        for name in names {
            let path = format!("icons/16/{name}.svg");
            assert!(Assets.load(&path).unwrap().is_some(), "{path}");
        }
    }

    #[test]
    fn unknown_sizes_and_names_are_not_found() {
        assert!(Assets.load("icons/16/not-an-icon.svg").unwrap().is_none());
        assert!(Assets.load("icons/13/inbox.svg").unwrap().is_none());
    }

    #[test]
    fn both_navigation_sizes_have_a_scaled_stroke() {
        for size in [15, 18] {
            let svg = load(&format!("icons/{size}/inbox.svg"));
            assert!(svg.contains("stroke-width=\"1.8\""));
        }
    }

    #[test]
    fn every_native_bridge_has_an_embedded_logo() {
        use armageddon_proto::local_api::BuiltinBridge;
        for builtin in BuiltinBridge::ALL {
            let slug = builtin.as_str();
            assert_eq!(logo_slug(slug), Some(slug));
            assert_eq!(logo_slug(builtin.label()), Some(slug));
            let path = logo_path(slug);
            let svg = load(path.as_ref());
            assert!(svg.contains("<svg"), "{path}");
        }
        assert_eq!(logo_slug("confluence"), None);
        assert_eq!(logo_slug(""), None);
    }

    #[test]
    fn app_logo_and_window_icon_are_embedded() {
        let svg = load(APP_LOGO);
        assert!(svg.contains("<svg"), "{APP_LOGO}");
        assert_eq!(logo_slug("armageddon"), None);
        assert_eq!(&APP_ICON_PNG[..8], b"\x89PNG\r\n\x1a\n");
        let icon = window_icon().expect("embedded window icon decodes");
        assert_eq!(icon.dimensions(), (128, 128));
        assert!(
            icon.pixels().any(|px| px.0[3] > 0),
            "window icon should have visible pixels"
        );
    }

    #[test]
    fn fonts_are_truetype() {
        for font in FONT_FILES {
            assert_eq!(&font[..4], &[0, 1, 0, 0], "TrueType outlines (sfnt 1.0)");
        }
    }
}
