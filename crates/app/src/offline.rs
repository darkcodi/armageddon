//! The offline pill (frame `offline`; DESIGN §Behaviour, Offline): while the daemon isn't
//! answering, one pill at the top of the content says so, says how old what the window shows
//! is, and offers the one thing to do. Everything else that acts is disabled meanwhile, through
//! [`crate::api::store::acting`].
//!
//! - Not running: "Armageddon isn't running · showing 10:58", and *Start*.
//! - Start didn't work: "Armageddon couldn't start · showing 10:58", and *Start* again.
//! - Updated (the app's binary changed, or the daemon speaks another API version): "Armageddon
//!   was updated", and *Restart* once restarting would run a new binary
//!   ([`crate::api::restart`]); before that, the words alone.

use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, div, px,
};
use gpui_component::{ActiveTheme as _, h_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::api::store::{Pill, Starting, Store};
use crate::clock::{Clock, when};
use crate::theme::States;
use crate::ui::{self, icon, text};

/// What the pill says and offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    pub says: &'static str,
    /// How old the window's state is: "· showing 10:58".
    pub showing: Option<String>,
    /// The one thing to press, if there is one.
    pub action: Option<Action>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start(ui::ButtonState),
    StartAgain,
    Restart,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Start(_) => "Start",
            Action::StartAgain => "Start again",
            Action::Restart => "Restart",
        }
    }
}

/// The pill's words, with `now` and the zone it is read in.
pub fn words(pill: Pill, now: Timestamp, tz: &TimeZone) -> Words {
    match pill {
        Pill::Updated { restart } => Words {
            says: "Armageddon was updated",
            showing: None,
            action: restart.then_some(Action::Restart),
        },
        Pill::Offline { known_at, start } => Words {
            says: match start {
                Starting::Failed => "Armageddon couldn't start",
                Starting::Idle | Starting::Starting => "Armageddon isn't running",
            },
            showing: known_at.map(|at| format!("· showing {}", when(at, now, tz))),
            action: Some(match start {
                Starting::Idle => Action::Start(ui::ButtonState::Ready),
                Starting::Starting => Action::Start(ui::ButtonState::Busy),
                Starting::Failed => Action::StartAgain,
            }),
        },
    }
}

/// The pill's width, when it shows: measured from its words as [`pill`] sets them, so what sits
/// beside it (Settings' title) can end before it.
pub fn pill_width(window: &gpui::Window, cx: &App) -> Option<f32> {
    let store = Store::global(cx)?;
    let pill = store.read(cx).pill()?;
    let words = words(pill, Clock::current(cx), &TimeZone::system());
    let measure = |s: &str, size: f32, weight: gpui::FontWeight| -> f32 {
        let mut font = gpui::font(crate::assets::SANS);
        font.weight = weight;
        let run = gpui::TextRun {
            len: s.len(),
            font,
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(s.to_owned().into(), px(size), &[run], None);
        // Laid out, a text takes its width rounded up to the pixel.
        f32::from(line.width()).ceil()
    };
    let regular = gpui::FontWeight::NORMAL;
    // 12 in, the 16 px icon, then each part 8 after the last.
    let mut width = 12. + 16. + 8. + measure(words.says, 13., regular);
    if let Some(showing) = &words.showing {
        width += 8. + measure(showing, 13., regular) + 4.;
    }
    match words.action {
        Some(action) => {
            let busy = matches!(action, Action::Start(ui::ButtonState::Busy));
            let label = measure(action.label(), 12., gpui::FontWeight::MEDIUM);
            // A small button: 8 a side, the spinner and its gap before the label while busy.
            width += 8. + 8. + label + 8. + if busy { 14. + 6. } else { 0. } + 4.;
        }
        None => width += 12.,
    }
    Some(width)
}

/// Which window a pill is drawn in: the main window says "showing …" only while it shows
/// something read ([`Store::main_pill`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum In {
    Main,
    Settings,
}

/// The pill, centred at the top of the content it is put in (which must be `relative`), when
/// the app's store has one to show.
pub fn pill(cx: &App, at: In) -> Option<AnyElement> {
    let store = Store::global(cx)?;
    let pill = match at {
        In::Main => store.read(cx).main_pill()?,
        In::Settings => store.read(cx).pill()?,
    };
    let words = words(pill, Clock::current(cx), &TimeZone::system());
    let theme = cx.theme();
    let surface = States::current(cx).surface.0;
    let button = words.action.map(|action| {
        let state = match action {
            Action::Start(state) => state,
            Action::StartAgain | Action::Restart => ui::ButtonState::Ready,
        };
        let label: SharedString = action.label().into();
        ui::button(
            "offline-action",
            label,
            ui::ButtonKind::Primary,
            ui::ButtonHeight::Small,
            state,
            cx,
        )
        .on_click(move |_, _, cx| match action {
            // The binary's path is GPUI's to run (set at start, `app::start`); what is open
            // comes back with it (`reopen`).
            Action::Restart => crate::app::restart(cx),
            Action::Start(_) | Action::StartAgain => {
                store.update(cx, |store, cx| store.start_daemon(cx));
            }
        })
    });
    // A button sits 4 from the end, as the mock's; words alone keep the 12 they start with.
    let end = if button.is_some() { 4. } else { 12. };
    let pill = h_flex()
        .id("offline-pill")
        .debug_selector(|| "offline-pill".into())
        .h(px(32.))
        .pl(px(12.))
        .pr(px(end))
        .gap(px(8.))
        .items_center()
        .rounded(px(10.))
        .bg(surface)
        .whitespace_nowrap()
        .child(icon("circle-pause", 16, theme.muted_foreground))
        .child(text(13., 400, theme.foreground, words.says))
        .children(
            words
                .showing
                .map(|s| text(13., 400, theme.muted_foreground, s).mr(px(4.))),
        )
        .children(button);
    Some(
        div()
            .absolute()
            .top(px(10.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(pill)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use gpui::{AppContext as _, TestAppContext, VisualTestContext, px, size};

    use super::*;
    use crate::api::store::{Config, StoreHandle};
    use crate::model::Snapshot;
    use crate::settings_window::{Page, SettingsWindow};
    use crate::shell::{SIDEBAR_WIDTH, Shell};

    /// An app whose store has no daemon to reach: offline, knowing nothing.
    fn offline_app(dir: &std::path::Path, cx: &mut TestAppContext) {
        offline_app_with(dir, None, cx);
    }

    /// The same, with a cache to show when `cache` is given.
    fn offline_app_with(dir: &std::path::Path, cache: Option<PathBuf>, cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            crate::keys::bind(cx);
            cx.set_global(Clock::Fixed(at("2026-12-15T11:23:00Z")));
            let config = Config {
                socket: Ok(dir.join("api.sock")),
                cache,
                backoff: vec![Duration::from_secs(3600)],
                start_patience: Duration::from_secs(10),
                starter: Arc::new(|| Err(std::io::Error::other("no daemon here"))),
                binary: None,
            };
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store));
        });
        cx.run_until_parked();
    }

    fn sized(cx: &mut VisualTestContext) {
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_pill_sits_centred_at_the_top_of_each_windows_content(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        offline_app(dir.path(), cx);
        let (_shell, main) = cx.add_window_view(|_, cx| Shell::new(Snapshot::default(), cx));
        sized(main);
        let pill = main.debug_bounds("offline-pill").expect("the pill");
        assert_eq!((pill.top(), pill.size.height), (px(10.), px(32.)));
        // Centred over the content, right of the sidebar.
        assert_eq!(
            pill.center().x,
            px(SIDEBAR_WIDTH + (1440. - SIDEBAR_WIDTH) / 2.)
        );

        let (_settings, settings) =
            cx.add_window_view(|window, cx| SettingsWindow::new(Page::Bridges, window, cx));
        sized(settings);
        let pill = settings.debug_bounds("offline-pill").expect("the pill");
        assert_eq!((pill.top(), pill.size.height), (px(10.), px(32.)));
        assert_eq!(
            pill.center().x,
            px(SIDEBAR_WIDTH + (1440. - SIDEBAR_WIDTH) / 2.)
        );
    }

    /// A long title ends with its ellipsis 16 before the pill, which is as wide as measured.
    #[gpui::test]
    fn a_long_title_ends_before_the_pill(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let mut bridge = crate::bridges::sample("Payments", crate::model::BridgeHealth::Ok);
        bridge.name =
            "Payments incident tracker for the checkout and billing teams in the EU".into();
        let data = crate::api::client::Data {
            bridges: vec![bridge.clone()],
            coverage: Vec::new(),
            ..Default::default()
        };
        let cache = dir.path().join("last-state.json");
        std::fs::write(
            &cache,
            crate::api::cache::encode(&data, at("2026-12-15T11:20:00Z")).unwrap(),
        )
        .unwrap();
        offline_app_with(dir.path(), Some(cache), cx);
        let page = Page::Bridge(bridge.id.clone());
        let (_settings, settings) =
            cx.add_window_view(move |window, cx| SettingsWindow::new(page, window, cx));
        sized(settings);
        let pill = settings.debug_bounds("offline-pill").expect("the pill");
        let title = settings.debug_bounds("settings-title").expect("the title");
        assert_eq!(
            title.right(),
            pill.left() - px(crate::settings_window::TITLE_GAP)
        );
        let measured = settings
            .update(|window, cx| pill_width(window, cx))
            .unwrap();
        assert!(
            (measured - f32::from(pill.size.width)).abs() < 0.5,
            "measured {measured}, drawn {:?}",
            pill.size.width
        );
        // In the narrowest window the column starts 52 in, and the title still stops short.
        settings.simulate_resize(size(px(1024.), px(680.)));
        settings.run_until_parked();
        let title = settings.debug_bounds("settings-title").unwrap();
        let pill = settings.debug_bounds("offline-pill").unwrap();
        assert_eq!(title.left(), px(SIDEBAR_WIDTH + 52.));
        assert_eq!(
            title.right(),
            pill.left() - px(crate::settings_window::TITLE_GAP)
        );
    }

    #[gpui::test]
    fn a_fixture_shows_no_pill(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            let store = cx.new(|_| {
                Store::fixture(Default::default(), "2026-12-15T11:24:00Z".parse().unwrap())
            });
            cx.set_global(StoreHandle(store));
        });
        let (_shell, main) = cx.add_window_view(|_, cx| Shell::new(Snapshot::default(), cx));
        sized(main);
        assert!(main.debug_bounds("offline-pill").is_none());
    }

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn it_says_the_time_today_and_the_day_before_today() {
        let tz = TimeZone::UTC;
        let now = at("2026-12-15T11:23:00Z");
        let offline = |known_at, start| Pill::Offline { known_at, start };
        assert_eq!(
            words(
                offline(Some(at("2026-12-15T10:58:00Z")), Starting::Idle),
                now,
                &tz
            ),
            Words {
                says: "Armageddon isn't running",
                showing: Some("· showing 10:58".into()),
                action: Some(Action::Start(ui::ButtonState::Ready)),
            }
        );
        assert_eq!(
            words(
                offline(Some(at("2026-12-14T10:58:00Z")), Starting::Idle),
                now,
                &tz
            )
            .showing,
            Some("· showing 14 Dec, 10:58".into())
        );
        // Nothing known: nothing to say it shows.
        assert_eq!(words(offline(None, Starting::Idle), now, &tz).showing, None);
        assert_eq!(
            words(
                offline(Some(at("2026-12-15T10:58:00Z")), Starting::Failed),
                now,
                &tz
            ),
            Words {
                says: "Armageddon couldn't start",
                showing: Some("· showing 10:58".into()),
                action: Some(Action::StartAgain),
            }
        );
        assert_eq!(
            words(offline(None, Starting::Starting), now, &tz).action,
            Some(Action::Start(ui::ButtonState::Busy))
        );
        assert_eq!(
            words(Pill::Updated { restart: false }, now, &tz),
            Words {
                says: "Armageddon was updated",
                showing: None,
                action: None,
            }
        );
        assert_eq!(
            words(Pill::Updated { restart: true }, now, &tz).action,
            Some(Action::Restart)
        );
    }

    #[test]
    fn the_day_is_the_zones() {
        // 23:30 in UTC on the 14th is the 15th two hours east: the same day there.
        let east = TimeZone::fixed(jiff::tz::offset(2));
        assert_eq!(
            when(
                at("2026-12-14T23:30:00Z"),
                at("2026-12-15T09:00:00Z"),
                &east
            ),
            "01:30"
        );
        assert_eq!(
            when(
                at("2026-12-14T23:30:00Z"),
                at("2026-12-15T09:00:00Z"),
                &TimeZone::UTC
            ),
            "14 Dec, 23:30"
        );
    }
}
