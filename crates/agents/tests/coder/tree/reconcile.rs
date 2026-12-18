//! Settling started jobs after a crash, on real processes. Every child is
//! held by a guard that SIGKILLs it by its own pid, and only while it is
//! still the process it was, so a failing test leaves nothing running.
#![allow(clippy::panic)]
use super::{
    driver::wait,
    sweep::{Disk, World},
};
use armageddon_agents::{
    governor::RunId,
    host::coder::{Editor, Error as HostError, Phase, Recovered, Seen},
    playbook::coder::gate::gate,
};
use std::{
    io::{BufRead as _, BufReader},
    os::unix::process::CommandExt as _,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
pub(super) struct Procs {
    /// Our children. A reaper, if any, reaps under the same lock.
    kids: Vec<Arc<Mutex<Child>>>,
    /// Not our children: killed only while still the same process.
    others: Vec<Editor>,
}

impl Drop for Procs {
    fn drop(&mut self) {
        for kid in &self.kids {
            let mut c = kid
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(c.try_wait(), Ok(None)) {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        for e in &self.others {
            if Editor::observe(e.pid).is_ok_and(|now| now == *e) {
                let _ = Command::new("/bin/kill")
                    .args(["-KILL", &e.pid.to_string()])
                    .status();
            }
        }
    }
}

impl Procs {
    /// Not ours: killed at the end only while still this process.
    pub(super) fn other(&mut self, e: Editor) {
        self.others.push(e);
    }

    fn hold(&mut self, child: Child, reap: bool) -> u32 {
        let pid = child.id();
        let kid = Arc::new(Mutex::new(child));
        if reap {
            let k = kid.clone();
            std::thread::spawn(move || {
                loop {
                    if !matches!(k.lock().unwrap().try_wait(), Ok(None)) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
        }
        self.kids.push(kid);
        pid
    }

    /// `sleep 600` leading a group of its own. Reaped as it ends, unless
    /// `reap` is false: then a killed leader stays a zombie, and its group
    /// stays alive.
    pub(super) fn sleeper(&mut self, reap: bool) -> u32 {
        let child = Command::new("sleep")
            .arg("600")
            .process_group(0)
            .spawn()
            .unwrap();
        self.hold(child, reap)
    }

    /// A leader with a second member in its group.
    fn pair(&mut self) -> (u32, u32) {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 600 & echo $!; wait"])
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let member: u32 = line.trim().parse().unwrap();
        self.others.push(Editor::observe(member).unwrap());
        (self.hold(child, true), member)
    }

    /// The identity of a group whose leader has exited and been reaped,
    /// while a member lives on.
    pub(super) fn orphaned(&mut self) -> Editor {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 600 & echo $!; read _; exit 0"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let member: u32 = line.trim().parse().unwrap();
        self.others.push(Editor::observe(member).unwrap());
        let leader = Editor::observe(child.id()).unwrap();
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        leader
    }
}

fn alive(e: &Editor) -> bool {
    Editor::observe(e.pid).is_ok_and(|now| now == *e)
}

/// A started job of `n` whose editor is `editor`.
async fn started(w: &mut World, n: usize, editor: Option<Editor>) {
    w.add(n, Disk::Prepared, Phase::Open { started: true })
        .await;
    w.edit(n, |r| {
        r.kept.run = Some(RunId::random());
        r.kept.editor = editor;
    });
}

async fn blocked(w: &World, n: usize) -> bool {
    let key = w.claims[&n].key.clone();
    match wait(w.host.offer(key)).await {
        Err(HostError::Busy) => true,
        Err(HostError::Refused) => false,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_editor_proven_gone_is_settled_and_never_signalled() {
    let mut p = Procs::default();
    let mut w = World::new().await;
    // Another boot, while some process holds the pid now.
    let live = Editor::observe(p.sleeper(true)).unwrap();
    let rebooted = Editor {
        boot: [7; 16],
        ..live
    };
    started(&mut w, 1, Some(rebooted)).await;
    // The same boot, the pid since reaped.
    let mut gone = Command::new("/bin/true").spawn().unwrap();
    let pid = gone.id();
    let stale = Editor {
        pid,
        ..Editor::observe(std::process::id()).unwrap()
    };
    gone.wait().unwrap();
    started(&mut w, 2, Some(stale)).await;
    // The same boot and pid, another start time: a reused pid.
    let reused = Editor {
        started: live.started + 1,
        ..live
    };
    started(&mut w, 3, Some(reused)).await;
    // Begun, but the identity never committed: the gate never opened.
    started(&mut w, 4, None).await;
    // The fix committed, then a crash before its finish: no fix is recorded, so the
    // settled job is never drafted (the double refuses a draft) and its store goes.
    started(&mut w, 5, None).await;
    let store = w.store_dir(5);

    assert_eq!(live.seen().unwrap(), Seen::Ours);
    assert_eq!(rebooted.seen().unwrap(), Seen::Gone);
    assert_eq!(reused.seen().unwrap(), Seen::Gone);
    let found = wait(w.host.recover()).await.unwrap();
    assert_eq!(
        (found.settled, found.killed, found.uncertain),
        (5, 0, 0),
        "{found:?}"
    );
    assert!(alive(&live), "a stranger's process is never signalled");
    assert!(!store.exists());
    for n in 1..=5 {
        assert!(w.get(n, |r| r.settled && r.cleaned), "{n}");
        assert!(!w.exists(n), "{n}");
    }
    assert!(!blocked(&w, 1).await);
}

#[tokio::test]
async fn our_live_group_is_killed_whole_then_settled() {
    let mut p = Procs::default();
    let mut w = World::new().await;
    let (leader, member) = p.pair();
    let ours = Editor::observe(leader).unwrap();
    let theirs = Editor::observe(member).unwrap();
    started(&mut w, 1, Some(ours)).await;
    w.add(2, Disk::Prepared, Phase::Finished { uncertain: true })
        .await;
    let other = Editor::observe(p.sleeper(true)).unwrap();
    w.edit(2, |r| r.kept.editor = Some(other));

    let found = wait(w.host.recover()).await.unwrap();
    assert_eq!(
        found,
        Recovered {
            settled: 2,
            killed: 2,
            swept: found.swept,
            ..Recovered::default()
        }
    );
    assert!(!alive(&ours) && !alive(&theirs) && !alive(&other));
    assert_eq!(found.swept.removed, 2);
    assert!(!blocked(&w, 1).await);
}

#[tokio::test]
async fn a_group_that_outlives_the_kill_or_is_ambiguous_keeps_the_host_blocked() {
    let mut p = Procs::default();
    let mut w = World::new().await;
    // Killed, but its leader stays a zombie nobody reaps: the group lives.
    let zombie = Editor::observe(p.sleeper(false)).unwrap();
    started(&mut w, 1, Some(zombie)).await;
    // The leader is gone, a member lives: ours or a stranger's, unknowable.
    let orphaned = p.orphaned();
    assert_eq!(orphaned.seen().unwrap(), Seen::Ambiguous);
    started(&mut w, 2, Some(orphaned)).await;
    // One that does settle.
    started(&mut w, 3, None).await;

    let found = wait(w.host.recover()).await.unwrap();
    assert_eq!(
        (found.settled, found.killed, found.uncertain),
        (1, 0, 2),
        "{found:?}"
    );
    assert!(w.exists(1) && w.exists(2) && !w.exists(3));
    assert_eq!(w.get(2, |r| r.kept.phase), Phase::Open { started: true });
    assert!(
        p.others.iter().all(alive),
        "the ambiguous group is never signalled"
    );
    assert!(blocked(&w, 1).await);
}

#[tokio::test]
async fn the_gate_lets_spawn_return_and_execs_only_on_release() {
    let dir = tempfile::tempdir().unwrap();
    for release in [true, false] {
        let marker = dir.path().join(format!("ran-{release}"));
        let (closed, opener) = gate().unwrap();
        let mut command = closed.command("/bin/sh");
        command
            .args(["-c", "touch \"$0\"", marker.to_str().unwrap()])
            .process_group(0);
        // A gate before exec would hang spawn itself.
        let mut child = wait(tokio::task::spawn_blocking(move || command.spawn()))
            .await
            .unwrap()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(child.try_wait().unwrap().is_none(), "waiting at the gate");
        assert!(!marker.exists());
        let stub = Editor::observe(child.id().unwrap()).unwrap();
        if release {
            opener.release().unwrap();
        } else {
            drop(opener);
        }
        let status = wait(child.wait()).await.unwrap();
        assert_eq!(marker.exists(), release);
        assert_eq!(status.code(), Some(if release { 0 } else { 126 }));
        assert!(!alive(&stub));
    }
}

#[tokio::test]
async fn the_identity_is_the_editors_after_exec() {
    let (closed, opener) = gate().unwrap();
    let mut command = closed.command("sleep");
    command.arg("600").process_group(0).kill_on_drop(true);
    let mut child = wait(tokio::task::spawn_blocking(move || command.spawn()))
        .await
        .unwrap()
        .unwrap();
    let pid = child.id().unwrap();
    let stub = Editor::observe(pid).unwrap();
    opener.release().unwrap();
    // exec kept the pid, the group and the start time.
    let comm = || std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap();
    wait(async {
        while comm().trim() != "sleep" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(Editor::observe(pid).unwrap(), stub);
    assert_eq!(stub.seen().unwrap(), Seen::Ours);
    // Reaped as it ends, so the group can be seen gone.
    let reaper = tokio::spawn(async move { child.wait().await });
    assert!(
        wait(tokio::task::spawn_blocking(move || stub.kill()))
            .await
            .unwrap()
    );
    let _ = reaper.await;
}
