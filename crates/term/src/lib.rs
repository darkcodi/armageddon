//! The terminal Open live runs `claude --resume` in (plan §4, spike S2): a PTY with
//! alacritty_terminal's parser and reader thread, and a GPUI entity that draws it and turns
//! keys, the mouse and paste into the program's bytes.
//!
//! The caller (the app, in M6-live):
//! - registers [`fonts`] beside its own JetBrains Mono Regular;
//! - calls [`init`] once, after its own key bindings;
//! - starts a handover with [`Terminal::spawn_live`] or a program with [`Terminal::spawn`],
//!   in a panel of its own (padding, radius, background: DESIGN, Agents);
//! - follows the window's appearance with [`Terminal::set_style`];
//! - ends it with [`Terminal::close`] or by dropping it, and hears [`TerminalEvent::Exited`];
//! - calls [`end_all`] as it quits, inside its `on_app_quit` callback itself (GPUI waits on
//!   the callback's future for 200 ms only, but not on the callback):
//!   `cx.on_app_quit(|_| { armageddon_term::end_all(); async {} })`.
//!
//! The program leads a session of its own, and the terminal ends the whole session: when the
//! program exits, and on close, every process group in it gets SIGHUP (live sessions get SIGTERM).
//! What is left after two seconds gets SIGKILL. So a job a shell put in the background (`cargo watch &`) goes
//! with it, and `nohup` and `disown` don't keep a job past its terminal here, though they do in
//! an ordinary terminal; `setsid` does. A process that called `setsid` itself has left the
//! session, and is left alone, as every terminal leaves it; so is one the app may not signal (setuid). If the app itself is
//! killed or crashes, no one ends the session: what ignores SIGHUP is left running.
//!
//! A program may write the clipboard (OSC 52, as Claude Code's `/copy` does) only within a
//! second of the person's own key or click in that terminal; it may never read it.
//!
//! Nothing typed, pasted or copied is logged, nor anything the program writes.

mod boxes;
mod element;
mod env;
mod input;
mod keys;
mod palette;
mod pty;

use std::ffi::OsString;
use std::path::PathBuf;

pub use element::{Clipboard, Style, Terminal, TerminalEvent};
pub use env::child_env;
pub use keys::{Copy, KEY_CONTEXT, Paste, init, keeps_cmd};
pub use palette::{Appearance, Palette};
pub use pty::live::LiveProcess;

/// What to run: the program, its arguments, its folder, and the variables the caller adds to
/// the kept part of the app's environment ([`child_env`]).
///
/// Each variable, kept or added, goes on `env`'s command line, which any local user can read
/// in `/proc` for the instant before it execs the program. So a caller never puts a secret in
/// `env` (none of the kept variables is one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spawn {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
}

/// Ends every terminal still running, as [`Terminal::close`] does, then waits for every
/// terminal's end to finish: at most a little over two seconds, and at once when each program
/// went at SIGHUP. For the app's quit, so the SIGKILL of what ignores SIGHUP isn't lost with
/// the app's process.
pub fn end_all() {
    pty::end_all();
}

/// JetBrains Mono 2.304 Bold, Italic and Bold Italic, for `cx.text_system().add_fonts`: what a
/// program's SGR 1 and 3 ask for. The Regular is the app's.
pub fn fonts() -> [&'static [u8]; 3] {
    [
        include_bytes!("../fonts/JetBrainsMono-Bold.ttf"),
        include_bytes!("../fonts/JetBrainsMono-Italic.ttf"),
        include_bytes!("../fonts/JetBrainsMono-BoldItalic.ttf"),
    ]
}
