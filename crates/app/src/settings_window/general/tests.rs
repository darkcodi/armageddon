use super::*;
use crate::api::fake::FakeDaemon;
use crate::settings_window::{
    Page as SettingsPage, SettingsWindow,
    tests::{live, rooted, until},
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, wire::Response};
use gpui::{Entity, TestAppContext, VisualTestContext};

fn golden_dir() -> String {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/local_api/methods/status.json"
    );
    let golden: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    golden["response"]["result"]["data_dir"]
        .as_str()
        .unwrap()
        .to_owned()
}

struct Open {
    _dir: tempfile::TempDir,
    _daemon: Option<FakeDaemon>,
    view: Entity<SettingsWindow>,
}

impl Open {
    fn page(&self, cx: &mut VisualTestContext) -> Entity<Page> {
        self.view
            .read_with(cx, |v, _| v.general.clone())
            .expect("the page was made")
    }

    fn revealed(&self, cx: &mut VisualTestContext) -> Vec<PathBuf> {
        let page = self.page(cx);
        page.read_with(cx, |p, _| p.revealed.clone())
    }
}

/// General on a store; `serve` gives it a daemon, configured as the test needs.
async fn open(
    cx: &mut TestAppContext,
    serve: Option<fn(&FakeDaemon)>,
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let daemon = serve.map(|configure| {
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        configure(&daemon);
        daemon
    });
    let store = live(dir.path(), cx);
    if daemon.is_some() {
        until(&store, cx, |s| s.client().live()).await;
    }
    let (view, cx) = rooted(SettingsPage::General, cx);
    let open = Open {
        _dir: dir,
        _daemon: daemon,
        view,
    };
    let page = open.page(cx);
    for _ in 0..200 {
        cx.run_until_parked();
        if page.read_with(cx, |p, _| !p.reading) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    (open, cx)
}

/// A key pressed and released through the window, as a person presses it.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

#[test]
fn a_path_shows_home_as_a_tilde_and_hidden_characters_escaped() {
    let home = Some(Path::new("/home/zed"));
    let shown = |p: &str| shown(Path::new(p), home);
    assert_eq!(
        shown("/home/zed/.local/share/armageddon"),
        "~/.local/share/armageddon"
    );
    assert_eq!(shown("/home/zed"), "~");
    assert_eq!(
        shown("/home/zedd/data"),
        "/home/zedd/data",
        "only the whole folder"
    );
    assert_eq!(shown("/srv/armageddon"), "/srv/armageddon");
    assert_eq!(
        super::shown(Path::new("/home/zed/data"), None),
        "/home/zed/data"
    );
    assert_eq!(shown("/srv/a\u{202e}b"), "/srv/a\\u{202e}b");
}

#[gpui::test]
async fn version_and_the_data_folder_from_status(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, Some(|_| {})).await;
    let version = cx.debug_bounds("general-version").unwrap();
    let app_mark = cx.debug_bounds("general-app-mark").unwrap();
    assert_eq!(app_mark.size, gpui::size(px(20.), px(20.)));
    let data = cx.debug_bounds("general-data").unwrap();
    assert!(version.bottom() <= data.top());
    assert!(cx.debug_bounds("general-show").is_some());
    let page = open.page(cx);
    let held = page.read_with(cx, |p, _| p.data.clone());
    assert_eq!(held, Some(PathBuf::from(golden_dir())));
    assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    assert!(open.revealed(cx).is_empty());
}

#[gpui::test]
async fn show_reveals_that_folder_once_per_click(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, Some(|_| {})).await;
    let at = cx.debug_bounds("general-show").unwrap().center();
    cx.simulate_click(at, gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(open.revealed(cx), [PathBuf::from(golden_dir())]);
}

#[gpui::test]
async fn keys_reach_show_which_reveals_once_per_press(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, Some(|_| {})).await;
    let show = open.page(cx).read_with(cx, |p, _| p.show.clone());
    let mut tabs = 0;
    while !cx.update(|w, _| show.is_focused(w)) {
        assert!(tabs < 30, "Tab never reaches Show");
        cx.simulate_keystrokes("tab");
        tabs += 1;
    }
    assert!(open.revealed(cx).is_empty(), "focus alone reveals nothing");
    press(cx, "enter");
    assert_eq!(open.revealed(cx).len(), 1);
    press(cx, "space");
    assert_eq!(open.revealed(cx).len(), 2);
}

#[gpui::test]
async fn offline_there_is_only_the_version(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, None).await;
    assert!(cx.debug_bounds("general-version").is_some());
    assert!(cx.debug_bounds("general-data").is_none());
    assert!(cx.debug_bounds("general-show").is_none());
    let _ = open;
}

#[gpui::test]
async fn a_status_that_fails_leaves_the_data_folder_out(cx: &mut TestAppContext) {
    let (open, cx) = open(
        cx,
        Some(|f| {
            f.answer_with(
                "status",
                Response::error(0, ApiError::new(ApiErrorCode::Internal, "no")),
            )
        }),
    )
    .await;
    assert!(cx.debug_bounds("general-version").is_some());
    assert!(cx.debug_bounds("general-data").is_none());
    let reads = open._daemon.as_ref().unwrap().received();
    assert_eq!(reads.iter().filter(|r| r.method == "status").count(), 1);
}
