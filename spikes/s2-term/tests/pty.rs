//! The session through a real PTY and alacritty's reader thread, with no window: colours,
//! the alternate screen, resize and SIGWINCH, bracketed paste, the cursor's shape, queries
//! answered on the reader's side, the child's environment and its exit. Each test waits at
//! most `DEADLINE`, and every child's output is a few lines.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use alacritty_terminal::event::Event;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use s2_term::input;
use s2_term::term::{Listener, Session, Size};
use s2_term::theme::{Mode, Palette};

const DEADLINE: Duration = Duration::from_secs(10);

fn size(cols: u16, rows: u16) -> Size {
    Size {
        cols,
        rows,
        cell_width: 8,
        cell_height: 20,
    }
}

fn env() -> Vec<(String, String)> {
    [
        ("PATH", "/usr/bin:/bin"),
        ("TERM", "xterm-256color"),
        ("S2", "1"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .to_vec()
}

fn sh(script: &str, cols: u16, rows: u16) -> Session {
    Session::spawn(
        "/bin/sh",
        &["-c".into(), script.into()],
        &env(),
        None,
        size(cols, rows),
        Palette::of(Mode::Dark),
    )
    .unwrap()
}

/// The screen's text, one string a line, trailing spaces cut.
fn text(t: &Term<Listener>) -> Vec<String> {
    (0..t.screen_lines())
        .map(|l| {
            let row = &t.grid()[Line(l as i32)];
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
    // Device attributes, then the background colour (OSC 11), as Claude Code's own
    // libraries ask; `tr` makes the escapes visible.
    let s = sh(
        r"stty -echo raw; printf '\033[c'; head -c 5 | tr '\033' E; printf '\r\n'; printf '\033]11;?\007'; head -c 24 | tr '\033\007' EB; sleep 5",
        80,
        5,
    );
    wait_for(&s, "E[?6c");
    wait_for(&s, "E]11;rgb:1f1f/1f1f/2121B");
}

#[test]
fn the_program_gets_only_the_environment_given() {
    let s = sh(
        "env | sort | tr '\\n' ' '; echo; echo done; sleep 5",
        200,
        10,
    );
    wait_for(&s, "done");
    let all = text(&s.term.lock()).join(" ");
    assert!(all.contains("S2=1"), "{all}");
    assert!(all.contains("TERM=xterm-256color"), "{all}");
    for leaked in [
        "CLAUDE",
        "OLO_ARMADA",
        "ALACRITTY",
        "WINDOWID",
        "HOME=",
        "USER=",
    ] {
        assert!(!all.contains(leaked), "{leaked}: {all}");
    }
}

#[test]
fn the_childs_exit_arrives() {
    let s = sh("exit 3", 40, 5);
    let end = Instant::now() + DEADLINE;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match s.events.recv_timeout(left) {
            Ok(Event::ChildExit(status)) => {
                assert_eq!(status.code(), Some(3));
                break;
            }
            Ok(_) => {}
            Err(e) => panic!("no exit: {e}"),
        }
    }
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
