use super::*;
use eframe::egui::RawInput;
use std::{
    os::unix::net::{UnixListener, UnixStream},
    process::Stdio,
    sync::mpsc,
};
use zbus::{connection::Builder, zvariant::OwnedValue};

const LIMIT: Duration = Duration::from_secs(10);

struct Call {
    app: String,
    replaces: u32,
    icon: String,
    title: String,
    body: String,
    actions: Vec<String>,
    hints: HashMap<String, OwnedValue>,
    timeout: i32,
}

struct Desktop(mpsc::Sender<Call>);

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Desktop {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app: String,
        replaces: u32,
        icon: String,
        title: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        timeout: i32,
    ) -> zbus::fdo::Result<u32> {
        let refuse = title == "refuse";
        let call = Call {
            app,
            replaces,
            icon,
            title,
            body,
            actions,
            hints,
            timeout,
        };
        self.0.send(call).unwrap();
        if refuse {
            return Err(zbus::fdo::Error::AccessDenied(String::new()));
        }
        Ok(12)
    }
}

struct Bus;

#[zbus::interface(name = "org.freedesktop.DBus")]
impl Bus {
    fn hello(&self) -> String {
        ":1.1".into()
    }
}

async fn serve(stream: UnixStream, calls: mpsc::Sender<Call>) -> zbus::Result<Connection> {
    Builder::async_io_unix_stream(stream)
        .server(zbus::Guid::generate())?
        .p2p()
        .serve_at("/org/freedesktop/DBus", Bus)?
        .serve_at(PATH, Desktop(calls))?
        .build()
        .await
}

// The whole way, from work the coordinator starts by itself to the session bus. The app runs in
// a process of its own, so that neither the profile nor the desktop is the person's.
#[test]
fn a_new_proposal_reaches_the_desktop_while_the_window_is_in_the_background() {
    const MARKER: &str = "ARMAGEDDON_TEST_NOTIFICATIONS";
    let ask = || Command::Send {
        stream: 1,
        text: "Is it fixed?".into(),
        events: vec![],
    };
    if std::env::var_os(MARKER).is_some() {
        let ctx = Context::default();
        let (backend, _) = Backend::start(ctx.clone()).unwrap();
        for _ in std::io::stdin().lines() {
            // The person looks at the window for a moment and asks for more.
            let mut output = ctx.run_ui(RawInput::default(), |_| drop(backend.poll()));
            output.textures_delta.clear();
            assert!(backend.submit(ask()).is_ok());
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let (mut store, old) = store::Store::open(&profile).unwrap();
    let mut s = old.clone();
    s.recover();
    s.settings.tools.insert("Read".into(), Policy::Ask);
    for c in [
        Command::Create {
            name: "Checkout".into(),
            first: String::new(),
            group: String::new(),
        },
        Command::Files(1, vec!["src/lib.rs".into()]),
        ask(),
    ] {
        s.command(c).unwrap();
    }
    // This one waits already when the app starts.
    s.propose(Proposal {
        stream: 1,
        change: Change::Push,
        ..Default::default()
    });
    store.commit(&old, &s).unwrap();
    drop(store);

    let (send, calls) = mpsc::channel();
    let bus = dir.path().join("bus");
    let listener = UnixListener::bind(&bus).unwrap();
    let (connected, connections) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let bus = zbus::block_on(serve(stream.unwrap(), send.clone())).unwrap();
            connected.send(bus).unwrap();
        }
    });
    let mut app = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env(MARKER, "1")
        .env("HOME", dir.path())
        .env("PATH", "/usr/bin:/bin")
        .env("ARMAGEDDON_PROFILE", &profile)
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", bus.display()))
        .args(["--exact", "--nocapture"])
        .arg("backend::notifications::linux::tests::a_new_proposal_reaches_the_desktop_while_the_window_is_in_the_background")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = app.stdin.take().unwrap();
    for _ in 0..2 {
        let call = calls.recv_timeout(LIMIT).expect("a notification");
        assert_eq!(call.title, "New proposal");
        assert_eq!(call.body, "Review it in Proposals");
        std::io::Write::write_all(&mut stdin, b"\n").unwrap();
    }
    // The desktop takes notifications away once their sender is gone.
    assert_eq!(connections.try_iter().count(), 1);
    drop(stdin);
    assert!(app.wait().unwrap().success());
}

#[test]
fn the_desktop_gets_the_words_and_the_sound_but_no_actions() {
    let (send, calls) = mpsc::channel();
    let (a, b) = UnixStream::pair().unwrap();
    let client = Builder::async_io_unix_stream(b).p2p().build();
    let (_server, client) = until(Instant::now() + LIMIT, async {
        let (server, client) = tokio::join!(serve(a, send), client);
        (server.unwrap(), client.unwrap())
    })
    .unwrap();
    let deliver = |title: &str, sound| {
        let banner = Banner {
            title: title.into(),
            body: "<b>&amp; \"$(cmd)\"</b>".into(),
            sound,
            deadline: Instant::now() + LIMIT,
        };
        let bus = std::future::ready(Ok(client.clone()));
        deliver(bus, &banner, &AtomicBool::new(false)).map(|(_, id)| id)
    };
    assert_eq!(deliver("refuse", true), None);
    assert_eq!(calls.try_recv().unwrap().title, "refuse");
    for sound in [false, true] {
        assert_eq!(deliver("A & B", sound), Some(12));
        let mut call = calls.try_recv().unwrap();
        assert_eq!(call.app, "Armageddon");
        assert_eq!(call.replaces, 0);
        assert!(call.icon.is_empty());
        assert_eq!(call.title, "A & B");
        assert_eq!(call.body, "&lt;b&gt;&amp;amp; \"$(cmd)\"&lt;/b&gt;");
        assert!(call.actions.is_empty());
        assert_eq!(call.timeout, -1);
        let mut hint = |name| call.hints.remove(name);
        assert_eq!(hint("transient"), Some(true.into()));
        let text = |hint: Option<OwnedValue>| String::try_from(hint.unwrap()).unwrap();
        assert_eq!(text(hint("desktop-entry")), "dev.armageddon.Armageddon");
        if sound {
            assert_eq!(text(hint("sound-name")), "message-new-instant");
        } else {
            assert_eq!(hint("suppress-sound"), Some(true.into()));
        }
        assert!(call.hints.is_empty());
    }
    assert!(calls.try_recv().is_err());
}

#[test]
fn a_missing_or_stalled_bus_is_given_up() {
    let mut banner = Banner {
        title: "New proposal".into(),
        body: String::new(),
        sound: false,
        deadline: Instant::now() + LIMIT,
    };
    let closed = AtomicBool::new(false);
    let failed = std::future::ready(Err(zbus::Error::Failure(String::new())));
    assert!(deliver(failed, &banner, &closed).is_none());
    banner.deadline = Instant::now();
    assert!(deliver(std::future::pending(), &banner, &closed).is_none());
}
