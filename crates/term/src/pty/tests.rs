//! The session through a real PTY and alacritty's reader thread, with no window: colours,
//! the alternate screen, resize and SIGWINCH, bracketed paste, the cursor's shape, queries
//! answered on the reader's side, OSC 52, the child's environment, its exit, and close. Each
//! test waits at most `DEADLINE`, and every child's output is a few lines.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsString;
use std::path::PathBuf;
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

/// Every signal `signal` sent (not its probes), with its group: tests read their own group's.
pub(super) static SENT: Mutex<Vec<(u32, i32)>> = Mutex::new(Vec::new());

/// The signals sent to `pgid`'s group so far, in order.
fn sent_to(pgid: u32) -> Vec<i32> {
    lock(&SENT)
        .iter()
        .filter(|(p, _)| *p == pgid)
        .map(|(_, sig)| *sig)
        .collect()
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
        "(trap '' HUP; exec sleep 30) & echo ready; read x; exit 3",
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
