//! The session through a real PTY and alacritty's reader thread, with no window: colours,
//! the alternate screen, resize and SIGWINCH, bracketed paste, the cursor's shape, queries
//! answered on the reader's side, OSC 52, the child's environment, its exit, and close, which
//! ends the program's whole session. Each test waits at most `DEADLINE`, and every child's
//! output is a few lines. No test in this binary calls `end_all`, which is process-wide: those
//! run in a process of their own, this binary run again ([`helper`]).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alacritty_terminal::event::Event;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};

use super::*;
use crate::input;
use crate::palette::Appearance;

const DEADLINE: Duration = Duration::from_secs(10);

/// A signal `send` sent to a session's group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Sent {
    pub(super) sid: u32,
    pub(super) pgid: u32,
    pub(super) sig: i32,
    /// Whether a scan of the session found the group as it was sent.
    pub(super) in_session: bool,
}

/// Every signal `send` sent (not the probes): tests read their own session's.
pub(super) static SENT: Mutex<Vec<Sent>> = Mutex::new(Vec::new());

/// Sessions a scan reads nothing of, as where the system refuses it.
pub(super) static BLIND: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

/// Groups `signal` treats as barred (EPERM), as a setuid member's would be.
pub(super) static BARRED: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

/// The signals sent to `pgid`'s group so far, in order.
fn sent_to(pgid: u32) -> Vec<i32> {
    lock(&SENT)
        .iter()
        .filter(|s| s.pgid == pgid)
        .map(|s| s.sig)
        .collect()
}

/// What was sent for the session `sid`, each found in it as it was sent.
fn sent_in(sid: u32) -> Vec<Sent> {
    let sent: Vec<Sent> = lock(&SENT)
        .iter()
        .filter(|s| s.sid == sid)
        .copied()
        .collect();
    assert!(sent.iter().all(|s| s.in_session), "{sent:?}");
    sent
}

/// Waits up to `limit` for the group to go; whether it went.
fn gone_within(pgid: u32, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while alive(pgid) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    !alive(pgid)
}

fn size(cols: u16, rows: u16) -> Size {
    Size {
        cols,
        rows,
        cell_width: 8,
        cell_height: 20,
    }
}

fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .collect()
}

fn spawn_sh(script: &str) -> Spawn {
    Spawn {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        cwd: PathBuf::from("/"),
        env: os(&[("ARMAGEDDON_TERM_TEST", "1")]),
    }
}

/// bash with job control (`set -m`): each job a group of its own in the program's session.
fn bash(script: &str) -> Session {
    run(&["--norc", "-c", &format!("set -m; {script}")], &[])
}

/// bash with `args`, and `env` beside the test's variable.
fn run(args: &[&str], env: &[(&str, &str)]) -> Session {
    let mut vars = os(&[("ARMAGEDDON_TERM_TEST", "1")]);
    vars.extend(os(env));
    let spawn = Spawn {
        program: "/bin/bash".into(),
        args: args.iter().map(OsString::from).collect(),
        cwd: PathBuf::from("/"),
        env: vars,
    };
    start(
        &spawn,
        os(&[("PATH", "/usr/bin:/bin")]),
        size(80, 10),
        Palette::new(Appearance::Dark),
    )
    .unwrap()
}

/// The number after `label` on the screen, once it shows.
fn number(s: &Session, label: &str) -> u32 {
    let find = |t: &Term<Listener>| {
        text(t).iter().find_map(|l| {
            let (_, rest) = l.split_once(label)?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
    };
    let mut got = None;
    let ok = wait(s, |t| {
        got = find(t);
        got.is_some()
    });
    assert!(ok, "no {label:?}: {:#?}", text(&s.term.lock()));
    got.unwrap()
}

fn sh(script: &str, cols: u16, rows: u16) -> Session {
    start(
        &spawn_sh(script),
        os(&[("PATH", "/usr/bin:/bin")]),
        size(cols, rows),
        Palette::new(Appearance::Dark),
    )
    .unwrap()
}

/// The screen's text, one string a line, trailing spaces cut.
fn text(t: &Term<Listener>) -> Vec<String> {
    (0..t.screen_lines())
        .map(|l| {
            let row = &t.grid()[Line(i32::try_from(l).unwrap())];
            let s: String = (0..t.columns()).map(|c| row[Column(c)].c).collect();
            s.trim_end().to_owned()
        })
        .collect()
}

fn wait(s: &Session, mut done: impl FnMut(&Term<Listener>) -> bool) -> bool {
    let end = Instant::now() + DEADLINE;
    loop {
        if done(&s.term.lock()) {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        let _ = s.events.recv_timeout(Duration::from_millis(50));
    }
}

fn wait_for(s: &Session, needle: &str) {
    let ok = wait(s, |t| text(t).iter().any(|l| l.contains(needle)));
    assert!(ok, "{needle:?} never appeared: {:#?}", text(&s.term.lock()));
}

/// The events up to and including `Exit`, which must come.
fn events_to_exit(s: &Session) -> Vec<Event> {
    let end = Instant::now() + DEADLINE;
    let mut seen = Vec::new();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match s.events.recv_timeout(left) {
            Ok(Event::Exit) => {
                seen.push(Event::Exit);
                return seen;
            }
            Ok(Event::Wakeup | Event::MouseCursorDirty) => {}
            Ok(e) => seen.push(e),
            Err(e) => panic!("no exit: {e}; saw {seen:?}"),
        }
    }
}

#[test]
fn colours_256_and_true_colour_land_in_the_cells() {
    let s = sh(
        r"printf '\033[38;5;196mR\033[38;2;1;2;3mT\033[31;48;5;21mA\033[0mZ'; sleep 5",
        40,
        5,
    );
    wait_for(&s, "RTAZ");
    let t = s.term.lock();
    let row = &t.grid()[Line(0)];
    assert_eq!(row[Column(0)].fg, Color::Indexed(196));
    assert_eq!(row[Column(1)].fg, Color::Spec(Rgb { r: 1, g: 2, b: 3 }));
    assert_eq!(row[Column(2)].fg, Color::Named(NamedColor::Red));
    assert_eq!(row[Column(2)].bg, Color::Indexed(21));
    assert_eq!(row[Column(3)].fg, Color::Named(NamedColor::Foreground));
}

#[test]
fn the_alternate_screen_comes_and_goes() {
    let s = sh(
        r"stty -echo; printf main; read x; printf '\033[?1049h\033[Halt'; read x; printf '\033[?1049l'; sleep 5",
        40,
        5,
    );
    wait_for(&s, "main");
    s.write(b"\r".to_vec());
    assert!(wait(&s, |t| t.mode().contains(TermMode::ALT_SCREEN)
        && text(t)[0] == "alt"));
    s.write(b"\r".to_vec());
    assert!(wait(&s, |t| !t.mode().contains(TermMode::ALT_SCREEN)
        && text(t)[0] == "main"));
}

#[test]
fn a_resize_reflows_and_reaches_the_program_as_sigwinch() {
    let mut s = sh(
        "trap 'echo size $(stty size)' WINCH; echo ready; while :; do sleep 0.1; done",
        40,
        5,
    );
    wait_for(&s, "ready");
    s.resize(size(100, 30));
    wait_for(&s, "size 30 100");
    assert_eq!(s.term.lock().columns(), 100);
    assert_eq!(s.term.lock().screen_lines(), 30);
}

#[test]
fn a_bracketed_paste_reaches_the_program_wrapped() {
    let s = sh(
        r"stty -echo raw; printf '\033[?2004hready\r\n'; head -c 15 | od -An -tx1; sleep 5",
        80,
        5,
    );
    wait_for(&s, "ready");
    let mode = *s.term.lock().mode();
    assert!(mode.contains(TermMode::BRACKETED_PASTE));
    s.write(input::paste("a\nb", mode));
    wait_for(&s, "1b 5b 32 30 30 7e 61 0a 62 1b 5b 32 30 31 7e");
}

#[test]
fn the_program_sets_the_cursors_shape_and_blinking() {
    let s = sh(
        r"printf '\033[5 qbeam'; read x; printf '\033[2 qblock'; sleep 5",
        40,
        5,
    );
    wait_for(&s, "beam");
    let style = s.term.lock().cursor_style();
    assert_eq!((style.shape, style.blinking), (CursorShape::Beam, true));
    s.write(b"\r".to_vec());
    wait_for(&s, "block");
    let style = s.term.lock().cursor_style();
    assert_eq!((style.shape, style.blinking), (CursorShape::Block, false));
}

#[test]
fn queries_are_answered_without_a_view() {
    // Device attributes, the background colour (OSC 11) and the text area's size in cells
    // (CSI 18 t), as Claude Code's own libraries ask; `tr` makes the escapes visible.
    let s = sh(
        r"stty -echo raw; printf '\033[c'; head -c 5 | tr '\033' E; printf '\r\n'; printf '\033]11;?\007'; head -c 24 | tr '\033\007' EB; printf '\r\n'; printf '\033[18t'; head -c 9 | tr '\033' E; sleep 5",
        80,
        5,
    );
    wait_for(&s, "E[?6c");
    wait_for(&s, "E]11;rgb:1f1f/1f1f/2121B");
    wait_for(&s, "E[8;5;80t");
}

#[test]
fn a_clipboard_read_is_never_answered() {
    // The program asks for the clipboard (OSC 52 read), then waits a second for any reply.
    let s = sh(
        r"stty -echo raw; printf '\033]52;c;?\007'; if dd bs=1 count=1 2>/dev/null | od -An -tx1 | grep -q .; then printf 'answered\r\n'; else printf 'nothing\r\n'; fi & sleep 1; kill $! 2>/dev/null; printf 'waited\r\n'; sleep 5",
        80,
        5,
    );
    wait_for(&s, "waited");
    let all = text(&s.term.lock()).join("\n");
    assert!(!all.contains("answered"), "{all}");
}

#[test]
fn a_clipboard_write_reaches_the_view_whole() {
    // "canary" in base64.
    let s = sh(r"printf '\033]52;c;Y2FuYXJ5\007'; sleep 5", 80, 5);
    let end = Instant::now() + DEADLINE;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match s.events.recv_timeout(left) {
            Ok(Event::ClipboardStore(_, text)) => {
                assert_eq!(text, "canary");
                break;
            }
            Ok(_) => {}
            Err(e) => panic!("no clipboard write: {e}"),
        }
    }
}

#[test]
fn the_program_gets_only_the_kept_environment_set_and_the_callers() {
    let parent = os(&[
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/nowhere"),
        ("CLAUDE_X", "1"),
        ("CLAUDECODE", "1"),
        ("ARMAGEDDON_X", "1"),
        ("ANTHROPIC_X", "1"),
        ("OLO_ARMADA_X", "1"),
        ("XDG_RUNTIME_DIR", "/run/user/1"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1/bus"),
        ("SSH_AUTH_SOCK", "/run/user/1/ssh"),
        ("TERM", "dumb"),
    ]);
    let s = start(
        &spawn_sh("env | cut -d= -f1 | sort | tr '\\n' ' '; echo; echo done; sleep 5"),
        parent,
        size(200, 10),
        Palette::new(Appearance::Dark),
    )
    .unwrap();
    wait_for(&s, "done");
    let all = text(&s.term.lock()).join(" ");
    let names: Vec<&str> = all
        .split_whitespace()
        .take_while(|w| *w != "done")
        .collect();
    // `sh` adds PWD (and some add SHLVL and `_`); everything else came through `env -i`.
    let ours: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !["PWD", "SHLVL", "_", "OLDPWD"].contains(n))
        .collect();
    assert_eq!(
        ours,
        ["ARMAGEDDON_TERM_TEST", "COLORTERM", "HOME", "PATH", "TERM"],
        "{all}"
    );
}

#[test]
fn the_childs_exit_arrives_with_its_code_and_exit_comes_last() {
    let s = sh("exit 3", 40, 5);
    let seen = events_to_exit(&s);
    let code = seen.iter().find_map(|e| match e {
        Event::ChildExit(status) => Some(status.code()),
        _ => None,
    });
    assert_eq!(code, Some(Some(3)), "{seen:?}");
}

#[test]
fn the_pid_is_gone_once_the_program_has_exited() {
    let s = sh("echo ready; read x; exit 3", 40, 5);
    wait_for(&s, "ready");
    assert!(s.pid().is_some());
    s.write(b"x\r".to_vec());
    events_to_exit(&s);
    assert_eq!(s.pid(), None);
}

#[test]
fn after_the_program_has_exited_close_and_drop_signal_nothing() {
    let mut s = sh("echo ready; read x; exit 3", 40, 5);
    wait_for(&s, "ready");
    let pgid = s.pid().unwrap();
    s.write(b"x\r".to_vec());
    events_to_exit(&s);
    // The group is gone, so its id is free for a stranger's group.
    assert!(gone_within(pgid, Duration::from_millis(300)));
    s.close();
    drop(s);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sent_to(pgid), Vec::<i32>::new());
}

#[test]
fn a_member_that_ignores_sighup_is_ended_after_the_program_exits() {
    let s = sh(
        "(trap '' HUP; echo ready; exec sleep 30) & read x; exit 3",
        40,
        5,
    );
    wait_for(&s, "ready");
    let pgid = s.pid().unwrap();
    s.write(b"x\r".to_vec());
    events_to_exit(&s);
    let exited = Instant::now();
    // No close and no drop: the session is still held.
    assert!(
        gone_within(pgid, GRACE + Duration::from_secs(1)),
        "still there {:?} after the exit",
        exited.elapsed()
    );
    assert_eq!(sent_to(pgid), [libc::SIGHUP, libc::SIGKILL]);
    drop(s);
}

#[test]
fn mouse_mode_set_by_the_program_is_seen_and_reported() {
    let s = sh(
        r"stty -echo raw; printf '\033[?1000h\033[?1006hready\r\n'; head -c 9 | tr '\033' E; sleep 5",
        80,
        5,
    );
    wait_for(&s, "ready");
    let mode = *s.term.lock().mode();
    assert!(mode.contains(TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE));
    let click = input::mouse(
        input::Button::Left,
        input::MouseAction::Press,
        4,
        2,
        input::Mods::NONE,
        mode,
    )
    .unwrap();
    s.write(click);
    wait_for(&s, "E[<0;5;3M");
}

/// The signal that ended the program, from its `ChildExit`.
fn ended_by(seen: &[Event]) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    seen.iter().find_map(|e| match e {
        Event::ChildExit(status) => status.signal(),
        _ => None,
    })
}

#[test]
fn close_hangs_up_on_the_programs_group() {
    let mut s = sh("echo ready; sleep 60", 40, 5);
    wait_for(&s, "ready");
    let pgid = s.pid().unwrap();
    let started = Instant::now();
    s.close();
    assert!(started.elapsed() < Duration::from_millis(16));
    let seen = events_to_exit(&s);
    assert_eq!(ended_by(&seen), Some(libc::SIGHUP), "{seen:?}");
    assert!(started.elapsed() < GRACE, "{:?}", started.elapsed());
    assert!(!alive(pgid));
}

#[test]
fn a_program_that_ignores_sighup_is_killed_after_the_grace() {
    let mut s = sh("trap '' HUP; echo ready; sleep 60; echo survived", 40, 5);
    wait_for(&s, "ready");
    let pgid = s.pid().unwrap();
    let started = Instant::now();
    s.close();
    assert!(started.elapsed() < Duration::from_millis(16));
    let seen = events_to_exit(&s);
    assert_eq!(ended_by(&seen), Some(libc::SIGKILL), "{seen:?}");
    let took = started.elapsed();
    assert!(
        took >= GRACE && took < GRACE + Duration::from_secs(1),
        "{took:?}"
    );
    // `sleep`, the group's other member, went too.
    let end = Instant::now() + Duration::from_secs(1);
    while alive(pgid) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!alive(pgid));
}

#[test]
fn dropping_the_session_closes_it_without_waiting() {
    let s = sh("trap '' HUP; echo ready; sleep 60", 40, 5);
    wait_for(&s, "ready");
    let pgid = s.pid().unwrap();
    let started = Instant::now();
    drop(s);
    assert!(started.elapsed() < Duration::from_millis(16));
    let end = started + GRACE + Duration::from_secs(1);
    while alive(pgid) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!alive(pgid), "still there after {:?}", started.elapsed());
}

#[test]
fn colour_queries_get_our_palette() {
    let p = Palette::new(Appearance::Dark);
    assert_eq!(color_for(&p, 257), p.background);
    assert_eq!(color_for(&p, 256), p.foreground);
    assert_eq!(color_for(&p, 258), p.cursor);
    assert_eq!(color_for(&p, 1), p.ansi[1]);
    assert_eq!(color_for(&p, 196), p.indexed(196));
}

#[test]
fn envs_arguments_leave_out_what_env_would_misread() {
    let argv = env_argv(
        "/bin/prog".as_ref(),
        &["-x".into(), "a=b".into()],
        &os(&[
            ("A", "1"),
            ("", "2"),
            ("B=C", "3"),
            ("-u", "4"),
            ("D", "x=y"),
        ]),
    )
    .unwrap();
    assert_eq!(argv, ["-i", "A=1", "D=x=y", "/bin/prog", "-x", "a=b"]);
    for program in ["", "a=b", "-i"] {
        assert!(env_argv(program.as_ref(), &[], &[]).is_err(), "{program}");
    }
}

#[test]
fn the_group_signal_refuses_our_own_group_and_everyone() {
    assert!(signal(0, 0).is_err());
    assert!(signal(1, 0).is_err());
}

// --- The session, not only the program's group (M6-term-session) ---

/// Bash knows the job's id immediately. Only the job knows when it ignores
/// SIGHUP. Split both markers so the interactive shell's echo matches neither.
const HUP_PROOF_JOB: &str = r#"(trap '' HUP; echo ar""med; exec sleep 300) & echo jo""b=$!;"#;

fn armed_job(s: &Session) -> u32 {
    wait_for(s, "armed");
    number(s, "job=")
}

#[test]
fn a_job_of_its_own_is_ended_after_the_program_exits() {
    let s = bash(&format!("{HUP_PROOF_JOB} read x; exit 3"));
    let job = armed_job(&s);
    let sid = s.pid().unwrap();
    assert_ne!(job, sid);
    s.write(b"x\r".to_vec());
    events_to_exit(&s);
    let exited = Instant::now();
    assert!(
        gone_within(job, GRACE + Duration::from_secs(1)),
        "the job is still there {:?} after the exit",
        exited.elapsed()
    );
    // bash's own group was gone by the reader's end: only the job's was signalled.
    let sent: Vec<_> = sent_in(sid).iter().map(|s| (s.pgid, s.sig)).collect();
    assert_eq!(sent, [(job, libc::SIGHUP), (job, libc::SIGKILL)]);
    drop(s);
}

#[test]
fn an_interactive_bashs_job_is_ended_after_it_exits() {
    // QA's own: `bash --norc -i`, typed.
    let s = run(&["--norc", "-i"], &[("PS1", "$ ")]);
    wait_for(&s, "$");
    s.write(format!("{HUP_PROOF_JOB}\r").into_bytes());
    let job = armed_job(&s);
    let sid = s.pid().unwrap();
    s.write(b"exit\r".to_vec());
    events_to_exit(&s);
    let exited = Instant::now();
    assert!(
        gone_within(job, GRACE + Duration::from_secs(1)),
        "the job is still there {:?} after the exit",
        exited.elapsed()
    );
    assert_eq!(sent_to(job), [libc::SIGHUP, libc::SIGKILL]);
    sent_in(sid);
    drop(s);
}

#[test]
fn close_ends_the_program_and_its_jobs() {
    let mut s = bash(&format!("{HUP_PROOF_JOB} read x; exit 3"));
    let job = armed_job(&s);
    let sid = s.pid().unwrap();
    let started = Instant::now();
    s.close();
    assert!(started.elapsed() < Duration::from_millis(100));
    let limit = GRACE + Duration::from_secs(1);
    assert!(gone_within(sid, limit), "bash: {:?}", started.elapsed());
    assert!(gone_within(job, limit), "the job: {:?}", started.elapsed());
    assert_eq!(sent_to(sid), [libc::SIGHUP]);
    assert_eq!(sent_to(job), [libc::SIGHUP, libc::SIGKILL]);
    sent_in(sid);
}

#[test]
fn a_job_that_ends_at_sighup_gets_no_sigkill() {
    let s = bash("sleep 300 & echo job=$!; read x; exit 3");
    let job = number(&s, "job=");
    let sid = s.pid().unwrap();
    s.write(b"x\r".to_vec());
    events_to_exit(&s);
    assert!(gone_within(job, Duration::from_secs(1)));
    // Past the grace, and still nothing more.
    std::thread::sleep(GRACE + Duration::from_millis(300));
    assert_eq!(sent_to(job), [libc::SIGHUP]);
    sent_in(sid);
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_that_left_the_session_is_left_alone() {
    let mut s = bash("setsid sh -c 'echo inner=$$; exec sleep 300' & read x; exit 3");
    let inner = number(&s, "inner=");
    let sid = s.pid().unwrap();
    s.close();
    assert!(gone_within(sid, GRACE + Duration::from_secs(1)));
    std::thread::sleep(GRACE + Duration::from_millis(500));
    let alive_then = alive(inner);
    // Ended by its pid (it leads its own group), by the test that started it.
    let _ = signal(inner, libc::SIGKILL);
    assert!(alive_then, "the setsid process was ended");
    assert_eq!(sent_to(inner), Vec::<i32>::new());
    sent_in(sid);
}

#[test]
fn nothing_outside_the_session_is_signalled() {
    use std::os::unix::process::CommandExt as _;
    let mut canary = std::process::Command::new("sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    let outside = canary.id();
    // The program exits, then a close: every path that ends a session.
    let a = bash(&format!("{HUP_PROOF_JOB} read x; exit 3"));
    let mut b = bash(&format!("{HUP_PROOF_JOB} read x; exit 3"));
    let (job_a, job_b) = (armed_job(&a), armed_job(&b));
    let (sid_a, sid_b) = (a.pid().unwrap(), b.pid().unwrap());
    a.write(b"x\r".to_vec());
    events_to_exit(&a);
    b.close();
    let limit = GRACE + Duration::from_secs(1);
    assert!(gone_within(job_a, limit) && gone_within(job_b, limit));
    let still = alive(outside);
    let _ = canary.kill();
    let _ = canary.wait();
    assert!(still, "the canary was ended");
    assert!(lock(&SENT).iter().all(|s| s.pgid != outside));
    // Each group signalled was found in its session as it was sent (`sent_in` checks).
    assert!(!sent_in(sid_a).is_empty() && !sent_in(sid_b).is_empty());
}

#[test]
fn a_group_we_may_not_signal_is_passed_over_without_a_wait() {
    let s = sh("trap '' HUP; echo ready; sleep 60", 40, 5);
    wait_for(&s, "ready");
    let sid = s.pid().unwrap();
    lock(&BARRED).insert(sid);
    let ending = lock(&s.session).take().unwrap();
    let started = Instant::now();
    let known = hang_up(sid, true);
    kill_after_grace(sid, known.clone(), started, true);
    let took = started.elapsed();
    lock(&BARRED).remove(&sid);
    let _ = signal(sid, libc::SIGKILL);
    drop(ending);
    assert!(known.is_empty(), "{known:?}");
    assert!(took < Duration::from_millis(500), "{took:?}");
    assert_eq!(sent_to(sid), Vec::<i32>::new());
}

// --- end_all, in a process of its own ---

/// What [`helper`] does, when this binary runs it as a child.
const HELPER: &str = "ARMAGEDDON_TERM_HELPER";
/// Where the helper's program writes its pid.
const PID_FILE: &str = "ARMAGEDDON_TERM_PID_FILE";

/// Run only as a child of the tests below, by this binary again: it ends the process right
/// after its terminal. Without [`HELPER`] it does nothing.
#[test]
#[ignore = "a child process of the end_all tests"]
fn helper() {
    let Some(mode) = std::env::var(HELPER).ok() else {
        return;
    };
    if mode == "idle" {
        let started = Instant::now();
        end_all();
        let took = started.elapsed();
        assert!(took < Duration::from_millis(50), "{took:?}");
        return;
    }
    let file = PathBuf::from(std::env::var_os(PID_FILE).unwrap());
    if mode.starts_with("live") {
        let mut h = offer(
            "/bin/sh",
            &["-c", r#"trap '' TERM; echo $$ > "$F"; exec /bin/sleep 60"#],
        );
        h.env.push(("F".into(), file.to_str().unwrap().into()));
        let (mut s, p) = launch(&h).unwrap();
        assert_eq!(pid_in(&file), Some(p.pid()));
        if mode.contains("close") {
            s.close();
        }
        end_all();
        assert!(!alive(p.pid()));
        assert_eq!(after_exit(p), None);
        return;
    }
    let trap = if mode.contains("hup-proof") {
        "trap '' HUP; "
    } else {
        ""
    };
    let script = format!("{trap}echo $$ > \"$F\"; exec sleep 300");
    let file_var = file.to_string_lossy().into_owned();
    let mut s = run(&["--norc", "-c", &script], &[("F", &file_var)]);
    assert!(pid_in(&file).is_some(), "no pid in {file:?}");
    if mode.contains("close") {
        s.close();
    }
    let started = Instant::now();
    if mode.contains("end-all") {
        end_all();
    }
    let took = started.elapsed();
    println!("end_all took {took:?}");
    if mode.contains("hup-proof") {
        assert!(took < GRACE + END_ALL_MARGIN, "{took:?}");
    } else if mode.contains("end-all") {
        assert!(took < Duration::from_secs(1), "{took:?}");
    }
    // Already taken, by close or end_all: dropping it signals nothing more.
    drop(s);
}

/// The pid a helper's program wrote, waited for up to `DEADLINE`.
fn pid_in(file: &Path) -> Option<u32> {
    let end = Instant::now() + DEADLINE;
    while Instant::now() < end {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .and_then(|t| t.trim().parse().ok())
        {
            return Some(pid);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// Runs [`helper`] in a child process in `mode`, to its exit; the pid of its program.
fn in_a_process_of_its_own(mode: &str) -> u32 {
    let dir = std::env::temp_dir().join(format!("armageddon-term-{}-{mode}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pid");
    let _ = std::fs::remove_file(&file);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "pty::tests::helper", "--ignored", "--nocapture"])
        .env(HELPER, mode)
        .env(PID_FILE, &file)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let end = Instant::now() + DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > end {
            let _ = child.kill();
            panic!("the helper ({mode}) never ended");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let pid = if mode == "idle" {
        Some(0)
    } else {
        pid_in(&file)
    };
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success(), "the helper ({mode}) failed: {status:?}");
    pid.unwrap()
}

#[test]
fn end_all_returns_at_once_when_nothing_is_pending() {
    // The helper asserts end_all took under 50 ms.
    in_a_process_of_its_own("idle");
}

#[test]
fn a_hup_proof_program_is_killed_though_the_process_ends_right_after_close() {
    let program = in_a_process_of_its_own("close end-all hup-proof");
    let exited = Instant::now();
    let gone = gone_within(program, Duration::from_millis(500));
    if !gone {
        let _ = signal(program, libc::SIGKILL);
    }
    assert!(
        gone,
        "still there {:?} after the process ended",
        exited.elapsed()
    );
}

#[test]
fn end_all_closes_a_running_terminal_and_waits_for_it() {
    let program = in_a_process_of_its_own("end-all hup-proof");
    let gone = gone_within(program, Duration::from_millis(500));
    if !gone {
        let _ = signal(program, libc::SIGKILL);
    }
    assert!(gone);
}

#[test]
fn end_all_returns_at_once_when_the_program_ends_at_sighup() {
    // The helper asserts end_all took under a second.
    let program = in_a_process_of_its_own("end-all");
    assert!(gone_within(program, Duration::from_millis(500)));
}

/// What bash does at SIGHUP: start a HUP-proof job, and then `then`.
fn on_hup_a_job(then: &str) -> String {
    format!("trap '(trap \"\" HUP; exec sleep 300) & echo late=$!; {then}' HUP; echo ready; read x")
}

#[test]
fn a_group_started_during_the_grace_is_found_again_and_killed() {
    // bash lives on through SIGHUP (its trap), and starts a job then: the look at the grace's
    // end finds it.
    let mut s = bash(&on_hup_a_job(":"));
    wait_for(&s, "ready");
    let sid = s.pid().unwrap();
    s.close();
    let late = number(&s, "late=");
    let limit = GRACE + Duration::from_secs(1);
    let gone = gone_within(late, limit);
    if !gone {
        let _ = signal(late, libc::SIGKILL);
    }
    assert!(gone, "the late job is still there");
    assert!(gone_within(sid, limit));
    assert_eq!(sent_to(late), [libc::SIGKILL]);
    assert_eq!(sent_to(sid), [libc::SIGHUP, libc::SIGKILL]);
    sent_in(sid);
}

#[test]
fn a_group_started_as_the_program_goes_is_found_and_killed() {
    // bash starts a job at SIGHUP and exits: once its group is gone, the session is looked at
    // again, and the job is there.
    let mut s = bash(&on_hup_a_job("exit"));
    wait_for(&s, "ready");
    let sid = s.pid().unwrap();
    s.close();
    let late = number(&s, "late=");
    let gone = gone_within(late, GRACE + Duration::from_secs(1));
    if !gone {
        let _ = signal(late, libc::SIGKILL);
    }
    assert!(gone, "the late job is still there");
    assert_eq!(sent_to(late), [libc::SIGKILL]);
    sent_in(sid);
}

#[test]
fn a_group_of_zombies_alone_is_never_signalled() {
    // The job exits after bash has become `sleep`, which never reaps it: a zombie in a group of
    // its own, in the session.
    let mut s = bash("trap '' HUP; sleep 0.2 & echo zombie=$!; exec sleep 300");
    let zombie = number(&s, "zombie=");
    let sid = s.pid().unwrap();
    std::thread::sleep(Duration::from_millis(600));
    s.close();
    assert!(gone_within(sid, GRACE + Duration::from_secs(1)));
    assert_eq!(sent_to(zombie), Vec::<i32>::new());
    assert_eq!(sent_to(sid), [libc::SIGHUP, libc::SIGKILL]);
    sent_in(sid);
}

#[test]
fn a_scan_that_reads_nothing_still_ends_the_programs_own_group() {
    let mut s = sh("trap '' HUP; echo ready; sleep 60", 40, 5);
    wait_for(&s, "ready");
    let sid = s.pid().unwrap();
    lock(&BLIND).insert(sid);
    s.close();
    let gone = gone_within(sid, GRACE + Duration::from_secs(1));
    lock(&BLIND).remove(&sid);
    if !gone {
        let _ = signal(sid, libc::SIGKILL);
    }
    assert!(gone, "the program is still there");
    assert_eq!(sent_to(sid), [libc::SIGHUP, libc::SIGKILL]);
}

/// The screen once the program has ended, its `Term` locked (as the view's frame locks it)
/// from just after `ready` until well past the program's end: alacritty's reader has read the
/// last output by then and waits for the lock. A hold that ended before the program would only
/// make the test weaker, never fail it, so it is long and run three times.
fn screen_after_a_held_exit(
    script: &str,
    ready: impl Fn(&Term<Listener>) -> bool,
    hold: Duration,
) -> Vec<Vec<String>> {
    (0..3)
        .map(|_| {
            let s = sh(script, 40, 5);
            assert!(wait(&s, &ready), "never ready: {:?}", text(&s.term.lock()));
            {
                let _held = s.term.lock();
                std::thread::sleep(hold);
            }
            events_to_exit(&s);
            text(&s.term.lock())
        })
        .collect()
}

#[test]
fn what_a_program_wrote_as_it_ended_is_kept_while_the_view_holds_the_grid() {
    for screen in screen_after_a_held_exit(
        "echo line-one; echo line-two; exit 0",
        |_| true,
        Duration::from_millis(500),
    ) {
        assert_eq!(screen[..2], ["line-one", "line-two"], "{screen:?}");
    }
}

#[test]
fn a_last_line_with_no_newline_is_kept_while_the_view_holds_the_grid() {
    for screen in screen_after_a_held_exit(
        "echo line-one; printf last-no-newline; exit 0",
        |_| true,
        Duration::from_millis(500),
    ) {
        assert_eq!(screen[..2], ["line-one", "last-no-newline"], "{screen:?}");
    }
}

/// A shell's `exit`, typed and entered: the echoed newline and its "exit" come as it ends, while
/// the view draws the keypress.
#[test]
fn a_shells_last_words_at_exit_are_kept_while_the_view_holds_the_grid() {
    for screen in screen_after_a_held_exit(
        r"printf 'p$ exit'; sleep 0.5; printf '\r\nexit\r\n'; exit 0",
        |t| text(t)[0] == "p$ exit",
        Duration::from_millis(1500),
    ) {
        assert_eq!(screen[..2], ["p$ exit", "exit"], "{screen:?}");
    }
}

use armageddon_proto::local_api::agents::live::LiveHandover;

fn offer(program: &str, args: &[&str]) -> LiveHandover {
    LiveHandover {
        live: "live_00000000000000000000000001".try_into().unwrap(),
        program: program.into(),
        args: args.iter().map(|s| (*s).into()).collect(),
        cwd: std::env::temp_dir().to_str().unwrap().into(),
        env: vec![],
    }
}

fn launch(h: &LiveHandover) -> io::Result<(Session, crate::LiveProcess)> {
    live::start(h, size(96, 16), Palette::new(Appearance::Dark))
}

fn after_exit(p: crate::LiveProcess) -> Option<i32> {
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(p.wait());
    let Poll::Ready(status) = future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("exit before the child was reaped")
    };
    status.unwrap()
}

#[test]
fn live_has_exactly_the_handover_environment_with_terminal_colours() {
    let mut h = offer("/usr/bin/env", &[]);
    for (k, v) in [
        ("TERM", "old"),
        ("COLORTERM", "old"),
        ("TERM", "also-old"),
        ("COLORTERM", "other"),
        ("CLAUDE_CONFIG_DIR", "/test profile"),
        ("TEST", "x=y z"),
    ] {
        h.env.push((k.into(), v.into()));
    }
    let (s, p) = launch(&h).unwrap();
    events_to_exit(&s);
    assert_eq!(after_exit(p), Some(0));
    let mut lines = text(&s.term.lock());
    lines.retain(|s| !s.is_empty());
    lines.sort();
    // Don't print the actual environment if the test fails.
    assert!(
        lines
            == [
                "CLAUDE_CONFIG_DIR=/test profile",
                "COLORTERM=truecolor",
                "TERM=xterm-256color",
                "TEST=x=y z"
            ]
    );
}

#[test]
fn live_executes_directly_preserving_arguments_cwd_pty_and_exit() {
    let dir = std::env::temp_dir().join(format!("term live {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let program = dir.join("test program");
    std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    let mut h = offer(
        program.to_str().unwrap(),
        &[
            "-c",
            r#"
        test -t 0 && test -t 1 && test -t 2 || exit 33
        test "$PWD" = "$1" && test "$2" = 'x = $HOME ; *' && test -z "$3" || exit 34
        echo leader=$$
        read -r line
        stty size
        printf 'received=%s\n' "$line"
        exit 17
    "#,
            "child",
            dir.canonicalize().unwrap().to_str().unwrap(),
            "x = $HOME ; *",
            "",
        ],
    );
    h.cwd = dir.to_str().unwrap().into();
    h.env.push(("PATH".into(), "/usr/bin:/bin".into()));
    let (mut s, p) = launch(&h).unwrap();
    let pid = p.pid();
    assert_eq!(number(&s, "leader="), pid);
    assert_eq!(s.pid(), Some(pid));
    s.resize(size(32, 72));
    wait_for(&s, "leader=");
    s.write(b"input\n".to_vec());
    let events = events_to_exit(&s);
    assert_eq!(after_exit(p), Some(17));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ChildExit(status) if status.code() == Some(17)))
    );
    assert!(!alive(pid));
    assert!(text(&s.term.lock()).iter().any(|l| l == "received=input"));
    assert!(text(&s.term.lock()).iter().any(|l| l == "72 32"));
    s.close();
    assert!(sent_to(pid).is_empty());
    std::fs::remove_file(program).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn live_fails_before_returning_a_pid_on_invalid_handover_or_exec_error() {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let mut invalid = offer("relative", &[]);
    assert_eq!(
        launch(&invalid).err().unwrap().kind(),
        io::ErrorKind::InvalidInput
    );
    invalid.program = "/usr/bin/env".into();
    invalid.env.push(("A=B".into(), "x".into()));
    assert_eq!(
        launch(&invalid).err().unwrap().kind(),
        io::ErrorKind::InvalidInput
    );
    let file = std::env::temp_dir().join(format!("term-bad-{}", std::process::id()));
    let h = offer(file.to_str().unwrap(), &[]);
    assert_eq!(launch(&h).err().unwrap().kind(), io::ErrorKind::NotFound);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&file)
        .unwrap();
    writeln!(f, "exit 0").unwrap();
    drop(f);
    let err = launch(&h).err().expect("no shell fallback");
    std::fs::remove_file(file).unwrap();
    assert_eq!(err.raw_os_error(), Some(libc::ENOEXEC));
}

#[test]
fn live_close_sends_term_once_and_waits_for_reap() {
    let (mut s, p) = launch(&offer(
        "/bin/sh",
        &["-c", "trap 'exit 19' TERM; echo ready; read word"],
    ))
    .unwrap();
    wait_for(&s, "ready");
    let pid = p.pid();
    s.close();
    s.close();
    events_to_exit(&s);
    assert_eq!(after_exit(p), Some(19));
    assert_eq!(sent_to(pid), [libc::SIGTERM]);
    assert!(!alive(pid));
}

#[test]
fn live_drop_waits_for_grace_and_reap_even_without_the_view() {
    let (s, p) = launch(&offer(
        "/bin/sh",
        &["-c", "trap '' TERM HUP; echo ready; exec /bin/sleep 60"],
    ))
    .unwrap();
    wait_for(&s, "ready");
    let start = Instant::now();
    drop(s);
    assert_eq!(p.done.recv_timeout(DEADLINE).unwrap().unwrap(), None);
    assert!(start.elapsed() >= GRACE);
    assert!(!alive(p.pid()));
    assert_eq!(sent_to(p.pid()), [libc::SIGTERM, libc::SIGKILL]);
}

#[test]
fn live_end_all_waits_for_reap_including_after_close() {
    for mode in ["live", "live-close"] {
        assert!(!alive(in_a_process_of_its_own(mode)));
    }
}

#[test]
fn live_reaps_the_leader_and_ends_its_jobs_without_touching_another_terminal() {
    let (other, outside) =
        launch(&offer("/bin/sh", &["-c", "echo here; read line; exit 7"])).unwrap();
    wait_for(&other, "here");
    let script =
        "set -m; (trap '' TERM HUP; echo armed; exec /bin/sleep 60) & echo job=$!; read x; exit 3";
    let (s, p) = launch(&offer("/bin/bash", &["--norc", "-c", script])).unwrap();
    let job = number(&s, "job=");
    wait_for(&s, "armed");
    let sid = p.pid();
    assert_ne!(job, sid);
    s.write(b"x\r".to_vec());
    events_to_exit(&s);
    assert_eq!(after_exit(p), Some(3));
    assert!(gone_within(job, DEADLINE));
    assert_eq!(sent_to(job), [libc::SIGTERM, libc::SIGKILL]);
    sent_in(sid);
    assert!(sent_to(outside.pid()).is_empty());
    other.write(b"x\r".to_vec());
    events_to_exit(&other);
    assert_eq!(after_exit(outside), Some(7));
}

#[test]
fn post_reap_hangup_does_not_signal_reused_pid_outside_session() {
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;

    // A live child in its own process group (`pgid == pid`) inside our session (NOT session
    // `pid`), simulating an unrelated process group that reused a reaped terminal leader's PID.
    let mut unrelated = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let reused_sid = unrelated.id();
    assert!(
        procs::groups(reused_sid).is_empty(),
        "unrelated process must not belong to session {reused_sid}"
    );
    assert!(alive(reused_sid));

    let started = Instant::now();
    let known = hang_up(reused_sid, false);
    kill_after_grace(reused_sid, known, started, false);

    assert!(
        sent_to(reused_sid).is_empty(),
        "post-reap cleanup must never signal a reused PID outside the session"
    );
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unrelated process group must stay alive"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
}
