//! The window until its workspace is open, with the real coordinator and a
//! stand-in for the service manager.
use super::*;
use crate::{
    DesktopApp, Session,
    backend::{service::Service, start::Start},
};
use eframe::App as _;
use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::Path,
    process,
    thread::{self, JoinHandle},
    time::Instant,
};

pub(super) struct Window {
    ctx: Context,
    app: DesktopApp,
    closed: bool,
}

impl Window {
    pub(super) fn open(dir: &Path, service: Option<Service>) -> Self {
        let ctx = Context::default();
        setup(&ctx);
        let start = Start::at(ctx.clone(), dir, service);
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

    pub(super) fn gone(&mut self, name: &str) {
        let until = Instant::now() + Duration::from_secs(20);
        while self.shows(name) {
            assert!(Instant::now() < until, "{name:?} stays");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// v0.3.0's database, and its daemon until `gone` is there.
fn daemon(dir: &Path, gone: &Path) -> JoinHandle<()> {
    rusqlite::Connection::open(dir.join("armageddon.db"))
        .unwrap()
        .execute_batch("PRAGMA application_id=0x41524d33; CREATE TABLE events(id INTEGER);")
        .unwrap();
    let lock = File::create(dir.join("daemon.lock")).unwrap();
    lock.try_lock().unwrap();
    let gone = gone.to_owned();
    thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(30);
        while !gone.exists() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        lock.unlock().unwrap();
    })
}

/// A systemctl or launchctl that notes its calls in `calls`. `answer` is what
/// it does with them, in shell.
fn manager(place: &Path, agent: Option<&str>, answer: &str) -> Service {
    let script = place.join("script");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\ncd '{}'\necho \"$*\" >>calls\ncase \"$*\" in\n{answer}\nesac\n",
            place.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    // A program this process wrote itself can be busy while another test forks.
    let program = place.join("manager");
    let copied = process::Command::new("/bin/cp")
        .arg("-p")
        .args([&script, &program])
        .status();
    assert!(copied.unwrap().success());
    Service {
        manager: program,
        file: place.join("service"),
        agent: agent.map(Into::into),
        patience: Duration::from_secs(20),
    }
}

const UNIT: &str = include_str!("../../../fixtures/v0.3.0/armageddond.service");
const PLIST: &str = include_str!("../../../fixtures/v0.3.0/armageddon.daemon.plist");
const AGENT: &str = "gui/501/armageddon.daemon";

const SYSTEMD: &str = "'--user show armageddond.service --property=ActiveState')
    if [ -e gone ]; then echo ActiveState=inactive; else echo ActiveState=active; fi;;
'--user stop armageddond.service') touch gone;;";
const LAUNCHD: &str = "'print gui/501/armageddon.daemon')
    if [ -e gone ]; then exit 113; fi
    printf 'gui/501/armageddon.daemon = {\\n\\tstate = running\\n}\\n';;
'bootout gui/501/armageddon.daemon') touch gone;;";

fn calls(place: &Path) -> Vec<String> {
    let text = fs::read_to_string(place.join("calls")).unwrap_or_default();
    text.lines().map(Into::into).collect()
}

#[test]
fn a_start_error_stays_in_the_window_until_it_is_solved() {
    let dir = tempfile::tempdir().unwrap();
    let lock = File::create(dir.path().join("workspace.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut w = Window::open(dir.path(), None);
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
        let mut w = Window::open(&dir, None);
        w.wait(reason);
        assert!(w.shows("Try again"));
        w.press("Quit");
        assert!(w.closed, "{reason}");
    }
}

#[test]
fn the_old_service_is_stopped_for_good_on_request() {
    let show = "--user show armageddond.service --property=ActiveState";
    let stop = "--user stop armageddond.service";
    let disable = "--user disable armageddond.service";
    let print = "print gui/501/armageddon.daemon";
    let bootout = "bootout gui/501/armageddon.daemon";
    // A file that armctl didn't write is the person's own and stays.
    let own_unit = UNIT.replacen("# armageddon-service", "# my own", 1);
    let own_plist = PLIST.replacen("armageddon-service", "my own", 1);
    for (agent, answer, file, ours, expected) in [
        (
            None,
            SYSTEMD,
            UNIT,
            true,
            &[show, stop, disable, "--user daemon-reload"][..],
        ),
        (None, SYSTEMD, &own_unit, false, &[show, stop, disable]),
        (Some(AGENT), LAUNCHD, PLIST, true, &[print, bootout]),
        (
            Some(AGENT),
            LAUNCHD,
            &own_plist,
            false,
            &[print, bootout, "disable gui/501/armageddon.daemon"],
        ),
    ] {
        let (dir, place) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let daemon = daemon(dir.path(), &place.path().join("gone"));
        let service = manager(place.path(), agent, answer);
        fs::write(&service.file, file).unwrap();
        let mut w = Window::open(dir.path(), Some(service.clone()));
        w.wait("Armageddon v0.3.0 is still running as a background service.");
        assert!(!w.shows("Try again"));
        assert_eq!(calls(place.path()), expected[..1], "nothing but a look");
        assert!(service.file.exists() && dir.path().join("armageddon.db").exists());

        w.press("Stop it and continue");
        w.wait("Welcome to Armageddon");
        daemon.join().unwrap();
        assert_eq!(calls(place.path()), expected);
        assert_eq!(service.file.exists(), !ours);
        assert!(dir.path().join("armageddon-v0.3.db").exists());
    }
}

#[test]
fn an_old_daemon_started_by_hand_is_left_to_the_person() {
    let (dir, place) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gone = place.path().join("gone");
    let daemon = daemon(dir.path(), &gone);
    let answer = "*' show '*) echo ActiveState=inactive;;";
    let service = manager(place.path(), None, answer);
    let mut w = Window::open(dir.path(), Some(service));
    w.wait("Stop its daemon, armageddond, where you started it, then try again.");
    assert!(!w.shows("Stop it and continue"));
    fs::write(&gone, "").unwrap();
    daemon.join().unwrap();
    w.press("Try again");
    w.wait("Welcome to Armageddon");
    assert_eq!(calls(place.path()).len(), 1);
}

#[test]
fn an_old_service_that_stays_is_not_waited_for_forever() {
    let (dir, place) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gone = place.path().join("gone");
    let daemon = daemon(dir.path(), &gone);
    let answer = "*' show '*) echo ActiveState=deactivating;;";
    let mut service = manager(place.path(), None, answer);
    service.patience = Duration::from_millis(500);
    let mut w = Window::open(dir.path(), Some(service.clone()));
    w.press("Stop it and continue");
    w.wait("Run “systemctl --user stop armageddond.service” in a terminal, then try again.");
    // The page starts over: by now the service may have stopped, or not.
    w.press("Try again");
    w.wait("Stop it and continue");
    drop(w);

    // Closing the window ends the wait.
    service.patience = Duration::from_secs(3600);
    let mut w = Window::open(dir.path(), Some(service));
    w.press("Stop it and continue");
    w.wait("Stopping the service…");
    let start = Instant::now();
    drop(w);
    assert!(start.elapsed() < Duration::from_secs(20));
    fs::write(gone, "").unwrap();
    daemon.join().unwrap();
    assert!(dir.path().join("armageddon.db").exists());
}

#[test]
fn a_service_that_may_come_back_at_login_is_reported() {
    let (dir, place) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let daemon = daemon(dir.path(), &place.path().join("gone"));
    let service = manager(
        place.path(),
        None,
        &format!("{SYSTEMD}\n*' disable '*) exit 1;;"),
    );
    fs::write(&service.file, "[Service]\nExecStart=armageddond\n").unwrap();
    let mut w = Window::open(dir.path(), Some(service));
    w.press("Stop it and continue");
    w.wait("Run “systemctl --user disable armageddond.service”, then try again.");
    daemon.join().unwrap();
    w.press("Try again");
    w.wait("Welcome to Armageddon");
}

#[test]
fn a_service_file_that_stays_only_matters_if_it_starts_something() {
    let gone = SYSTEMD.replace("touch gone", "touch gone; rm units/service");
    let gone = format!("{gone}\n*' disable '*) exit 1;;");
    let hint = "Run “launchctl disable gui/501/armageddon.daemon”, then try again.";
    for (agent, answer, file, fixed, shown) in [
        // Another window was faster, so there's nothing to disable or to remove.
        (None, gone.as_str(), UNIT, false, "Welcome to Armageddon"),
        (None, SYSTEMD, UNIT, true, "Welcome to Armageddon"),
        // launchd starts what is in the folder.
        (Some(AGENT), LAUNCHD, PLIST, true, hint),
    ] {
        let (dir, place) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let daemon = daemon(dir.path(), &place.path().join("gone"));
        let mut service = manager(place.path(), agent, answer);
        let units = place.path().join("units");
        fs::create_dir(&units).unwrap();
        service.file = units.join("service");
        fs::write(&service.file, file).unwrap();
        let mode = |mode| fs::set_permissions(&units, fs::Permissions::from_mode(mode)).unwrap();
        mode(if fixed { 0o500 } else { 0o700 });
        let mut w = Window::open(dir.path(), Some(service.clone()));
        w.press("Stop it and continue");
        w.wait(shown);
        assert_eq!(service.file.exists(), fixed);
        mode(0o700);
        daemon.join().unwrap();
    }
}
