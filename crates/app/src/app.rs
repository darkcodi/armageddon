//! Starting the app: fonts, theme and keys, then the main window, and the Settings window when
//! asked for.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use gpui::{App, AppContext as _, Entity, Focusable as _, Global, Task, WindowHandle};
use gpui_component::Root;

use crate::api::cache;
use crate::api::store::{self, Store, StoreHandle};
use crate::clock::Clock;
use crate::keys::{OpenBridges, OpenSettings};
use crate::model::Snapshot;
use crate::settings_window::add_dialog::AddFrame;
use crate::settings_window::form_view::FormFrame;
use crate::settings_window::{Confirming, Page, SettingsWindow};
use crate::shell::Shell;
use crate::{assets, chrome, fixture, keys, reopen, theme};

/// What the command line asks for.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    /// `--fixture PATH`: draw this snapshot, at its "now", with no daemon.
    pub fixture: Option<PathBuf>,
    /// `--settings [PAGE]`: open the Settings window too, at `bridges` (the default) or the
    /// page [`Page::words`] names.
    pub settings: Option<Page>,
    /// `--dialog remove|regenerate`: over a bridge's page, ask that; `--add FRAME`: Add bridge
    /// at that frame, over Bridges; `--form FRAME`: the bridge's Settings in that state. For
    /// their pictures.
    pub dialog: Option<Asking>,
}

/// A dialog the command line opens over Settings, for its picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asking {
    Confirm(Confirming),
    Add(AddFrame),
    Form(FormFrame),
    /// The shown bridge's log, searching `query`, at its `n`th match.
    Log {
        query: String,
        n: usize,
    },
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
                        None => Page::Bridges,
                        Some(words) => Page::from_words(words).with_context(|| {
                            format!(
                                "--settings takes bridges, bridge:ID, autonomy, rules, attention, \
                                 agents, appearance or general, not {words:?}"
                            )
                        })?,
                    });
                }
                "--dialog" => {
                    parsed.dialog = Some(Asking::Confirm(match args.next().as_deref() {
                        Some("remove") => Confirming::Remove,
                        Some("regenerate") => Confirming::Regenerate,
                        other => bail!("--dialog takes remove or regenerate, not {other:?}"),
                    }));
                }
                "--add" => {
                    let words = args.next();
                    let frame = words.as_deref().and_then(AddFrame::from_words);
                    let frame = frame.with_context(|| {
                        format!("--add takes {}, not {words:?}", AddFrame::WORDS)
                    })?;
                    parsed.dialog = Some(Asking::Add(frame));
                    parsed.settings.get_or_insert(Page::Bridges);
                }
                "--form" => {
                    let words = args.next();
                    let frame = words.as_deref().and_then(FormFrame::from_words);
                    let frame = frame.with_context(|| {
                        format!("--form takes {}, not {words:?}", FormFrame::WORDS)
                    })?;
                    parsed.dialog = Some(Asking::Form(frame));
                }
                "--log" => {
                    let query = args.next().context("--log needs what to search for")?;
                    let n = args.next_if(|a| a.parse::<usize>().is_ok());
                    let n = n.and_then(|n| n.parse().ok()).unwrap_or(1);
                    parsed.dialog = Some(Asking::Log { query, n });
                }
                "--version" => {
                    println!("armageddon {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                other => {
                    bail!(
                        "unknown argument {other:?} (armageddon [--fixture PATH] [--settings [PAGE]] [--dialog remove|regenerate] [--add FRAME] [--form FRAME] [--log QUERY [N]])"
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
    dialog: Option<Asking>,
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

/// The app's windows and what they show, and where Restart notes them.
struct Windows {
    main: Option<WindowHandle<Root>>,
    settings: Option<(WindowHandle<Root>, Entity<SettingsWindow>)>,
    reopen: Option<PathBuf>,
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
    let fixture_run = launch.fixture.is_some();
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
    // A fixture's run has no cache, so nothing to reopen and nothing of the person's to delete.
    let reopen = if fixture_run {
        None
    } else {
        cache::host_file().map(|file| reopen::beside(&file))
    };
    let noted = reopen
        .as_deref()
        .and_then(|path| reopen::take(path, jiff::Timestamp::now()));
    let opening = reopen::opening(launch.settings, noted);
    cx.set_global(Windows {
        main: None,
        settings: None,
        reopen,
    });

    if opening.main {
        open_main(snapshot, cx);
    }
    if let Some(page) = opening.settings {
        open_settings_asking(Some(page), launch.dialog, cx);
    }
    cx.activate(true);
    Ok(())
}

fn open_main(snapshot: Snapshot, cx: &mut App) {
    let options = chrome::options("Armageddon", 1440., 900., (1024., 680.), cx);
    let opened = cx.open_window(options, move |window, cx| {
        theme::follow_system(window, cx);
        let shell = cx.new(|cx| Shell::new(snapshot, cx));
        window.focus(&shell.focus_handle(cx), cx);
        if let Some(handle) = window.window_handle().downcast::<Root>() {
            cx.global_mut::<Windows>().main = Some(handle);
        }
        cx.new(|cx| Root::new(shell, window, cx))
    });
    report(opened, "the main window", true, cx);
}

/// What is open now: the main window, and Settings at its page.
fn open_now(cx: &App) -> reopen::Reopen {
    let open: Vec<_> = cx.windows().iter().map(|w| w.window_id()).collect();
    let windows = cx.global::<Windows>();
    let is_open = |handle: &WindowHandle<Root>| open.contains(&handle.window_id());
    reopen::Reopen {
        main: windows.main.as_ref().is_some_and(is_open),
        settings: windows
            .settings
            .as_ref()
            .filter(|(handle, _)| is_open(handle))
            .map(|(_, view)| view.read(cx).page().clone()),
    }
}

/// Notes what is open for the next start (see [`reopen`]).
fn note_open(cx: &App) {
    let Some(path) = cx.try_global::<Windows>().and_then(|w| w.reopen.clone()) else {
        return;
    };
    if let Err(e) = reopen::write(&path, &open_now(cx), jiff::Timestamp::now()) {
        eprintln!("armageddon: couldn't note the open windows for the restart: {e}");
    }
}

/// Restarts the app, which comes back with the windows that are open now.
pub fn restart(cx: &mut App) {
    note_open(cx);
    cx.restart();
}

/// Brings the Settings window forward, opening it if it isn't open, at `page` if given.
pub fn open_settings(page: Option<Page>, cx: &mut App) {
    open_settings_asking(page, None, cx);
}

/// [`open_settings`], then, when it opens, asks `dialog` over its page.
fn open_settings_asking(page: Option<Page>, dialog: Option<Asking>, cx: &mut App) {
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
                asking.update(cx, |view, cx| match dialog {
                    Asking::Confirm(dialog) => view.confirm(dialog, window, cx),
                    Asking::Add(frame) => view.open_add_at(frame, window, cx),
                    Asking::Form(frame) => view.show_form_frame(frame, window, cx),
                    Asking::Log { query, n } => {
                        if let Page::Bridge(id) = view.page().clone()
                            && let Some(log) = view.open_log(id, window, cx)
                        {
                            log.update(cx, |log, cx| log.search_for(&query, n, window, cx));
                        }
                    }
                });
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
    use crate::bridges::add::Kind;

    /// Restart notes the windows open then, Settings at its page; one that was closed isn't.
    #[gpui::test]
    fn restart_notes_the_open_windows(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(reopen::FILE);
        let now: jiff::Timestamp = "2026-12-16T09:00:00Z".parse().unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::init(cx).unwrap();
            keys::bind(cx);
            cx.set_global(Clock::Fixed(now));
            let store = cx.new(|_| Store::fixture(Default::default(), now));
            cx.set_global(StoreHandle(store));
            cx.set_global(Windows {
                main: None,
                settings: None,
                reopen: Some(path.clone()),
            });
            open_main(Snapshot::default(), cx);
            open_settings(Some(Page::Autonomy), cx);
        });
        cx.run_until_parked();
        let noted = |cx: &mut gpui::TestAppContext| {
            cx.update(|cx| note_open(cx));
            reopen::take(&path, jiff::Timestamp::now())
        };
        assert_eq!(
            noted(cx),
            Some(reopen::Reopen {
                main: true,
                settings: Some(Page::Autonomy)
            })
        );
        // Main closed: Settings alone comes back.
        cx.update(|cx| {
            let main = cx.global::<Windows>().main.unwrap();
            main.update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(
            noted(cx),
            Some(reopen::Reopen {
                main: false,
                settings: Some(Page::Autonomy)
            })
        );
    }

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
        assert_eq!(
            parse(&["--settings", "autonomy"]).unwrap().settings,
            Some(Page::Autonomy)
        );
        assert!(parse(&["--settings", "nowhere"]).is_err());
        assert!(parse(&["--fixture"]).is_err());
        assert!(parse(&["--frobnicate"]).is_err());
        let args = parse(&["--settings", "bridge:gitlab", "--dialog", "remove"]).unwrap();
        assert_eq!(args.dialog, Some(Asking::Confirm(Confirming::Remove)));
        let args = parse(&["--dialog", "regenerate"]).unwrap();
        assert_eq!(args.dialog, Some(Asking::Confirm(Confirming::Regenerate)));
        assert!(parse(&["--dialog"]).is_err());
        assert!(parse(&["--dialog", "delete"]).is_err());
        let args = parse(&["--add", "3-waiting-url"]).unwrap();
        assert_eq!(args.dialog, Some(Asking::Add(AddFrame::Waiting(Kind::Url))));
        assert_eq!(args.settings, Some(Page::Bridges));
        assert!(parse(&["--add", "4"]).is_err());
        let args = parse(&["--settings", "bridge:slack", "--log", "429", "2"]).unwrap();
        let log = Asking::Log {
            query: "429".into(),
            n: 2,
        };
        assert_eq!(args.dialog, Some(log));
        let args = parse(&["--log", "rate", "--fixture", "x.json"]).unwrap();
        let log = Asking::Log {
            query: "rate".into(),
            n: 1,
        };
        assert_eq!(args.dialog, Some(log));
        assert!(parse(&["--log"]).is_err());
    }
}
