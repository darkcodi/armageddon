//! Resizable sidebar widths and their local persistence.
//!
//! Covers the three sidebars in Armageddon:
//! - Main window navigation sidebar (left)
//! - Workstream Lead agent chat sidebar (right)
//! - Settings window navigation sidebar (left)
//!
//! Widths are the app's own display preference, kept on this machine in [`FILE`] beside
//! Armageddon's `config.toml` (see [`config_folder`]). The daemon never reads it.
//! Fixture runs and tests keep widths in memory only, leaving the person's own config alone.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use armageddon_proto::local_api::paths::Os;
use gpui::{App, Context, Empty, Global, IntoElement, Pixels, Render, Task, Window};
use serde::{Deserialize, Serialize};

/// The file's name in the config folder.
pub const FILE: &str = "layout.json";
/// This layout's number. Another number is read as no file.
pub const FORMAT: u32 = 1;
/// A file larger than this is not read.
pub const MAX_BYTES: u64 = 16 * 1024;

/// Main window left sidebar metrics.
pub const MAIN_DEFAULT: f32 = 232.;
pub const MAIN_MIN: f32 = 192.;
pub const MAIN_MAX: f32 = 480.;
/// Minimum width reserved for the main content pane when the sidebar sits beside it.
/// Equals `LEAD_CHAT_MIN + WS_CONTENT_MIN`, so opening Lead chat never overflows at `NARROW_BELOW`.
pub const MAIN_CONTENT_MIN: f32 = LEAD_CHAT_MIN + WS_CONTENT_MIN;
/// Minimum clickable backdrop kept visible beside the narrow overlay sidebar.
pub const MAIN_OVERLAY_GUTTER: f32 = 80.;

/// Settings window left sidebar metrics.
pub const SETTINGS_DEFAULT: f32 = 232.;
pub const SETTINGS_MIN: f32 = 192.;
pub const SETTINGS_MAX: f32 = 480.;
pub const SETTINGS_CONTENT_MIN: f32 = 480.;

/// Workstream Lead agent right sidebar metrics.
pub const LEAD_CHAT_DEFAULT_WIDE: f32 = 340.;
pub const LEAD_CHAT_DEFAULT_NARROW: f32 = 312.;
pub const LEAD_CHAT_NARROW_BELOW: f32 = 1200.;
pub const LEAD_CHAT_MIN: f32 = 280.;
pub const LEAD_CHAT_MAX: f32 = 960.;
/// Minimum width reserved for the workstream tab content beside Lead chat.
pub const WS_CONTENT_MIN: f32 = 360.;

/// Maximum pointer-to-seam grab offset remembered on press (half the 9 px handle band, rounded).
const MAX_GRAB_OFFSET: f32 = 5.;

/// How long a drag waits after its last move before writing [`FILE`] if no mouse-up flushed it.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

/// Preferred (unclamped-to-viewport) widths chosen by the person; `None` means use the default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Widths {
    pub main_sidebar: Option<f32>,
    pub lead_chat: Option<f32>,
    pub settings_sidebar: Option<f32>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    main_sidebar: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lead_chat: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings_sidebar: Option<f32>,
}

/// Empty drag-preview view carried by main sidebar resize drags.
#[derive(Clone, Copy)]
pub struct MainSidebarDrag;

impl Render for MainSidebarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Empty drag-preview view carried by Settings sidebar resize drags.
#[derive(Clone, Copy)]
pub struct SettingsSidebarDrag;

impl Render for SettingsSidebarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Empty drag-preview view carried by Lead chat sidebar resize drags.
#[derive(Clone, Copy)]
pub struct LeadChatDrag;

impl Render for LeadChatDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The pointer's horizontal offset from the seam when a resize press begins, clamped to the
/// handle's grab band so dragging off-center moves smoothly without an initial jump.
pub fn grab_offset(pointer_x: Pixels, seam_x: f32) -> f32 {
    (f32::from(pointer_x) - seam_x).clamp(-MAX_GRAB_OFFSET, MAX_GRAB_OFFSET)
}

/// Sanitize a single persisted or user-supplied width against its absolute bounds.
fn sanitize(value: Option<f32>, min: f32, max: f32) -> Option<f32> {
    value
        .filter(|v| v.is_finite() && *v > 0.)
        .map(|v| v.clamp(min, max).round())
}

/// Clamped main sidebar width for a window of `viewport_width`.
pub fn clamp_main(preferred: Option<f32>, viewport_width: f32, overlay: bool) -> f32 {
    let want = preferred.unwrap_or(MAIN_DEFAULT);
    let avail = if overlay {
        viewport_width - MAIN_OVERLAY_GUTTER
    } else {
        viewport_width - MAIN_CONTENT_MIN
    };
    let max = avail.clamp(MAIN_MIN, MAIN_MAX);
    want.clamp(MAIN_MIN, max).round()
}

/// Clamped Settings sidebar width for a window of `viewport_width`.
pub fn clamp_settings(preferred: Option<f32>, viewport_width: f32) -> f32 {
    let want = preferred.unwrap_or(SETTINGS_DEFAULT);
    let max = (viewport_width - SETTINGS_CONTENT_MIN).clamp(SETTINGS_MIN, SETTINGS_MAX);
    want.clamp(SETTINGS_MIN, max).round()
}

/// Clamped Lead chat sidebar width for a window of `viewport_width` and workstream pane of
/// `split_width`.
pub fn clamp_lead_chat(preferred: Option<f32>, viewport_width: f32, split_width: f32) -> f32 {
    let default = if viewport_width < LEAD_CHAT_NARROW_BELOW {
        LEAD_CHAT_DEFAULT_NARROW
    } else {
        LEAD_CHAT_DEFAULT_WIDE
    };
    let want = preferred.unwrap_or(default);
    let max = (split_width - WS_CONTENT_MIN).clamp(LEAD_CHAT_MIN, LEAD_CHAT_MAX);
    want.clamp(LEAD_CHAT_MIN, max).round()
}

/// The folder holding `config.toml` on `os`, reading the environment through `var`; `None`
/// with no home. A relative `XDG_CONFIG_HOME` is ignored, as the XDG spec says.
pub fn config_folder(os: Os, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    match os {
        Os::Linux => absolute("XDG_CONFIG_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".config")))
            .map(|config| config.join("armageddon")),
        Os::MacOs => {
            absolute("HOME").map(|home| home.join("Library/Application Support/Armageddon"))
        }
    }
}

/// The layout file for this run: [`crate::api::dev::CONFIG`]'s folder in a debug build that sets
/// it, else this host's config folder.
pub fn host_file() -> Option<PathBuf> {
    crate::api::dev::var(crate::api::dev::CONFIG)
        .map(PathBuf::from)
        .or_else(|| config_folder(Os::HOST, |name| std::env::var_os(name)))
        .map(|folder| folder.join(FILE))
}

/// Reads the saved widths at `path`: defaults for a missing file, and for anything wrong with it
/// (logged once, never surfaced on screen).
pub fn read(path: &Path) -> Widths {
    match try_read(path) {
        Ok(widths) => widths.unwrap_or_default(),
        Err(why) => {
            crate::api::log(format_args!(
                "ignoring the layout file {}: {why}",
                path.display()
            ));
            Widths::default()
        }
    }
}

fn try_read(path: &Path) -> Result<Option<Widths>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("over {MAX_BYTES} bytes"));
    }
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    let format: Format = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if format.format != FORMAT {
        return Err(format!("format {}, not {FORMAT}", format.format));
    }
    let stored: Stored = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    Ok(Some(Widths {
        main_sidebar: sanitize(stored.main_sidebar, MAIN_MIN, MAIN_MAX),
        lead_chat: sanitize(stored.lead_chat, LEAD_CHAT_MIN, LEAD_CHAT_MAX),
        settings_sidebar: sanitize(stored.settings_sidebar, SETTINGS_MIN, SETTINGS_MAX),
    }))
}

/// Keeps `widths` at `path`, whole or not at all (`0600`).
pub fn write(path: &Path, widths: Widths) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Stored {
        format: FORMAT,
        main_sidebar: sanitize(widths.main_sidebar, MAIN_MIN, MAIN_MAX),
        lead_chat: sanitize(widths.lead_chat, LEAD_CHAT_MIN, LEAD_CHAT_MAX),
        settings_sidebar: sanitize(widths.settings_sidebar, SETTINGS_MIN, SETTINGS_MAX),
    })?;
    crate::api::cache::write(path, &bytes)
}

/// App-wide sidebar width state, optionally backed by [`FILE`].
pub struct Sidebars {
    widths: Widths,
    file: Option<PathBuf>,
    dirty: bool,
    writing: bool,
    next: Option<Widths>,
    debounce: Option<Task<()>>,
}

impl Global for Sidebars {}

impl Sidebars {
    /// Initializes the global sidebar widths, reading `file` when provided (`None` keeps changes
    /// in memory only).
    pub fn init_with(file: Option<PathBuf>, cx: &mut App) {
        let widths = file.as_deref().map_or_default(read);
        cx.set_global(Self {
            widths,
            file,
            dirty: false,
            writing: false,
            next: None,
            debounce: None,
        });
    }

    fn ensure(cx: &mut App) -> &mut Self {
        if !cx.has_global::<Self>() {
            Self::init_with(None, cx);
        }
        cx.global_mut::<Self>()
    }

    pub fn widths(cx: &App) -> Widths {
        cx.try_global::<Self>().map_or_default(|s| s.widths)
    }

    pub fn set_main(width: Option<f32>, save_now: bool, cx: &mut App) {
        let sanitized = sanitize(width, MAIN_MIN, MAIN_MAX);
        Self::update_field(|w| &mut w.main_sidebar, sanitized, save_now, cx);
    }

    pub fn set_settings(width: Option<f32>, save_now: bool, cx: &mut App) {
        let sanitized = sanitize(width, SETTINGS_MIN, SETTINGS_MAX);
        Self::update_field(|w| &mut w.settings_sidebar, sanitized, save_now, cx);
    }

    pub fn set_lead_chat(width: Option<f32>, save_now: bool, cx: &mut App) {
        let sanitized = sanitize(width, LEAD_CHAT_MIN, LEAD_CHAT_MAX);
        Self::update_field(|w| &mut w.lead_chat, sanitized, save_now, cx);
    }

    /// Flushes any pending debounced write immediately (for example, when a resize drag ends).
    pub fn flush(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let state = cx.global_mut::<Self>();
        state.debounce = None;
        if !state.dirty {
            return;
        }
        state.dirty = false;
        let widths = state.widths;
        keep(widths, cx);
    }

    fn update_field(
        slot: impl FnOnce(&mut Widths) -> &mut Option<f32>,
        value: Option<f32>,
        save_now: bool,
        cx: &mut App,
    ) {
        let state = Self::ensure(cx);
        let field = slot(&mut state.widths);
        if *field == value {
            if save_now {
                Self::flush(cx);
            }
            return;
        }
        *field = value;
        if state.file.is_none() {
            return;
        }
        if save_now {
            state.debounce = None;
            state.dirty = false;
            let widths = state.widths;
            keep(widths, cx);
        } else {
            state.dirty = true;
            state.debounce = None;
            let task = cx.spawn(async move |cx| {
                cx.background_executor().timer(SAVE_DEBOUNCE).await;
                cx.update(Self::flush);
            });
            cx.global_mut::<Self>().debounce = Some(task);
        }
    }
}

/// Writes `widths` off the UI thread, serializing overlapping writes so the latest value wins.
fn keep(widths: Widths, cx: &mut App) {
    let state = cx.global_mut::<Sidebars>();
    let Some(path) = state.file.clone() else {
        return;
    };
    if state.writing {
        state.next = Some(widths);
        return;
    }
    state.writing = true;
    let write_task = cx
        .background_executor()
        .spawn(async move { write(&path, widths) });
    cx.spawn(async move |cx| {
        let written = write_task.await;
        cx.update(|cx| {
            if let Err(why) = &written {
                crate::api::log(format_args!("couldn't keep the sidebar layout: {why}"));
            }
            if !cx.has_global::<Sidebars>() {
                return;
            }
            let state = cx.global_mut::<Sidebars>();
            state.writing = false;
            if let Some(next) = state.next.take() {
                keep(next, cx);
            }
        });
    })
    .detach();
}

/// Active clamped main sidebar width for `window`.
pub fn main_width(window: &Window, overlay: bool, cx: &App) -> f32 {
    clamp_main(
        Sidebars::widths(cx).main_sidebar,
        f32::from(window.viewport_size().width),
        overlay,
    )
}

/// Active clamped Settings sidebar width for `window`.
pub fn settings_width(window: &Window, cx: &App) -> f32 {
    clamp_settings(
        Sidebars::widths(cx).settings_sidebar,
        f32::from(window.viewport_size().width),
    )
}

/// Active clamped Lead chat sidebar width for `window` and a workstream pane `split_width` wide.
pub fn lead_chat_width(window: &Window, split_width: f32, cx: &App) -> f32 {
    clamp_lead_chat(
        Sidebars::widths(cx).lead_chat,
        f32::from(window.viewport_size().width),
        split_width,
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn the_folder_is_config_tomls() {
        let linux = |pairs: &[(&str, &str)]| config_folder(Os::Linux, env(pairs));
        assert_eq!(
            linux(&[("XDG_CONFIG_HOME", "/c"), ("HOME", "/home/z")]),
            Some(PathBuf::from("/c/armageddon"))
        );
        assert_eq!(
            linux(&[("HOME", "/home/z")]),
            Some(PathBuf::from("/home/z/.config/armageddon"))
        );
        assert_eq!(
            linux(&[("XDG_CONFIG_HOME", "relative"), ("HOME", "/home/z")]),
            Some(PathBuf::from("/home/z/.config/armageddon"))
        );
        assert_eq!(linux(&[]), None);
        assert_eq!(
            config_folder(
                Os::MacOs,
                env(&[("HOME", "/Users/z"), ("XDG_CONFIG_HOME", "/Users/z/c")])
            ),
            Some(PathBuf::from(
                "/Users/z/Library/Application Support/Armageddon"
            ))
        );
    }

    #[test]
    fn clamp_preserves_defaults_and_respects_bounds() {
        assert_eq!(clamp_main(None, 1440., false), MAIN_DEFAULT);
        assert_eq!(clamp_main(None, 1120., false), MAIN_DEFAULT);
        assert_eq!(clamp_main(Some(100.), 1440., false), MAIN_MIN);
        assert_eq!(clamp_main(Some(900.), 1440., false), MAIN_MAX);
        // At 1120px beside content, max main sidebar leaves MAIN_CONTENT_MIN (640px).
        assert_eq!(clamp_main(Some(600.), 1120., false), 480.);
        // In narrow overlay mode, leave clickable gutter on the right.
        assert_eq!(clamp_main(Some(450.), 400., true), 320.);

        assert_eq!(clamp_settings(None, 1440.), SETTINGS_DEFAULT);
        assert_eq!(clamp_settings(None, 720.), SETTINGS_DEFAULT);
        assert_eq!(clamp_settings(Some(400.), 720.), 240.);
        assert_eq!(clamp_settings(Some(100.), 1440.), SETTINGS_MIN);
        assert_eq!(clamp_settings(Some(900.), 1440.), SETTINGS_MAX);

        assert_eq!(clamp_lead_chat(None, 1440., 1208.), LEAD_CHAT_DEFAULT_WIDE);
        assert_eq!(clamp_lead_chat(None, 1150., 918.), LEAD_CHAT_DEFAULT_NARROW);
        assert_eq!(clamp_lead_chat(Some(120.), 1440., 1208.), LEAD_CHAT_MIN);
        assert_eq!(clamp_lead_chat(Some(900.), 1440., 1208.), 848.);
        assert_eq!(clamp_lead_chat(Some(900.), 1120., 640.), LEAD_CHAT_MIN);
    }

    #[test]
    fn widths_round_trip_and_sanitize_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join(FILE);
        let widths = Widths {
            main_sidebar: Some(296.),
            lead_chat: Some(460.),
            settings_sidebar: Some(264.),
        };
        write(&path, widths).unwrap();
        assert_eq!(read(&path), widths);

        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE], "no temporary file is left");

        // Resetting back to defaults writes minimal JSON and reads back as None.
        write(&path, Widths::default()).unwrap();
        assert_eq!(read(&path), Widths::default());
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"format":1}"#);
    }

    #[test]
    fn corrupt_or_incompatible_layout_files_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        assert_eq!(read(&path), Widths::default(), "missing");

        for bad in [
            "not json".to_owned(),
            r#"{"format":2,"main_sidebar":300}"#.to_owned(),
            r#"{"main_sidebar":300}"#.to_owned(),
            format!(
                r#"{{"format":1,"pad":"{}"}}"#,
                "x".repeat(MAX_BYTES as usize)
            ),
        ] {
            fs::write(&path, &bad).unwrap();
            assert_eq!(read(&path), Widths::default());
        }

        // Out-of-range positive values clamp; zero/negative values are ignored.
        fs::write(
            &path,
            r#"{"format":1,"main_sidebar":999,"lead_chat":-5,"settings_sidebar":50}"#,
        )
        .unwrap();
        assert_eq!(
            read(&path),
            Widths {
                main_sidebar: Some(MAIN_MAX),
                lead_chat: None,
                settings_sidebar: Some(SETTINGS_MIN),
            }
        );
    }

    #[gpui::test]
    fn global_persists_on_flush_and_reloads(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        cx.update(|cx| {
            Sidebars::init_with(Some(path.clone()), cx);
            Sidebars::set_main(Some(280.), false, cx);
            Sidebars::set_lead_chat(Some(420.), false, cx);
            Sidebars::set_settings(Some(260.), false, cx);
            Sidebars::flush(cx);
        });
        cx.run_until_parked();

        assert_eq!(
            read(&path),
            Widths {
                main_sidebar: Some(280.),
                lead_chat: Some(420.),
                settings_sidebar: Some(260.),
            }
        );

        // Resetting Lead chat persists immediately.
        cx.update(|cx| Sidebars::set_lead_chat(None, true, cx));
        cx.run_until_parked();
        assert_eq!(
            read(&path),
            Widths {
                main_sidebar: Some(280.),
                lead_chat: None,
                settings_sidebar: Some(260.),
            }
        );
    }
}
