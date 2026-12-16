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
use crate::clock::Clock;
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

/// `at` as the pill says it: its time on `now`'s day, and its day too on another.
pub fn when(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let at = at.to_zoned_datetime(tz.clone());
    if at.date() == now.to_zoned_datetime(tz.clone()).date() {
        at.strftime("%H:%M").to_string()
    } else {
        at.strftime("%-d %b, %H:%M").to_string()
    }
}

/// The pill, centred at the top of the content it is put in (which must be `relative`), when
/// the app's store has one to show.
pub fn pill(cx: &App) -> Option<AnyElement> {
    let store = Store::global(cx)?;
    let pill = store.read(cx).pill()?;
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
            // The binary's path is GPUI's to run (set at start, `app::start`).
            Action::Restart => cx.restart(),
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
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            crate::keys::bind(cx);
            cx.set_global(Clock::Fixed(at("2026-12-15T11:23:00Z")));
            let config = Config {
                socket: Ok(dir.join("api.sock")),
                cache: None,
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

        let (_settings, settings) = cx.add_window_view(|window, cx| {
            SettingsWindow::new(Snapshot::default(), Page::Bridges, window, cx)
        });
        sized(settings);
        let pill = settings.debug_bounds("offline-pill").expect("the pill");
        assert_eq!((pill.top(), pill.size.height), (px(10.), px(32.)));
        assert_eq!(
            pill.center().x,
            px(SIDEBAR_WIDTH + (1440. - SIDEBAR_WIDTH) / 2.)
        );
    }

    #[gpui::test]
    fn a_fixture_shows_no_pill(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            let store = cx.new(|_| Store::fixture());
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
