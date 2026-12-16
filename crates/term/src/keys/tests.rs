//! The app's bindings against the terminal's: a parent view in the `Shell` context binds what
//! the app binds (a `g i` sequence, Tab with no context, Escape, ⌘W, Ctrl-W, Ctrl-Shift-C), with
//! the terminal focused inside it. What reaches the program is read from its writer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use gpui::{
    AppContext as _, ClipboardItem, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, Render, Styled as _, TestAppContext,
    VisualTestContext, Window, actions, div, px,
};

use super::*;
use crate::element::{Clipboard, Style, Terminal};
use crate::palette::{Appearance, Palette};

actions!(
    shell_test,
    [GoInbox, FocusNext, Dismiss, Close, CloseOnLinux, CopyAll]
);

type Ran = Rc<RefCell<Vec<&'static str>>>;

struct Shell {
    terminal: Entity<Terminal>,
    ran: Ran,
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let on = |ran: &Ran, name: &'static str| {
            let ran = ran.clone();
            move || ran.borrow_mut().push(name)
        };
        let (a, b, c, d, e, g) = (
            on(&self.ran, "GoInbox"),
            on(&self.ran, "FocusNext"),
            on(&self.ran, "Dismiss"),
            on(&self.ran, "Close"),
            on(&self.ran, "CloseOnLinux"),
            on(&self.ran, "CopyAll"),
        );
        div()
            .key_context("Shell")
            .size_full()
            .on_action(move |_: &GoInbox, _, _| a())
            .on_action(move |_: &FocusNext, _, _| b())
            .on_action(move |_: &Dismiss, _, _| c())
            .on_action(move |_: &Close, _, _| d())
            .on_action(move |_: &CloseOnLinux, _, _| e())
            .on_action(move |_: &CopyAll, _, _| g())
            .child(self.terminal.clone())
    }
}

/// The clipboard writes, kept.
#[derive(Clone, Default)]
struct Kept(Rc<RefCell<Vec<String>>>);

impl Clipboard for Kept {
    fn write(&mut self, text: String, _cx: &mut gpui::App) {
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

/// The app's bindings, as `crates/app/src/keys.rs` has them.
fn bind_app(cx: &mut gpui::App) {
    cx.bind_keys([
        KeyBinding::new("g i", GoInbox, Some("Shell")),
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("escape", Dismiss, Some("Shell")),
        KeyBinding::new("cmd-w", Close, Some("Shell")),
        KeyBinding::new("ctrl-w", CloseOnLinux, Some("Shell")),
        KeyBinding::new(COPY, CopyAll, Some("Shell")),
    ]);
}

struct Setup<'a> {
    cx: &'a mut VisualTestContext,
    terminal: Entity<Terminal>,
    written: flume::Receiver<Vec<u8>>,
    ran: Ran,
    copied: Kept,
}

impl Setup<'_> {
    fn written(&self) -> Vec<u8> {
        self.written.try_iter().flatten().collect()
    }

    fn ran(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.ran.borrow_mut())
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }
}

fn setup(cx: &mut TestAppContext, init_with: Option<fn(&KeyBinding) -> bool>) -> Setup<'_> {
    cx.update(|cx| {
        bind_app(cx);
        if let Some(wins) = init_with {
            init(cx, wins);
        }
    });
    let ran: Ran = Rc::default();
    let copied = Kept::default();
    let slot = Rc::new(RefCell::new(None));
    let (shell, cx) = cx.add_window_view({
        let (ran, copied, slot) = (ran.clone(), copied.clone(), slot.clone());
        move |window, cx| {
            let terminal = cx.new(|cx| {
                let (mut t, written) = Terminal::detached(style(), window, cx);
                t.set_clipboard(copied);
                *slot.borrow_mut() = Some(written);
                t
            });
            Shell { terminal, ran }
        }
    });
    let terminal = shell.read_with(cx, |s, _| s.terminal.clone());
    cx.update(|window, cx| window.focus(&terminal.focus_handle(cx), cx));
    cx.run_until_parked();
    let written = slot.borrow_mut().take().unwrap();
    Setup {
        cx,
        terminal,
        written,
        ran,
        copied,
    }
}

#[gpui::test]
fn the_apps_keys_go_to_the_program_and_cmd_stays_the_apps(cx: &mut TestAppContext) {
    let mut s = setup(cx, Some(keeps_cmd));
    s.keys("g i tab escape ctrl-w");
    assert_eq!(s.written(), b"gi\t\x1b\x17");
    assert_eq!(s.ran(), Vec::<&str>::new());
    s.keys("cmd-w");
    assert_eq!(s.ran(), ["Close"]);
    assert_eq!(s.written(), b"");
}

#[gpui::test]
fn without_init_the_apps_keys_take_them(cx: &mut TestAppContext) {
    let mut s = setup(cx, None);
    s.keys("g i tab escape ctrl-w");
    assert_eq!(s.ran(), ["GoInbox", "FocusNext", "Dismiss", "CloseOnLinux"]);
    assert_eq!(s.written(), b"");
}

#[gpui::test]
fn a_binding_wins_keeps_stays_the_apps(cx: &mut TestAppContext) {
    fn wins(b: &KeyBinding) -> bool {
        keeps_cmd(b) || b.action().as_any().is::<CloseOnLinux>()
    }
    let mut s = setup(cx, Some(wins));
    s.keys("ctrl-w");
    assert_eq!(s.ran(), ["CloseOnLinux"]);
    assert_eq!(s.written(), b"");
    s.keys("g i");
    assert_eq!(s.written(), b"gi");
}

#[gpui::test]
fn a_binding_added_after_init_takes_its_key_back(cx: &mut TestAppContext) {
    let mut s = setup(cx, Some(keeps_cmd));
    s.cx.update(|_, cx| cx.bind_keys([KeyBinding::new("ctrl-k", Dismiss, Some("Shell"))]));
    s.keys("ctrl-k");
    assert_eq!(s.ran(), ["Dismiss"]);
}

#[gpui::test]
fn copy_and_paste_are_the_terminals_over_the_apps_own(cx: &mut TestAppContext) {
    let mut s = setup(cx, Some(keeps_cmd));
    s.terminal.update(s.cx, |t, _| {
        t.feed(b"hello world\x1b[?2004h");
        let mut sel = Selection::new(
            SelectionType::Simple,
            Point::new(Line(0), Column(0)),
            Side::Left,
        );
        sel.update(Point::new(Line(0), Column(4)), Side::Right);
        t.select(sel);
    });
    s.keys(COPY);
    assert_eq!(*s.copied.0.borrow(), ["hello"]);
    assert_eq!(s.ran(), Vec::<&str>::new());
    // A paste is bracketed, and an ESC in it can't end the bracket early.
    s.cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("a\x1b[201~b".into())));
    s.keys(PASTE);
    assert_eq!(s.written(), b"\x1b[200~a[201~b\x1b[201~");
    assert_eq!(s.ran(), Vec::<&str>::new());
}

#[gpui::test]
fn init_gives_away_each_key_once_and_keeps_its_own(cx: &mut TestAppContext) {
    cx.update(|cx| {
        bind_app(cx);
        cx.bind_keys([KeyBinding::new("tab", Dismiss, Some("Shell"))]);
        init(cx, keeps_cmd);
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let os = cx.platform_info().os;
        let mut given: Vec<String> = keymap
            .bindings()
            .filter(|b| b.action().as_any().is::<NoAction>())
            .map(|b| {
                b.keystrokes()
                    .iter()
                    .map(|k| k.unparse(os))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        given.sort();
        // Tab once, though two bindings have it; ⌘W kept; Copy's own keys not given away.
        assert_eq!(given, ["ctrl-w", "escape", "g i", "tab"]);
    });
}
