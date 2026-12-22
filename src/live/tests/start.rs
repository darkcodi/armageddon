//! The window until its workspace is open, with the real coordinator.
use super::*;
use crate::{DesktopApp, Session, backend::start::Start};
use eframe::App as _;
use std::{
    fs::{self, File},
    path::Path,
    thread,
    time::Instant,
};

pub(super) struct Window {
    ctx: Context,
    app: DesktopApp,
    closed: bool,
}

impl Window {
    pub(super) fn open(dir: &Path) -> Self {
        let ctx = Context::default();
        setup(&ctx);
        let start = Start::at(ctx.clone(), dir);
        Self {
            app: DesktopApp {
                session: Session::Opening(start),
                live: Live::new(&ctx),
                pending: Default::default(),
            },
            ctx,
            closed: false,
        }
    }

    pub(super) fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Pos2)> {
        let input = RawInput {
            events,
            screen_rect: Some(rect(0., 0., 1220., 850.)),
            ..Default::default()
        };
        let mut frame = eframe::Frame::_new_kittest();
        let mut output = self.ctx.run_ui(input, |ui| self.app.ui(ui, &mut frame));
        output.textures_delta.clear();
        self.closed |= output.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::Close);
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => {
                    let at = t.visual_bounding_rect().center();
                    Some((t.galley.text().to_owned(), at))
                }
                _ => None,
            })
            .collect()
    }

    pub(super) fn wait(&mut self, text: &str) -> Pos2 {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let labels = self.frame(vec![]);
            if let Some((_, at)) = labels.iter().find(|(s, _)| s.contains(text)) {
                return *at;
            }
            assert!(Instant::now() < until, "no {text:?} in {labels:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn press(&mut self, name: &str) {
        let pos = self.wait(name);
        for pressed in [true, false] {
            self.frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
    }

    pub(super) fn shows(&mut self, name: &str) -> bool {
        self.frame(vec![]).iter().any(|(s, _)| s == name)
    }
}

#[test]
fn a_start_error_stays_in_the_window_until_it_is_solved() {
    let dir = tempfile::tempdir().unwrap();
    let lock = File::create(dir.path().join("workspace.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut w = Window::open(dir.path());
    let error = "This workspace is already open. Close the other window first.";
    w.wait(error);
    w.press("Try again");
    w.wait(error);
    lock.unlock().unwrap();
    w.press("Try again");
    w.wait("Welcome to Armageddon");
    assert!(!w.closed);
}

#[test]
fn every_start_error_has_its_reason_and_a_way_out() {
    type Cause = fn(&Path);
    let causes: [(&str, Cause); 4] = [
        ("This workspace requires a newer version", |dir| {
            fs::create_dir(dir).unwrap();
            let db = rusqlite::Connection::open(dir.join("armageddon.db")).unwrap();
            db.execute_batch("PRAGMA user_version=2").unwrap();
        }),
        ("Unrecognized Armageddon database.", |dir| {
            fs::create_dir(dir).unwrap();
            let db = rusqlite::Connection::open(dir.join("armageddon.db")).unwrap();
            db.execute_batch("CREATE TABLE other(id INTEGER)").unwrap();
        }),
        ("Workspace storage error: ", |dir| {
            fs::write(dir, "not a folder").unwrap()
        }),
        ("The data folder is a link.", |dir| {
            std::os::unix::fs::symlink(".", dir).unwrap()
        }),
    ];
    for (reason, cause) in causes {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        cause(&dir);
        let mut w = Window::open(&dir);
        w.wait(reason);
        assert!(w.shows("Try again"));
        w.press("Quit");
        assert!(w.closed, "{reason}");
    }
}
