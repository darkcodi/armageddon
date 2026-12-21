//! Starting the app: fonts, theme and keys, then the main window, and the Settings window when
//! asked for.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use gpui::{App, AppContext as _, Entity, Focusable as _, Global, Task, Window, WindowHandle};
use gpui_component::Root;

use armageddon_proto::BridgeId;

use crate::api::cache;
use crate::api::store::{self, Store, StoreHandle};
use crate::clock::Clock;
use crate::keys::{
    About, CloseWindow, Hide, HideOthers, Minimize, OpenBridges, OpenSettings, Quit, ShowAll,
};
use crate::model::Snapshot;
use crate::settings_window::add_dialog::AddFrame;
use crate::settings_window::form_view::FormFrame;
use crate::settings_window::{Confirming, Page, SettingsWindow};
use crate::shell::Shell;
use crate::{assets, chrome, fixture, keys, menus, motion, reopen, sidebars, theme};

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
    /// `--card N`: the fixture's Nth proposal as the Inbox's card, for its picture; with
    /// `--details`, `--edit`, `--raw` (⋯ › Show raw) or `--unfold` (a long message whole).
    pub card: Option<CardArgs>,
}

/// How `--card` shows its card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardArgs {
    /// 1 for the fixture's first proposal.
    pub n: usize,
    pub details: bool,
    pub edit: bool,
    pub raw: bool,
    pub unfold: bool,
}

/// A dialog the command line opens over Settings, for its picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asking {
    AddBridge,
    Confirm(Confirming),
    Add(AddFrame),
    /// Real Add from first run on this connection.
    FirstBridge(u64),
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
                "--card" => {
                    let n = args.next().and_then(|n| n.parse::<usize>().ok());
                    let n = n
                        .filter(|n| *n >= 1)
                        .context("--card takes a proposal's number, 1 for the first")?;
                    parsed.card.get_or_insert_with(CardArgs::default).n = n;
                }
                flag @ ("--details" | "--edit" | "--raw" | "--unfold") => {
                    let card = parsed
                        .card
                        .as_mut()
                        .with_context(|| format!("{flag} goes after --card N"))?;
                    match flag {
                        "--details" => card.details = true,
                        "--edit" => card.edit = true,
                        "--raw" => card.raw = true,
                        _ => card.unfold = true,
                    }
                }
                "--version" => {
                    println!("armageddon {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                other => {
                    bail!(
                        "unknown argument {other:?} (armageddon [--fixture PATH] [--settings [PAGE]] [--dialog remove|regenerate] [--add FRAME] [--form FRAME] [--log QUERY [N]] [--card N [--details] [--edit] [--raw] [--unfold]])"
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
    card: Option<CardArgs>,
}

impl Launch {
    pub fn new(args: Args) -> Result<Self, fixture::FixtureError> {
        Ok(Self {
            fixture: args.fixture.as_deref().map(fixture::load).transpose()?,
            settings: args.settings,
            dialog: args.dialog,
            card: args.card,
        })
    }
}

/// The app's windows and what they show, and where Restart notes them.
struct Windows {
    main: Option<WindowHandle<Root>>,
    settings: Option<(WindowHandle<Root>, Entity<SettingsWindow>)>,
    reopen: Option<PathBuf>,
    /// What the main window shows first, again when it's made again (macOS's Dock): a
    /// fixture's snapshot, else nothing until the store has the daemon's.
    first: Snapshot,
    /// `--card`'s proposal, its bridges and how to show it.
    card: Option<ShownCard>,
}

#[derive(Clone)]
#[allow(dead_code)]
struct ShownCard {
    proposal: armageddon_proto::local_api::proposals::Proposal,
    bridges: Vec<armageddon_proto::local_api::Bridge>,
    args: CardArgs,
}

impl Global for Windows {}

/// Everything before the first window: fonts, theme, keys, menus, clock.
pub fn init(clock: Clock, cx: &mut App) -> Result<()> {
    gpui_component::init(cx);
    armageddon_desktop::set_app_icon(assets::APP_ICON_PNG);
    assets::load_fonts(cx)?;
    theme::init(cx)?;
    actions(cx);
    cx.set_global(clock);
    Ok(())
}

/// The keys, the menus and what they do.
fn actions(cx: &mut App) {
    keys::bind(cx);
    cx.set_menus(menus::menus());
    cx.on_action(|_: &OpenSettings, cx| open_settings(None, cx));
    cx.on_action(|_: &OpenBridges, cx| open_settings(Some(Page::Bridges), cx));
    // A quit notes nothing: the next start opens as a first one does (reopen is Restart's).
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &About, _| armageddon_desktop::about());
    // App-wide, not on a view: a dialog's fields are in gpui-component's Root, outside it.
    cx.on_action(|_: &CloseWindow, cx| to_active_window(cx, |w| w.remove_window()));
    crate::settings_window::actions(cx);
    cx.on_action(|_: &Minimize, cx| to_active_window(cx, |w| w.minimize_window()));
}

/// Does `what` to the active window (the one keys go to), once the action that asks for it is
/// through: it's dispatched from inside that window.
fn to_active_window(cx: &mut App, what: fn(&mut Window)) {
    let Some(active) = cx.active_window() else {
        return;
    };
    cx.defer(move |cx| {
        active.update(cx, |_, window, _| what(window)).ok();
    });
}

/// Also used by the Agents example with a private socket.
pub fn install_live(cx: &mut App) {
    crate::agents::live::install(cx);
    install_terminal_quit(cx);
}

pub(crate) fn install_terminal_quit(cx: &mut App) {
    // GPUI times out quit futures. Reap synchronously before the socket
    // goes away. This hook is process-wide, unlike a window's close.
    cx.on_app_quit(|_| {
        armageddon_term::end_all();
        async {}
    })
    .detach();
}

pub fn start(launch: Launch, cx: &mut App) -> Result<()> {
    let fixture_run = launch.fixture.is_some();
    let card = match (&launch.card, &launch.fixture) {
        (Some(args), Some(f)) => Some(ShownCard {
            proposal: f.api.proposals.get(args.n - 1).cloned().with_context(|| {
                format!(
                    "--card {}: the fixture has {} proposals",
                    args.n,
                    f.api.proposals.len()
                )
            })?,
            bridges: f.api.bridges.clone(),
            args: args.clone(),
        }),
        (Some(_), None) => bail!("--card needs --fixture"),
        _ => None,
    };
    let (snapshot, clock, api) = match launch.fixture {
        Some(f) => (f.snapshot, Clock::Fixed(f.now), Some((f.api, f.now))),
        // What the daemon says comes through the store.
        None => (Snapshot::default(), Clock::System, None),
    };
    init(clock, cx)?;
    sidebars::Sidebars::init_with(
        if fixture_run || cfg!(test) {
            None
        } else {
            sidebars::host_file()
        },
        cx,
    );
    motion::follow(cx);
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
        cx.new(|cx| Store::with_service(config, crate::api::start::host_service(), cx))
    };
    cx.set_global(StoreHandle(store));
    if !fixture_run {
        install_live(cx);
    }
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
        first: snapshot.clone(),
        card,
    });

    if !fixture_run {
        crate::first_run::install(cx);
        crate::notifications::install(cx);
    }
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
    notice_new_main(snapshot, |_, _, _| true, cx);
}

fn notice_new_main(
    snapshot: Snapshot,
    select: impl FnOnce(&Entity<Shell>, &mut Window, &mut App) -> bool + 'static,
    cx: &mut App,
) {
    let options = chrome::options("Armageddon", 1440., 900., (1024., 680.), cx);
    let opened = cx.open_window(options, move |window, cx| {
        theme::follow_system(window, cx);
        let shell = main_shell(snapshot, window, cx);
        if !select(&shell, window, cx) {
            window.remove_window();
        } else if let Some(handle) = window.window_handle().downcast::<Root>() {
            cx.global_mut::<Windows>().main = Some(handle);
        }
        cx.new(|cx| Root::new(shell, window, cx))
    });
    report(opened, "the main window", true, cx);
}

/// The main window's shell, its first focus given (the Inbox's list, so J and K work at once),
/// and `--card N`'s card shown.
pub(crate) fn main_shell(snapshot: Snapshot, window: &mut Window, cx: &mut App) -> Entity<Shell> {
    let shell = cx.new(|cx| Shell::new(snapshot, cx));
    window.focus(&shell.read(cx).first_focus(cx), cx);
    shell.update(cx, |shell, cx| shell.watch_focus(window, cx));
    if let Some(_shown) = cx.try_global::<Windows>().and_then(|w| w.card.clone()) {
        // Standalone --card preview is replaced by the Workstream Split View in Wave 3 Part 2.
    }
    shell
}

/// macOS's Dock: the main window brought forward, made again if it was closed (the store holds
/// all it shows). macOS keeps running with no window (GPUI's QuitMode::Default); Linux quits with
/// its last, and never calls this. Before [`start`] has made the windows, nothing.
pub fn reopen_main(cx: &mut App) {
    let Some(windows) = cx.try_global::<Windows>() else {
        return;
    };
    let first = windows.first.clone();
    let main = windows.main;
    if open_now(cx).main {
        if let Some(main) = main {
            main.update(cx, |_, window, _| window.activate_window())
                .ok();
        }
        return;
    }
    open_main(first, cx);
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

/// Settings at `bridge`'s page: its setup suggestion accepted. Only with the app's windows
/// there to open it among.
pub fn open_bridge_settings(bridge: BridgeId, cx: &mut App) {
    if cx.has_global::<Windows>() {
        open_settings(Some(Page::Bridge(bridge)), cx);
    }
}

/// The main window at the Inbox, opening it if it isn't open: Settings' link to where suggested
/// rules arrive.
pub(crate) fn open_inbox(cx: &mut App) {
    if crate::first_run::active(cx) {
        return;
    }
    use gpui_component::WindowExt as _;
    let Some(windows) = cx.try_global::<Windows>() else {
        return;
    };
    if !open_now(cx).main {
        notice_new_main(
            windows.first.clone(),
            |shell, w, cx| shell.update(cx, |s, cx| s.open_inbox(w, cx)),
            cx,
        );
        return;
    }
    let Some(handle) = cx.global::<Windows>().main else {
        return;
    };
    gpui::AnyWindowHandle::from(handle)
        .update(cx, |_, window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            let Some(root) = window.root::<Root>().flatten() else {
                return;
            };
            let Ok(view) = root.read(cx).view().clone().downcast::<Shell>() else {
                return;
            };
            if view.update(cx, |s, cx| s.open_inbox(window, cx)) {
                window.activate_window();
            }
        })
        .ok();
}

/// During a change of focus an old window can still be active on
/// the platform. Only one of the two registered handles can own a toast.
pub(crate) fn notice_window(cx: &App) -> Option<gpui::AnyWindowHandle> {
    let active = cx.active_window()?;
    let Some(windows) = cx.try_global::<Windows>() else {
        // Standalone fixture windows have no application window registry.
        return Some(active);
    };
    let id = active.window_id();
    (windows.main.is_some_and(|h| h.window_id() == id)
        || windows
            .settings
            .as_ref()
            .is_some_and(|(h, _)| h.window_id() == id))
    .then_some(active)
}

/// A notice or briefing can reveal a bridge without abandoning another
/// Settings page. None means a conflict now. For a new window the caller
/// can wait for the destination to be checked again and actually opened.
pub(crate) fn guarded_bridge_settings(
    id: BridgeId,
    still_current: impl FnOnce(&App) -> bool + 'static,
    cx: &mut App,
) -> Option<Task<bool>> {
    use gpui_component::WindowExt as _;
    let windows = cx.try_global::<Windows>()?;
    let target = Page::Bridge(id);
    if let Some(page) = open_now(cx).settings {
        if page != Page::Bridges && page != target {
            return None;
        }
        let (handle, view) = windows.settings.clone()?;
        return handle
            .update(cx, |_, window, cx| {
                if window.has_active_dialog(cx) {
                    return None;
                }
                if page != target {
                    view.update(cx, |view, cx| view.show(target, window, cx));
                }
                window.activate_window();
                Some(Task::ready(true))
            })
            .ok()
            .flatten();
    }
    let opened = notice_new_settings(
        Some(target),
        None,
        move |cx| open_now(cx).settings.is_none() && still_current(cx),
        cx,
    );
    Some(cx.spawn(async move |cx| match opened.await {
        Ok(handle) => cx.update(|cx| {
            cx.global::<Windows>()
                .settings
                .as_ref()
                .is_some_and(|(current, _)| current.window_id() == handle.window_id())
        }),
        Err(e) => {
            eprintln!("armageddon: couldn't open Settings: {e:#}");
            false
        }
    }))
}

/// Only View can raise a window. Check its own dialog as well as the
/// source window's, including when Settings is in front of the Inbox.
pub(crate) fn notice_open(
    destination: crate::notifications::Destination,
    still_current: impl FnOnce(&App) -> bool + 'static,
    cx: &mut App,
) -> bool {
    if crate::first_run::active(cx) {
        return false;
    }
    use crate::notifications::Destination;
    use gpui_component::WindowExt as _;
    if let Destination::Bridge(id) = destination {
        return guarded_bridge_settings(id, still_current, cx)
            .map(Task::detach)
            .is_some();
    }
    let Some(windows) = cx.try_global::<Windows>() else {
        return false;
    };
    let open = open_now(cx);
    if !open.main {
        notice_new_main(
            windows.first.clone(),
            move |shell, w, cx| {
                still_current(cx) && shell.update(cx, |s, cx| s.notice_open(destination, w, cx))
            },
            cx,
        );
        return true;
    }
    let Some(handle) = cx.global::<Windows>().main else {
        return false;
    };
    gpui::AnyWindowHandle::from(handle)
        .update(cx, |_, window, cx| {
            if window.has_active_dialog(cx) {
                return false;
            }
            let Some(root) = window.root::<Root>().flatten() else {
                return false;
            };
            let Ok(view) = root.read(cx).view().clone().downcast::<Shell>() else {
                return false;
            };
            if !view.update(cx, |s, cx| s.notice_open(destination, window, cx)) {
                return false;
            }
            window.activate_window();
            true
        })
        .unwrap_or(false)
}

/// Empty window registry for tests and the private briefing fixture.
#[doc(hidden)]
pub fn windows_for_tests(cx: &mut App) {
    cx.set_global(Windows {
        main: None,
        settings: None,
        reopen: None,
        first: Snapshot::default(),
        card: None,
    });
}

/// The page Settings shows, once it is open.
#[cfg(test)]
pub(crate) fn settings_page(cx: &App) -> Option<Page> {
    let (_, view) = cx.global::<Windows>().settings.as_ref()?;
    Some(view.read(cx).page().clone())
}

/// Enter the real first step without leaving an open Settings form.
pub(crate) fn add_bridge(cx: &mut App) -> bool {
    use armageddon_proto::local_api::Capability;
    use gpui_component::WindowExt as _;
    if !cx.has_global::<Windows>() {
        return false;
    }
    let Some(store) = Store::global(cx).filter(|s| s.read(cx).can(Capability::Decide)) else {
        return false;
    };
    let Some(connection) = store.read(cx).client().connection() else {
        return false;
    };
    if open_now(cx).settings.is_none() {
        let opened = notice_new_settings(
            Some(Page::Bridges),
            Some(Asking::AddBridge),
            move |cx| {
                open_now(cx).settings.is_none()
                    && Store::global(cx).as_ref() == Some(&store)
                    && store.read(cx).client().connection() == Some(connection)
                    && store.read(cx).can(Capability::Decide)
            },
            cx,
        );
        report(opened, "Settings", false, cx);
        return true;
    }
    let Some((handle, view)) = cx.global::<Windows>().settings.clone() else {
        return false;
    };
    handle
        .update(cx, |_, w, cx| {
            if w.has_active_dialog(cx) || view.read(cx).page() != &Page::Bridges {
                return false;
            }
            w.activate_window();
            view.update(cx, |v, cx| v.open_add(w, cx));
            true
        })
        .unwrap_or(false)
}

/// First run can open a built-in page or Add. An existing form or dialog keeps its input.
pub(crate) fn first_bridge(
    connection: u64,
    builtin: Option<armageddon_proto::local_api::BuiltinBridge>,
    cx: &mut App,
) -> bool {
    use gpui_component::WindowExt as _;
    let Some(windows) = cx.try_global::<Windows>() else {
        return false;
    };
    if let Some((handle, view)) = windows.settings.clone()
        && let Ok(added) = handle.update(cx, |_, window, cx| {
            window.activate_window();
            if !matches!(view.read(cx).page(), Page::Bridges | Page::NativeBridge(_))
                || window.has_active_dialog(cx)
            {
                return false;
            }
            view.update(cx, |v, cx| {
                if let Some(kind) = builtin {
                    v.show(Page::NativeBridge(kind), window, cx);
                } else {
                    v.show(Page::Bridges, window, cx);
                    v.open_add(window, cx);
                }
            });
            true
        })
    {
        return added;
    }
    let opened = notice_new_settings(
        Some(builtin.map_or(Page::Bridges, Page::NativeBridge)),
        builtin.is_none().then_some(Asking::FirstBridge(connection)),
        move |cx| open_now(cx).settings.is_none() && crate::first_run::can_add(connection, cx),
        cx,
    );
    report(opened, "Settings", false, cx);
    true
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
    let opened = notice_new_settings(page, dialog, |_| true, cx);
    report(opened, "Settings", false, cx);
}

fn notice_new_settings(
    page: Option<Page>,
    dialog: Option<Asking>,
    still_current: impl FnOnce(&App) -> bool + 'static,
    cx: &mut App,
) -> Task<Result<WindowHandle<Root>>> {
    let options = chrome::options("Settings", 1440., 900., (1024., 680.), cx);
    cx.open_window(options, move |window, cx| {
        theme::follow_system(window, cx);
        let current = still_current(cx);
        let page = page.filter(|_| current).unwrap_or(Page::Bridges);
        let view = cx.new(|cx| SettingsWindow::new(page, window, cx));
        window.focus(&view.focus_handle(cx), cx);
        if current && let Some(dialog) = dialog {
            // Once the Root, whose layer the dialog is drawn on, is there.
            let asking = view.clone();
            window.defer(cx, move |window, cx| {
                asking.update(cx, |view, cx| match dialog {
                    Asking::AddBridge => {
                        view.open_add(window, cx);
                    }
                    Asking::Confirm(dialog) => view.confirm(dialog, window, cx),
                    Asking::Add(frame) => view.open_add_at(frame, window, cx),
                    Asking::FirstBridge(connection) => {
                        if crate::first_run::can_add(connection, cx) {
                            view.open_add(window, cx);
                        }
                    }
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
        if !current {
            window.remove_window();
        } else if let Some(handle) = window.window_handle().downcast::<Root>() {
            cx.global_mut::<Windows>().settings = Some((handle, view.clone()));
        }
        cx.new(|cx| Root::new(view, window, cx))
    })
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
    use gpui::AnyWindowHandle;

    /// The app as `start` makes it, with a fixture's store: the main window, and Settings with
    /// the add dialog open and its first field focused.
    fn both_windows(cx: &mut gpui::TestAppContext) -> (AnyWindowHandle, AnyWindowHandle) {
        let now: jiff::Timestamp = "2026-12-16T09:00:00Z".parse().unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::init(cx).unwrap();
            actions(cx);
            cx.set_global(Clock::Fixed(now));
            let store = cx.new(|_| Store::fixture(Default::default(), now));
            cx.set_global(StoreHandle(store));
            cx.set_global(Windows {
                main: None,
                settings: None,
                reopen: None,
                first: Snapshot::default(),
                card: None,
            });
            open_main(Snapshot::default(), cx);
            open_settings_asking(
                Some(Page::Bridges),
                Some(Asking::Add(AddFrame::Form(Kind::Command))),
                cx,
            );
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let windows = cx.global::<Windows>();
            let main = windows.main.unwrap().into();
            let settings = windows.settings.as_ref().unwrap().0.into();
            (main, settings)
        })
    }

    /// `key` with ⌘ on macOS, Ctrl elsewhere.
    fn secondary(key: &str) -> String {
        let held = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        format!("{held}-{key}")
    }

    fn open(cx: &mut gpui::TestAppContext) -> Vec<AnyWindowHandle> {
        cx.update(|cx| cx.windows())
    }

    /// Ctrl+W (⌘W) closes the window it's pressed in, from a text field too: Settings goes and
    /// the main window stays; then the main window goes.
    #[gpui::test]
    fn close_window_closes_the_focused_window_alone(cx: &mut gpui::TestAppContext) {
        let (main, settings) = both_windows(cx);
        // The add dialog's name field has the focus: something inside Settings, not its root.
        let in_field = cx
            .update_window(settings, |_, window, cx| {
                let view = cx.global::<Windows>().settings.as_ref().unwrap().1.clone();
                let root = view.read(cx).focus_handle(cx);
                window.focused(cx).is_some_and(|f| f != root)
            })
            .unwrap();
        assert!(in_field);
        // Keys go to the active window, as the platform gives them.
        cx.update_window(settings, |_, window, _| window.activate_window())
            .unwrap();
        cx.simulate_keystrokes(settings, &secondary("w"));
        cx.run_until_parked();
        assert_eq!(open(cx), [main]);

        cx.update_window(main, |_, window, _| window.activate_window())
            .unwrap();
        cx.simulate_keystrokes(main, &secondary("w"));
        cx.run_until_parked();
        assert_eq!(open(cx), []);
    }

    /// Escape in Settings, with its add dialog open, closes no window.
    #[gpui::test]
    fn escape_in_settings_closes_no_window(cx: &mut gpui::TestAppContext) {
        let (main, settings) = both_windows(cx);
        cx.update_window(settings, |_, window, _| window.activate_window())
            .unwrap();
        cx.simulate_keystrokes(settings, "escape");
        cx.run_until_parked();
        cx.simulate_keystrokes(settings, "escape");
        cx.run_until_parked();
        assert_eq!(open(cx), [main, settings]);
    }

    /// Ctrl+Q (⌘Q) is the app's Quit, from the main window and from a text field in Settings.
    /// (GPUI's test platform ends nothing on quit: that the app ends is checked live.)
    #[gpui::test]
    fn quit_is_pressed_anywhere(cx: &mut gpui::TestAppContext) {
        let (main, settings) = both_windows(cx);
        let quits = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = quits.clone();
        cx.update(|cx| {
            cx.on_action(move |_: &Quit, _| seen.set(seen.get() + 1));
        });
        cx.simulate_keystrokes(settings, &secondary("q"));
        cx.simulate_keystrokes(main, &secondary("q"));
        cx.run_until_parked();
        assert_eq!(quits.get(), 2);
    }

    /// macOS's menus: each item's name and the action it dispatches.
    #[gpui::test]
    fn the_menus_hold_the_apps_actions(cx: &mut gpui::TestAppContext) {
        cx.update(actions);
        let menus = cx.update(|cx| cx.get_menus()).unwrap();
        let shown: Vec<(String, Vec<String>)> = menus
            .iter()
            .map(|menu| {
                let items = menu
                    .items
                    .iter()
                    .map(|item| match item {
                        gpui::OwnedMenuItem::Separator => "-".to_owned(),
                        gpui::OwnedMenuItem::Action { name, action, .. } => {
                            format!("{name}: {}", action.name())
                        }
                        _ => "?".to_owned(),
                    })
                    .collect();
                (menu.name.to_string(), items)
            })
            .collect();
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            shown,
            [
                (
                    "Armageddon".to_owned(),
                    s(&[
                        "About Armageddon: armageddon::About",
                        "-",
                        "Settings…: armageddon::OpenSettings",
                        "-",
                        "Hide Armageddon: armageddon::Hide",
                        "Hide Others: armageddon::HideOthers",
                        "Show All: armageddon::ShowAll",
                        "-",
                        "Quit Armageddon: armageddon::Quit",
                    ])
                ),
                (
                    "Edit".to_owned(),
                    s(&[
                        "Undo: input::Undo",
                        "Redo: input::Redo",
                        "-",
                        "Cut: input::Cut",
                        "Copy: input::Copy",
                        "Paste: input::Paste",
                        "Select All: input::SelectAll",
                    ])
                ),
                (
                    "Window".to_owned(),
                    s(&[
                        "Minimize: armageddon::Minimize",
                        "Close Window: armageddon::CloseWindow",
                    ])
                ),
            ]
        );
    }

    /// The Dock's reopen makes the main window again when it was closed, and only then.
    #[gpui::test]
    fn reopen_makes_the_main_window_once(cx: &mut gpui::TestAppContext) {
        let (main, settings) = both_windows(cx);
        cx.update(reopen_main);
        cx.run_until_parked();
        assert_eq!(open(cx), [main, settings]);

        cx.update_window(main, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        cx.update(reopen_main);
        cx.run_until_parked();
        let now = open(cx);
        assert_eq!(now.len(), 2);
        assert!(now.contains(&settings) && !now.contains(&main));
        cx.update(reopen_main);
        cx.run_until_parked();
        assert_eq!(open(cx).len(), 2);
    }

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
                first: Snapshot::default(),
                card: None,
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
