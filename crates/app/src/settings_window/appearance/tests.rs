use super::*;
use crate::settings_window::{Page as SettingsPage, tests::rooted};
use gpui::{TestAppContext, VisualTestContext};
use gpui_component::{Theme, ThemeMode};
use std::{cell::Cell, rc::Rc};

/// Another open window, counting its frames.
struct Other(Rc<Cell<usize>>);

impl Render for Other {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.set(self.0.get() + 1);
        gpui::div()
    }
}

struct Open {
    view: gpui::Entity<crate::settings_window::SettingsWindow>,
    frames: Rc<Cell<usize>>,
    _dir: tempfile::TempDir,
    file: std::path::PathBuf,
}

fn open(cx: &mut TestAppContext) -> (Open, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config").join(crate::appearance::FILE);
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        crate::keys::bind(cx);
        cx.global_mut::<Chosen>().file = Some(file.clone());
    });
    let frames = Rc::new(Cell::new(0));
    let counted = frames.clone();
    cx.add_window(move |_, _| Other(counted));
    let (view, cx) = rooted(SettingsPage::Appearance, cx);
    (
        Open {
            view,
            frames,
            _dir: dir,
            file,
        },
        cx,
    )
}

fn mode(cx: &mut VisualTestContext) -> ThemeMode {
    cx.update(|_, cx| Theme::global(cx).mode)
}

fn chosen(cx: &mut VisualTestContext) -> (Appearance, bool) {
    cx.update(|_, cx| super::chosen(cx))
}

/// Settles the write off the UI thread.
fn settle(cx: &mut VisualTestContext) {
    for _ in 0..200 {
        cx.run_until_parked();
        if !cx.update(|_, cx| cx.global::<Chosen>().writing_now()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the write never ended");
}

/// Clicks the control's `n`th of three choices.
fn choose(n: usize, cx: &mut VisualTestContext) {
    let b = cx.debug_bounds("appearance-theme").unwrap();
    let at = [0.2, 0.56, 0.86][n];
    let x = b.left() + b.size.width * at;
    cx.simulate_click(gpui::point(x, b.center().y), gpui::Modifiers::default());
    settle(cx);
}

#[gpui::test]
fn the_frames_row_at_system(cx: &mut TestAppContext) {
    let (_open, cx) = open(cx);
    assert!(cx.debug_bounds("appearance-page").is_some());
    let control = cx.debug_bounds("appearance-theme").unwrap();
    assert!(control.size.height >= gpui::px(130.));
    let light = cx.debug_bounds("theme-1").unwrap();
    let dark = cx.debug_bounds("theme-2").unwrap();
    assert!(light.right() < dark.left());
    assert_eq!(chosen(cx), (Appearance::System, true));
    assert!(cx.debug_bounds("appearance-not-kept").is_none());
}

#[gpui::test]
fn each_choice_rethemes_every_window_and_is_kept(cx: &mut TestAppContext) {
    let (open, cx) = open(cx);
    // The test platform's system is light.
    assert_eq!(mode(cx), ThemeMode::Light);
    for (n, want, drawn) in [
        (2, Appearance::Dark, ThemeMode::Dark),
        (1, Appearance::Light, ThemeMode::Light),
        (2, Appearance::Dark, ThemeMode::Dark),
        (0, Appearance::System, ThemeMode::Light),
    ] {
        let before = open.frames.get();
        choose(n, cx);
        assert_eq!(chosen(cx), (want, true), "{want:?}");
        assert_eq!(mode(cx), drawn, "{want:?}");
        assert!(open.frames.get() > before, "the other window drew again");
        assert_eq!(crate::appearance::read(&open.file), want);
        // macOS's own window parts take the choice too; System lets them follow the system.
        let native = cx.update(|_, cx| cx.global::<Chosen>().native);
        let expected = match want {
            Appearance::System => None,
            Appearance::Light => Some(gpui::WindowAppearance::Light),
            Appearance::Dark => Some(gpui::WindowAppearance::Dark),
        };
        assert_eq!(native, expected, "{want:?}");
    }
}

#[gpui::test]
fn a_choice_that_cant_be_kept_says_so_until_one_is(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let (open, cx) = open(cx);
    let folder = open.file.parent().unwrap().to_owned();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    choose(2, cx);
    assert_eq!(chosen(cx), (Appearance::Dark, false));
    assert_eq!(mode(cx), ThemeMode::Dark, "it applies all the same");
    assert!(cx.debug_bounds("appearance-not-kept").is_some());
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    choose(1, cx);
    assert_eq!(chosen(cx), (Appearance::Light, true));
    assert!(cx.debug_bounds("appearance-not-kept").is_none());
    assert_eq!(crate::appearance::read(&open.file), Appearance::Light);
}

#[gpui::test]
fn system_follows_the_system_and_a_choice_doesnt(cx: &mut TestAppContext) {
    let (_open, cx) = open(cx);
    cx.update(|w, cx| crate::theme::system_changed(ThemeMode::Dark, Some(w), cx));
    assert_eq!(mode(cx), ThemeMode::Dark);
    cx.update(|w, cx| crate::theme::system_changed(ThemeMode::Light, Some(w), cx));
    assert_eq!(mode(cx), ThemeMode::Light);
    choose(2, cx);
    cx.update(|w, cx| crate::theme::system_changed(ThemeMode::Light, Some(w), cx));
    assert_eq!(mode(cx), ThemeMode::Dark, "Dark holds");
    choose(1, cx);
    cx.update(|w, cx| crate::theme::system_changed(ThemeMode::Dark, Some(w), cx));
    assert_eq!(mode(cx), ThemeMode::Light, "Light holds");
}

#[gpui::test]
fn the_debug_pin_wins_over_a_choice(cx: &mut TestAppContext) {
    let (open, cx) = open(cx);
    cx.update(|_, cx| cx.global_mut::<Chosen>().pin(Some(ThemeMode::Light)));
    choose(2, cx);
    assert_eq!(chosen(cx), (Appearance::Dark, true));
    assert_eq!(mode(cx), ThemeMode::Light, "pinned");
    assert_eq!(crate::appearance::read(&open.file), Appearance::Dark);
    cx.update(|w, cx| crate::theme::system_changed(ThemeMode::Dark, Some(w), cx));
    assert_eq!(mode(cx), ThemeMode::Light, "pinned");
}

#[gpui::test]
fn keys_choose_once_per_press(cx: &mut TestAppContext) {
    let (open, cx) = open(cx);
    let control = open.view.read_with(cx, |v, cx| {
        v.appearance.as_ref().unwrap().read(cx).focus.clone()
    });
    // Tab reaches the control, as it reaches each control of the window.
    let mut tabs = 0;
    while !cx.update(|w, _| control.is_focused(w)) {
        assert!(tabs < 30, "Tab never reaches it");
        cx.simulate_keystrokes("tab");
        tabs += 1;
    }
    assert_eq!(
        chosen(cx).0,
        Appearance::System,
        "focus alone chooses nothing"
    );
    cx.simulate_keystrokes("right");
    settle(cx);
    assert_eq!(chosen(cx).0, Appearance::Light);
    cx.simulate_keystrokes("right");
    settle(cx);
    assert_eq!(chosen(cx).0, Appearance::Dark);
    assert_eq!(mode(cx), ThemeMode::Dark);
    cx.simulate_keystrokes("right");
    settle(cx);
    assert_eq!(chosen(cx).0, Appearance::Dark, "no further than the last");
    cx.simulate_keystrokes("left left");
    settle(cx);
    assert_eq!(chosen(cx).0, Appearance::System);
    assert_eq!(crate::appearance::read(&open.file), Appearance::System);
}

/// The kept choice is read before the first window, which opens in it.
#[gpui::test]
fn the_kept_choice_is_there_from_the_start(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(crate::appearance::FILE);
    crate::appearance::write(&file, Appearance::Dark).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init_with(Some(file.clone()), cx).unwrap();
        assert_eq!(Theme::global(cx).mode, ThemeMode::Dark);
        assert_eq!(
            cx.global::<Chosen>().native,
            Some(gpui::WindowAppearance::Dark)
        );
    });
    let (_, cx) = rooted(SettingsPage::Appearance, cx);
    cx.update(crate::theme::follow_system);
    assert_eq!(mode(cx), ThemeMode::Dark);
    assert_eq!(chosen(cx), (Appearance::Dark, true));
}
