//! The terminal entity in a test window with no program: what reaches the program's writer, the
//! clipboard and the events, and what the log never holds.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui::{ClipboardItem, EntityInputHandler as _, TestAppContext, VisualTestContext, px};

use super::*;
use crate::palette::Appearance;

/// The clipboard writes, kept.
#[derive(Clone, Default)]
struct Kept(Rc<RefCell<Vec<String>>>);

impl Clipboard for Kept {
    fn write(&mut self, text: String, _cx: &mut App) {
        self.0.borrow_mut().push(text);
    }
}

fn style() -> Style {
    Style {
        family: "JetBrains Mono".into(),
        emoji: None,
        size: px(12.0),
        line: px(20.0),
        palette: Palette::new(Appearance::Dark),
    }
}

struct Setup<'a> {
    cx: &'a mut VisualTestContext,
    terminal: Entity<Terminal>,
    written: flume::Receiver<Vec<u8>>,
    copied: Kept,
    events: Rc<RefCell<Vec<TerminalEvent>>>,
}

impl Setup<'_> {
    fn written(&self) -> Vec<u8> {
        self.written.try_iter().flatten().collect()
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.terminal.update(self.cx, |t, _| t.feed(bytes));
        self.cx.run_until_parked();
    }

    fn commit(&mut self, text: &str) {
        self.terminal.update_in(self.cx, |t, window, cx| {
            t.replace_text_in_range(None, text, window, cx);
        });
    }
}

fn setup(cx: &mut TestAppContext) -> Setup<'_> {
    cx.update(|cx| crate::keys::init(cx, crate::keys::keeps_cmd));
    let copied = Kept::default();
    let slot = Rc::new(RefCell::new(None));
    let (terminal, cx) = cx.add_window_view({
        let (copied, slot) = (copied.clone(), slot.clone());
        move |window, cx| {
            let (mut t, written) = Terminal::detached(style(), window, cx);
            t.set_clipboard(copied);
            *slot.borrow_mut() = Some(written);
            t
        }
    });
    cx.update(|window, cx| window.focus(&terminal.focus_handle(cx), cx));
    let events: Rc<RefCell<Vec<TerminalEvent>>> = Rc::default();
    cx.update({
        let events = events.clone();
        let terminal = terminal.clone();
        move |_, cx| {
            cx.subscribe(&terminal, move |_, e: &TerminalEvent, _| {
                events.borrow_mut().push(e.clone());
            })
            .detach();
        }
    });
    cx.run_until_parked();
    let written = slot.borrow_mut().take().unwrap();
    Setup {
        cx,
        terminal,
        written,
        copied,
        events,
    }
}

#[gpui::test]
fn committed_text_reaches_the_program_as_utf8(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    // A dead key's letter, an IME's commit, and an accented letter.
    for text in ["ü", "日本語", "é"] {
        s.commit(text);
        assert_eq!(s.written(), text.as_bytes());
    }
}

#[gpui::test]
fn text_being_composed_is_shown_not_sent(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.terminal.update_in(s.cx, |t, window, cx| {
        t.replace_and_mark_text_in_range(None, "に", None, window, cx);
        assert_eq!(t.marked_text_range(window, cx), Some(0..1));
    });
    assert_eq!(s.written(), b"");
    s.commit("日");
    assert_eq!(s.written(), "日".as_bytes());
    s.terminal.update_in(s.cx, |t, window, cx| {
        assert_eq!(t.marked_text_range(window, cx), None);
    });
}

#[gpui::test]
fn typing_sends_the_keys_and_returns_to_the_live_screen(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.feed("line\r\n".repeat(200).as_bytes());
    let offset = |t: &Terminal| t.session.term.lock().grid().display_offset();
    s.terminal.update(s.cx, |t, _| {
        t.session.scroll(10);
        assert_eq!(offset(t), 10);
    });
    s.cx.simulate_keystrokes("a ctrl-c enter up");
    assert_eq!(s.written(), b"a\x03\r\x1b[A");
    s.terminal.update(s.cx, |t, _| assert_eq!(offset(t), 0));
}

#[gpui::test]
fn a_key_with_cmd_the_app_doesnt_bind_sends_nothing(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.cx.simulate_keystrokes("cmd-k cmd-enter cmd-up");
    assert_eq!(s.written(), b"");
    // A program that pushes kitty's flags gets ⌘ as its bit.
    s.feed(b"\x1b[>1u");
    s.cx.simulate_keystrokes("cmd-k");
    assert_eq!(s.written(), b"\x1b[107;9u");
}

#[gpui::test]
fn shift_page_up_and_down_scroll_the_history_and_send_nothing(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.feed("line\r\n".repeat(200).as_bytes());
    let offset = |t: &Terminal| t.session.term.lock().grid().display_offset();
    s.cx.simulate_keystrokes("shift-pageup");
    // A page is the screen's rows less one: 24 until the first frame sizes the grid.
    let rows = s.terminal.update(s.cx, |t, _| t.session.size().rows);
    let page = usize::from(rows) - 1;
    s.terminal.update(s.cx, |t, _| assert_eq!(offset(t), page));
    s.cx.simulate_keystrokes("shift-pagedown");
    s.terminal.update(s.cx, |t, _| assert_eq!(offset(t), 0));
    assert_eq!(s.written(), b"");
}

#[gpui::test]
fn the_window_s_focus_reaches_a_program_that_asked(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    // Not asked: nothing.
    s.cx.deactivate_window();
    s.cx.update(|window, _| window.activate_window());
    s.cx.run_until_parked();
    assert_eq!(s.written(), b"");
    s.feed(b"\x1b[?1004h");
    s.cx.deactivate_window();
    assert_eq!(s.written(), b"\x1b[O");
    s.cx.update(|window, _| window.activate_window());
    s.cx.run_until_parked();
    assert_eq!(s.written(), b"\x1b[I");
}

#[gpui::test]
fn a_programs_copy_goes_to_the_clipboard_and_a_read_gets_nothing(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    // The person's key, as `/copy` and Enter are.
    s.cx.simulate_keystrokes("enter");
    assert_eq!(s.written(), b"\r");
    // "canary" in base64.
    s.feed(b"\x1b]52;c;Y2FuYXJ5\x07");
    assert_eq!(*s.copied.0.borrow(), ["canary"]);
    s.cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("secret".into())));
    s.feed(b"\x1b]52;c;?\x07");
    assert_eq!(s.written(), b"");
}

#[gpui::test]
fn a_programs_copy_with_no_input_before_it_is_refused(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.feed(b"\x1b]52;c;Y2FuYXJ5\x07");
    assert!(s.copied.0.borrow().is_empty());
}

#[gpui::test]
fn a_programs_copy_just_after_a_click_is_honoured(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.cx.simulate_click(point(px(30.0), px(10.0)), Modifiers::none());
    s.feed(b"\x1b]52;c;Y2FuYXJ5\x07");
    assert_eq!(*s.copied.0.borrow(), ["canary"]);
}

#[gpui::test]
fn a_programs_copy_long_after_the_last_key_is_refused(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.cx.simulate_keystrokes("enter");
    let two_ago = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
    s.terminal
        .update(s.cx, |t, _| t.set_last_input(Some(two_ago)));
    s.feed(b"\x1b]52;c;Y2FuYXJ5\x07");
    assert!(s.copied.0.borrow().is_empty());
    // Within the window, the same write goes through.
    let just = Instant::now()
        .checked_sub(COPY_AFTER_INPUT - Duration::from_millis(200))
        .unwrap();
    s.terminal.update(s.cx, |t, _| t.set_last_input(Some(just)));
    s.feed(b"\x1b]52;c;Y2FuYXJ5\x07");
    assert_eq!(*s.copied.0.borrow(), ["canary"]);
}

#[gpui::test]
fn an_osc52_copy_past_the_byte_cap_is_refused(cx: &mut TestAppContext) {
    use alacritty_terminal::term::ClipboardType;

    let s = setup(cx);
    s.terminal
        .update(s.cx, |t, _| t.set_last_input(Some(Instant::now())));
    let too_big = "x".repeat(MAX_OSC52_BYTES + 1);
    s.terminal.update(s.cx, |t, cx| {
        t.on_event(Event::ClipboardStore(ClipboardType::Clipboard, too_big), cx);
    });
    assert!(s.copied.0.borrow().is_empty());

    let at_limit = "y".repeat(MAX_OSC52_BYTES);
    s.terminal.update(s.cx, |t, cx| {
        t.on_event(
            Event::ClipboardStore(ClipboardType::Clipboard, at_limit.clone()),
            cx,
        );
    });
    assert_eq!(s.copied.0.borrow().len(), 1);
    assert_eq!(s.copied.0.borrow()[0].len(), MAX_OSC52_BYTES);
}

#[test]
fn a_read_is_refused_even_where_the_parser_would_pass_it_on() {
    // The listener's own refusal, with alacritty's (OSC 52 for copying only) taken away.
    let size = Size {
        cols: 20,
        rows: 5,
        cell_width: 7,
        cell_height: 20,
    };
    let config = alacritty_terminal::term::Config {
        osc52: alacritty_terminal::term::Osc52::CopyPaste,
        ..pty::config()
    };
    let (session, written) = Session::detached(size, Palette::new(Appearance::Dark), config);
    session.feed(b"\x1b]52;c;?\x07");
    assert_eq!(written.try_iter().count(), 0);
}

#[test]
fn the_term_copies_only() {
    assert_eq!(
        pty::config().osc52,
        alacritty_terminal::term::Osc52::OnlyCopy
    );
}

#[gpui::test]
fn queries_are_answered_with_our_colours(cx: &mut TestAppContext) {
    let mut s = setup(cx);
    s.feed(b"\x1b]11;?\x07");
    assert_eq!(s.written(), b"\x1b]11;rgb:1f1f/1f1f/2121\x07");
    s.feed(b"\x1b[c");
    assert_eq!(s.written(), b"\x1b[?6c");
}

#[gpui::test]
fn the_exit_is_sent_once_with_its_code_and_the_bell_as_it_rings(cx: &mut TestAppContext) {
    let s = setup(cx);
    s.terminal.update(s.cx, |t, cx| {
        t.on_event(Event::Bell, cx);
        t.on_event(Event::ChildExit(ExitStatus::from_raw(3 << 8)), cx);
        t.on_event(Event::Exit, cx);
        t.on_event(Event::Exit, cx);
    });
    s.cx.run_until_parked();
    assert_eq!(
        *s.events.borrow(),
        [TerminalEvent::Bell, TerminalEvent::Exited(Some(3))]
    );
}

#[gpui::test]
fn a_signal_ends_with_no_code(cx: &mut TestAppContext) {
    let s = setup(cx);
    s.terminal.update(s.cx, |t, cx| {
        t.on_event(Event::ChildExit(ExitStatus::from_raw(libc::SIGKILL)), cx);
        t.on_event(Event::Exit, cx);
    });
    s.cx.run_until_parked();
    assert_eq!(*s.events.borrow(), [TerminalEvent::Exited(None)]);
}

/// The log's lines, kept.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[gpui::test]
fn nothing_typed_pasted_or_copied_is_logged(cx: &mut TestAppContext) {
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer({
            let log = log.clone();
            move || log.clone()
        })
        .finish();
    // The process's, not the thread's: tracing caches each callsite's interest across threads,
    // and a scoped subscriber misses events other tests' threads registered first. So it also
    // hears every other test in this binary.
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let mut s = setup(cx);
    s.cx.simulate_keystrokes("c a n a r y");
    s.commit("canary");
    s.cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("canary".into())));
    s.cx.update(|window, cx| window.dispatch_action(Box::new(crate::keys::Paste), cx));
    s.cx.run_until_parked();
    s.feed(b"\x1b]52;c;Y2FuYXJ5\x07");
    s.feed(b"canary\r\n");
    let all = s.written();
    assert_eq!(
        all.windows(6).filter(|w| *w == b"canary").count(),
        3,
        "{all:?}"
    );
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    // The log works: the copy is in it, by its size.
    assert!(text.contains("OSC 52"), "{text}");
    for needle in ["canary", "Y2FuYXJ5", "c\na\nn"] {
        assert!(!text.contains(needle), "{needle}: {text}");
    }
}

/// A real program in a test window. Its `Term` is locked, as a frame locks it, from its start
/// until well past its end; once the view has taken the exit, what a frame paints. Three times:
/// a hold that ended before the program would only make the test weaker.
fn painted_after_a_held_exit(cx: &mut TestAppContext, script: &str) -> Vec<Vec<String>> {
    cx.executor().allow_parking();
    (0..3)
        .map(|_| {
            let spawn = Spawn {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                cwd: "/".into(),
                env: Vec::new(),
            };
            let grid = pty::Size {
                cols: 40,
                rows: 5,
                cell_width: 8,
                cell_height: 16,
            };
            let session = pty::start(&spawn, [], grid, style().palette).unwrap();
            // Held on a thread of its own: the window's first frame waits for it, as a frame
            // does.
            let term = session.term.clone();
            let (locked, is_locked) = flume::bounded(1);
            let holder = std::thread::spawn(move || {
                let _held = term.lock();
                locked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(500));
            });
            is_locked.recv().unwrap();
            let (terminal, cx) =
                cx.add_window_view(move |window, cx| Terminal::new(session, style(), window, cx));
            holder.join().unwrap();
            let end = Instant::now() + Duration::from_secs(10);
            while !terminal.read_with(cx, |t, _| t.exited) {
                assert!(Instant::now() < end, "no exit");
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(320.0), px(80.0)));
            terminal.update_in(cx, |t, window, _| t.painted_text(bounds, window))
        })
        .collect()
}

#[gpui::test]
fn what_a_program_wrote_as_it_ended_is_painted(cx: &mut TestAppContext) {
    for painted in painted_after_a_held_exit(cx, "echo line-one; echo line-two; exit 0") {
        assert_eq!(painted[..2], ["line-one", "line-two"], "{painted:?}");
    }
}

#[gpui::test]
fn a_last_line_with_no_newline_is_painted(cx: &mut TestAppContext) {
    for painted in painted_after_a_held_exit(cx, "echo line-one; printf last-no-newline; exit 0") {
        assert_eq!(painted[..2], ["line-one", "last-no-newline"], "{painted:?}");
    }
}
