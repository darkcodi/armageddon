//! Starting the app: fonts, theme and keys, then the main window, and the Settings window when
//! asked for.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use gpui::{App, AppContext as _, Entity, Focusable as _, Global, Task, WindowHandle};
use gpui_component::Root;

use crate::api::store::{self, Store, StoreHandle};
use crate::clock::Clock;
use crate::keys::{OpenBridges, OpenSettings};
use crate::model::Snapshot;
use crate::settings_window::{Confirming, Page, SettingsWindow};
use crate::shell::Shell;
use crate::{assets, chrome, fixture, keys, theme};

/// What the command line asks for.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    /// `--fixture PATH`: draw this snapshot, at its "now", with no daemon.
    pub fixture: Option<PathBuf>,
    /// `--settings [PAGE]`: open the Settings window too, at `bridges` (the default) or
    /// `bridge:ID`.
    pub settings: Option<Page>,
    /// `--dialog remove|regenerate`: over a bridge's page, ask that, for its picture.
    pub dialog: Option<Confirming>,
}

impl Args {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut parsed = Args::default();
        let mut args = args.into_iter().peekable();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--fixture" => {
                    let path = args.next().context("--fixture needs a path")?;
                    parsed.fixture = Some(path.into());
                }
                "--settings" => {
                    let page = args.next_if(|a| !a.starts_with("--"));
                    parsed.settings = Some(match page.as_deref() {
                        None | Some("bridges") => Page::Bridges,
                        Some(page) => match page.strip_prefix("bridge:") {
                            Some(id) => Page::Bridge(
                                armageddon_proto::BridgeId::try_from(id)
                                    .map_err(|e| anyhow::anyhow!("--settings {page}: {e}"))?,
                            ),
                            None => bail!("--settings takes bridges or bridge:ID, not {page:?}"),
                        },
                    });
                }
                "--dialog" => {
                    parsed.dialog = Some(match args.next().as_deref() {
                        Some("remove") => Confirming::Remove,
                        Some("regenerate") => Confirming::Regenerate,
                        other => bail!("--dialog takes remove or regenerate, not {other:?}"),
                    });
                }
                "--version" => {
                    println!("armageddon {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                other => {
                    bail!(
                        "unknown argument {other:?} (armageddon [--fixture PATH] [--settings [bridges|bridge:ID]] [--dialog remove|regenerate])"
                    )
                }
            }
        }
        Ok(parsed)
    }
}

/// What the app starts with, read and checked before GPUI starts, as the arguments are: a
/// fixture that can't be used is a bad argument, and ends the app before anything opens.
#[derive(Debug)]
pub struct Launch {
    fixture: Option<fixture::Fixture>,
    settings: Option<Page>,
    dialog: Option<Confirming>,
}

impl Launch {
    pub fn new(args: Args) -> Result<Self, fixture::FixtureError> {
        Ok(Self {
            fixture: args.fixture.as_deref().map(fixture::load).transpose()?,
            settings: args.settings,
            dialog: args.dialog,
        })
    }
}

/// The app's windows and what they show.
struct Windows {
    settings: Option<(WindowHandle<Root>, Entity<SettingsWindow>)>,
}

impl Global for Windows {}

/// Everything before the first window: fonts, theme, keys, clock.
pub fn init(clock: Clock, cx: &mut App) -> Result<()> {
    gpui_component::init(cx);
    assets::load_fonts(cx)?;
    theme::init(cx)?;
    keys::bind(cx);
    if reduce_motion_pinned() {
        cx.set_reduce_motion(true);
    }
    cx.set_global(clock);
    cx.on_action(|_: &OpenSettings, cx| open_settings(None, cx));
    cx.on_action(|_: &OpenBridges, cx| open_settings(Some(Page::Bridges), cx));
    Ok(())
}

/// Debug builds only: `ARMAGEDDON_DEV_REDUCE_MOTION=1` holds animations still, for pictures that
/// match the frames. Following the system's own setting is a later item.
fn reduce_motion_pinned() -> bool {
    cfg!(debug_assertions) && std::env::var("ARMAGEDDON_DEV_REDUCE_MOTION").as_deref() == Ok("1")
}

pub fn start(launch: Launch, cx: &mut App) -> Result<()> {
    let (snapshot, clock, api) = match launch.fixture {
        Some(f) => (f.snapshot, Clock::Fixed(f.now), Some((f.api, f.now))),
        // What the daemon says comes through the store.
        None => (Snapshot::default(), Clock::System, None),
    };
    init(clock, cx)?;
    // One store for the app, which every window reads: a fixture's draws with no daemon.
    let store = if let Some((api, now)) = api {
        cx.new(|_| Store::fixture(api, now))
    } else {
        let config = store::Config::host();
        // Linux's GPUI would read the path again at restart, when an install has made it
        // " (deleted)"; macOS's opens the app's bundle, which an update keeps (api::restart).
        #[cfg(target_os = "linux")]
        if let Some(binary) = &config.binary {
            cx.set_restart_path(binary.path().to_owned());
        }
        cx.new(|cx| Store::live(config, cx))
    };
    cx.set_global(StoreHandle(store));
    cx.set_global(Windows { settings: None });

    let options = chrome::options("Armageddon", 1440., 900., (1024., 680.), cx);
    let opened = cx.open_window(options, move |window, cx| {
        theme::follow_system(window, cx);
        let shell = cx.new(|cx| Shell::new(snapshot, cx));
        window.focus(&shell.focus_handle(cx), cx);
        cx.new(|cx| Root::new(shell, window, cx))
    });
    report(opened, "the main window", true, cx);
    if let Some(page) = launch.settings {
        open_settings_asking(Some(page), launch.dialog, cx);
    }
    cx.activate(true);
    Ok(())
}

/// Brings the Settings window forward, opening it if it isn't open, at `page` if given.
pub fn open_settings(page: Option<Page>, cx: &mut App) {
    open_settings_asking(page, None, cx);
}

/// [`open_settings`], then, when it opens, asks `dialog` over its page.
fn open_settings_asking(page: Option<Page>, dialog: Option<Confirming>, cx: &mut App) {
    let settings = cx.global::<Windows>().settings.clone();
    if let Some((handle, view)) = settings {
        let shown = handle.update(cx, |_, window, cx| {
            window.activate_window();
            if let Some(page) = page.clone() {
                view.update(cx, |view, cx| view.show(page, window, cx));
            }
        });
        if shown.is_ok() {
            return;
        }
    }
    let options = chrome::options("Settings", 1440., 900., (1024., 680.), cx);
    let opened = cx.open_window(options, move |window, cx| {
        theme::follow_system(window, cx);
        let page = page.unwrap_or(Page::Bridges);
        let view = cx.new(|cx| SettingsWindow::new(page, window, cx));
        window.focus(&view.focus_handle(cx), cx);
        if let Some(dialog) = dialog {
            // Once the Root, whose layer the dialog is drawn on, is there.
            let asking = view.clone();
            window.defer(cx, move |window, cx| {
                asking.update(cx, |view, cx| view.confirm(dialog, window, cx));
            });
        }
        if let Some(handle) = window.window_handle().downcast::<Root>() {
            cx.global_mut::<Windows>().settings = Some((handle, view.clone()));
        }
        cx.new(|cx| Root::new(view, window, cx))
    });
    report(opened, "Settings", false, cx);
}

/// Says why a window didn't open, and ends the app if it can't go on without it.
fn report(
    opened: Task<Result<WindowHandle<Root>>>,
    what: &'static str,
    needed: bool,
    cx: &mut App,
) {
    cx.spawn(async move |_| {
        if let Err(e) = opened.await {
            eprintln!("armageddon: couldn't open {what}: {e:#}");
            if needed {
                fail();
            }
        }
    })
    .detach();
}

/// Ends the app after GPUI has started and before it could open what it needs. A quit before
/// any window exists doesn't end the process on every platform (Linux keeps running), so the
/// process exits itself.
#[allow(
    clippy::exit,
    reason = "the one way to end the process on every platform here"
)]
pub fn fail() -> ! {
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args> {
        Args::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn arguments_parse() {
        assert_eq!(parse(&[]).unwrap(), Args::default());
        let args = parse(&["--fixture", "fixtures/app/inbox.json", "--settings"]).unwrap();
        assert_eq!(args.fixture, Some(PathBuf::from("fixtures/app/inbox.json")));
        assert_eq!(args.settings, Some(Page::Bridges));
        let args = parse(&["--settings", "bridge:splunk", "--fixture", "f.json"]).unwrap();
        assert_eq!(
            args.settings,
            Some(Page::Bridge("splunk".try_into().unwrap()))
        );
        assert_eq!(args.fixture, Some(PathBuf::from("f.json")));
        assert!(parse(&["--settings", "bridge:Not An Id"]).is_err());
        assert!(parse(&["--settings", "autonomy"]).is_err());
        assert!(parse(&["--fixture"]).is_err());
        assert!(parse(&["--frobnicate"]).is_err());
        let args = parse(&["--settings", "bridge:gitlab", "--dialog", "remove"]).unwrap();
        assert_eq!(args.dialog, Some(Confirming::Remove));
        let args = parse(&["--dialog", "regenerate"]).unwrap();
        assert_eq!(args.dialog, Some(Confirming::Regenerate));
        assert!(parse(&["--dialog"]).is_err());
        assert!(parse(&["--dialog", "delete"]).is_err());
    }
}
