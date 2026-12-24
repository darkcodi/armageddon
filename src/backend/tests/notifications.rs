//! From the coordinator and its frames to what is shown. How it is shown is tested elsewhere.
use super::*;
use crate::backend::notifications::{Banner, Show};
use eframe::egui::RawInput;
use std::sync::mpsc;

const LIMIT: Duration = Duration::from_secs(20);

type Told = (String, String, bool);

fn recorder() -> (Show, mpsc::Receiver<Told>) {
    let (send, told) = mpsc::channel();
    let show = Box::new(move |b: &Banner, _: &AtomicBool| {
        send.send((b.title.clone(), b.body.clone(), b.sound))
            .unwrap();
        false
    });
    (show, told)
}

/// A profile with a push that can only fail, and in which the Lead needs consent to read files.
fn profile(dir: &std::path::Path) {
    let (mut db, old) = Store::open(dir).unwrap();
    let mut s = old.clone();
    s.recover();
    for tool in ["Read", "Edit", "Write"] {
        s.settings.tools.insert(tool.into(), Policy::Ask);
    }
    for c in [
        Command::Create {
            name: "Checkout".into(),
            first: String::new(),
            group: String::new(),
        },
        Command::Files(1, vec!["src/lib.rs".into()]),
    ] {
        s.command(c).unwrap();
    }
    for (change, status) in [
        (Change::Push, Status::Pending),
        (
            Change::Action("message.reply".into()),
            Status::Countdown(now() + 3600),
        ),
    ] {
        s.propose(Proposal {
            stream: 1,
            change,
            ..Default::default()
        });
        s.proposals.last_mut().unwrap().status = status;
    }
    db.commit(&old, &s).unwrap();
}

/// Draws a frame, and returns the state if it is a new one.
fn draw(ctx: &Context, backend: &Backend, focused: bool) -> Option<Arc<State>> {
    let mut view = None;
    let input = RawInput {
        focused,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |_| view = backend.poll());
    output.textures_delta.clear();
    view
}

#[test]
fn only_what_the_window_did_not_show_is_told() {
    let dir = tempfile::tempdir().unwrap();
    profile(dir.path());
    let (show, told) = recorder();
    let ctx = Context::default();
    let (backend, initial) = Backend::launch(ctx.clone(), dir.path(), Some(show)).unwrap();
    // The countdown was interrupted before the window opened.
    assert!(
        initial
            .proposals
            .iter()
            .all(|p| p.status == Status::Pending)
    );
    let frame = |focused| draw(&ctx, &backend, focused);
    assert!(
        backend
            .submit(Command::Send {
                stream: 1,
                text: "Is it fixed?".into(),
                events: vec![],
            })
            .is_ok()
    );
    // In front, the window shows the request to share files.
    let end = Instant::now() + LIMIT;
    while !frame(true).is_some_and(|s| s.proposals.len() == 3) {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    }
    frame(true);
    // In the background, it may still draw frames, and the push fails.
    let push = &initial.proposals[0];
    assert!(
        backend
            .submit(Command::Decide {
                id: push.id,
                revision: push.revision,
                approve: true,
            })
            .is_ok()
    );
    let failed = ("Action didn’t go through", "Also a new proposal", false);
    let end = Instant::now() + LIMIT;
    let (title, body, sound) = loop {
        frame(false);
        match told.recv_timeout(Duration::from_millis(20)) {
            Ok(told) => break told,
            Err(_) => assert!(Instant::now() < end),
        }
    };
    assert_eq!((title.as_str(), body.as_str(), sound), failed);
    drop(backend);
    assert_eq!(told.iter().count(), 0);
}

#[test]
fn what_the_window_shows_during_a_delivery_is_not_told_again() {
    let dir = tempfile::tempdir().unwrap();
    profile(dir.path());
    let (mut db, old) = Store::open(dir.path()).unwrap();
    let mut s = old.clone();
    s.propose(Proposal {
        stream: 1,
        change: Change::Push,
        ..Default::default()
    });
    db.commit(&old, &s).unwrap();
    drop(db);
    let (mut show, told) = recorder();
    let (busy, done) = mpsc::channel::<()>();
    let slow = Box::new(move |b: &Banner, closing: &AtomicBool| {
        let again = show(b, closing);
        let _ = done.recv();
        again
    });
    let ctx = Context::default();
    let (backend, initial) = Backend::launch(ctx.clone(), dir.path(), Some(slow)).unwrap();
    let submit = |c| assert!(backend.submit(c).is_ok());
    let approve = |p: &Proposal| {
        submit(Command::Decide {
            id: p.id,
            revision: p.revision,
            approve: true,
        });
    };
    let until = |focused, shown: &dyn Fn(&State) -> bool| {
        let end = Instant::now() + LIMIT;
        while !draw(&ctx, &backend, focused).is_some_and(|s| shown(&s)) {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
    };
    let failed = |told: Told| {
        let expected = ("Action didn’t go through", "Also a new proposal", false);
        assert_eq!((told.0.as_str(), told.1.as_str(), told.2), expected);
    };
    // The system takes its time with the first push that failed.
    approve(&initial.proposals[0]);
    failed(told.recv_timeout(LIMIT).unwrap());
    // Meanwhile the window comes to the front and shows the request to share files.
    submit(Command::Send {
        stream: 1,
        text: "Is it fixed?".into(),
        events: vec![],
    });
    until(true, &|s| s.proposals.len() == 5);
    draw(&ctx, &backend, true);
    // In the background again, only the other push is news.
    approve(&initial.proposals[2]);
    until(false, &|s| s.proposals[2].status == Status::Failed);
    drop(busy);
    failed(told.recv_timeout(LIMIT).unwrap());
    drop(backend);
    assert_eq!(told.iter().count(), 0);
}

#[test]
fn a_waiting_agent_is_told_with_a_sound_and_without_its_words() {
    const TEST: &str =
        "backend::tests::notifications::a_waiting_agent_is_told_with_a_sound_and_without_its_words";
    if !isolated_cli(
        TEST,
        r#"#!/usr/bin/env python3
import json,pathlib,subprocess,sys
args=sys.argv
def arg(key):return args[args.index(key)+1]
def send(**r):print(json.dumps(r),flush=True)
data=json.loads(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2])
folder=pathlib.Path(data["write_folders"][0])
server=json.loads(pathlib.Path(arg("--mcp-config")).read_text())["mcpServers"]["armageddon"]
# Run an authenticated relay with the real parent/child relationship.
relay=subprocess.Popen([sys.executable,"-c",'''
import sys,socket,os
s=socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.sendall((os.environ["RUN_SECRET"]+"\\n").encode())
stream=s.makefile('rb')
for line in sys.stdin:
 s.sendall(line.encode())
 print(stream.readline().decode(),end='',flush=True)
''',server["args"][-1]],env={"RUN_SECRET":next(iter(server["env"].values()))},stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
def rpc(i,method,**params):
 print(json.dumps(dict(jsonrpc="2.0",id=i,method=method,params=params)),file=relay.stdin,flush=True)
 return json.loads(relay.stdout.readline())["result"]
rpc(1,"initialize",protocolVersion="2025-03-26",capabilities={},clientInfo={"name":"mock","version":"1"})
assert not rpc(2,"tools/call",name="ask_user",arguments=dict(question="Use the zebra key?")).get("isError")
send(type="system",subtype="init",session_id=arg("--session-id"),model="test-model")
send(type="control_request",request_id="1",request=dict(subtype="can_use_tool",tool_name="Edit",tool_use_id="1",input=dict(file_path=str(folder/"zebra"),old_string="a",new_string="b")))
# Wait until the app ends this session.
sys.stdin.read()
"#,
        "",
    ) {
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let folder = base.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("zebra"), "a").unwrap();
    let (show, told) = recorder();
    let data = base.path().join("data");
    let (backend, _) = Backend::launch(Context::default(), &data, Some(show)).unwrap();
    for c in [
        Command::Create {
            name: "Zebra".into(),
            first: String::new(),
            group: String::new(),
        },
        Command::ConfigureTools([("Edit".into(), Policy::Ask)].into()),
        Command::Grant(1, folder.display().to_string(), true),
        Command::Send {
            stream: 1,
            text: "Inspect".into(),
            events: vec![],
        },
    ] {
        assert!(backend.submit(c).is_ok());
    }
    // The question comes first and is told by itself if the rest takes long.
    let mut all = String::new();
    while !all.contains("Permission needed") {
        let (title, body, sound) = told.recv_timeout(LIMIT).unwrap();
        assert!(sound);
        all += &format!("{title}\n{body}\n");
    }
    assert!(all.contains("question") && !all.to_lowercase().contains("zebra"));
}
