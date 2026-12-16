//! One program in a terminal: alacritty_terminal's `Term`, its PTY, and its reader thread
//! (`EventLoop`), which parses the program's output into the `Term` off GPUI's threads.
//!
//! Queries the program makes (device attributes, the cursor's position, the colours, the text
//! area's size) are answered here, on the reader's side, so they never wait for a frame. What
//! the view needs (new content, a clipboard write, the bell, the program's exit) goes to it
//! through a channel.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, Term};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::Rgb;

use crate::Spawn;
use crate::env::child_env;
use crate::palette::Palette;

/// How long a program has to end after SIGHUP before its group gets SIGKILL.
pub(crate) const GRACE: Duration = Duration::from_secs(2);

/// The terminal's size: its cells, and each cell's size in pixels (for the PTY's winsize).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Size {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) cell_width: u16,
    pub(crate) cell_height: u16,
}

impl Size {
    fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows,
            num_cols: self.cols,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.rows.max(1))
    }
    fn columns(&self) -> usize {
        usize::from(self.cols.max(2))
    }
}

/// What the reader's side needs to answer queries.
struct Shared {
    palette: Palette,
    size: Size,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `Term`'s settings: the kitty keyboard protocol on, and OSC 52 for copying only (a read
/// is refused here too, in [`Listener`]).
pub(crate) fn config() -> Config {
    Config {
        kitty_keyboard: true,
        osc52: Osc52::OnlyCopy,
        ..Config::default()
    }
}

/// Where the program's input goes: what's typed and pasted, and the answers to its queries.
#[derive(Clone)]
enum Writer {
    Pty(EventLoopSender),
    /// No PTY: the bytes are kept for a test to read.
    #[cfg(test)]
    Channel(flume::Sender<Vec<u8>>),
}

impl Writer {
    fn send(&self, bytes: Vec<u8>) {
        match self {
            Self::Pty(tx) => {
                let _ = tx.send(Msg::Input(Cow::Owned(bytes)));
            }
            #[cfg(test)]
            Self::Channel(tx) => {
                let _ = tx.send(bytes);
            }
        }
    }

    fn resize(&self, size: Size) {
        match self {
            Self::Pty(tx) => {
                let _ = tx.send(Msg::Resize(size.window_size()));
            }
            #[cfg(test)]
            Self::Channel(_) => {}
        }
    }
}

/// Takes the `Term`'s events on the reader's thread.
#[derive(Clone)]
pub(crate) struct Listener {
    to_view: flume::Sender<Event>,
    to_pty: Arc<OnceLock<Writer>>,
    shared: Arc<Mutex<Shared>>,
}

impl Listener {
    fn reply(&self, text: String) {
        if let Some(w) = self.to_pty.get() {
            w.send(text.into_bytes());
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => self.reply(text),
            Event::ColorRequest(index, format) => {
                let rgb = color_for(&lock(&self.shared).palette, index);
                self.reply(format(rgb));
            }
            Event::TextAreaSizeRequest(format) => {
                let size = lock(&self.shared).size.window_size();
                self.reply(format(size));
            }
            // Reading the clipboard for the program (OSC 52 read) is refused, and never
            // answered: it would hand the person's clipboard to whatever runs in the terminal.
            Event::ClipboardLoad(..) => tracing::debug!("refused a clipboard read (OSC 52)"),
            // The title isn't shown.
            Event::Title(_) | Event::ResetTitle => {}
            // The term's own, sent as the reader stops, before it has ended. The view's `Exit`
            // is the session's, sent once the reader has ended and the group is taken.
            Event::Exit => {}
            other => {
                let _ = self.to_view.send(other);
            }
        }
    }
}

/// The colour OSC 4, 10, 11 and 12 ask for: ours. A colour the program set itself is in the
/// `Term`, which is locked while the reader parses, so it isn't read here.
fn color_for(p: &Palette, index: usize) -> Rgb {
    match index {
        256 => p.foreground,
        257 => p.background,
        258 => p.cursor,
        i => u8::try_from(i).map_or(p.foreground, |i| p.indexed(i)),
    }
}

pub(crate) struct Session {
    pub(crate) term: Arc<FairMutex<Term<Listener>>>,
    /// The view's side of the events. `Event::Exit` always comes last, once the reader ends.
    pub(crate) events: flume::Receiver<Event>,
    writer: Writer,
    shared: Arc<Mutex<Shared>>,
    size: Size,
    /// The program's process group: it leads one of its own (alacritty's PTY calls `setsid`),
    /// so it is the program's pid. Whoever ends the group first takes it, `close` or the
    /// reader's end, and nothing signals that id again: once the group is gone, a stranger's
    /// group can take its id.
    group: Arc<Mutex<Option<u32>>>,
}

/// Starts `spawn` with the kept part of `parent` (the app's own environment, in use) and the
/// caller's variables: [`child_env`].
pub(crate) fn start<I>(
    spawn: &Spawn,
    parent: I,
    size: Size,
    palette: Palette,
) -> io::Result<Session>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let env = child_env(parent, &spawn.env);
    Session::spawn(&spawn.program, &spawn.args, &spawn.cwd, &env, size, palette)
}

impl Session {
    /// Starts `program` on a new PTY with exactly `env` (through `env -i`: alacritty's PTY
    /// passes its own process's environment on, and adds to it), in `cwd`.
    pub(crate) fn spawn(
        program: &OsStr,
        args: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
        size: Size,
        palette: Palette,
    ) -> io::Result<Self> {
        let argv = env_argv(program, args, env)?;
        let (to_view, events) = flume::unbounded();
        let to_pty = Arc::new(OnceLock::new());
        let shared = Arc::new(Mutex::new(Shared { palette, size }));
        let listener = Listener {
            to_view: to_view.clone(),
            to_pty: to_pty.clone(),
            shared: shared.clone(),
        };
        let term = Arc::new(FairMutex::new(Term::new(config(), &size, listener.clone())));
        let options = tty::Options {
            shell: Some(tty::Shell::new("/usr/bin/env".into(), argv)),
            working_directory: Some(cwd.to_path_buf()),
            drain_on_exit: true,
            env: HashMap::new(),
        };
        let pty = tty::new(&options, size.window_size(), 0)?;
        let pid = pty.child().id();
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let writer = Writer::Pty(event_loop.channel());
        let _ = to_pty.set(writer.clone());
        let handle = event_loop.spawn();
        let group = Arc::new(Mutex::new(Some(pid)));
        let ours = group.clone();
        // Waits for the reader off GPUI's threads: the reader ends when the program has exited
        // and been reaped. The group is taken first, so `pid` is `None` by the time `Exit`
        // arrives and `close` signals nothing. Then what is left of the group (a member that
        // ignores the kernel's SIGHUP) is ended here, off the view.
        std::thread::Builder::new()
            .name("term-reader-join".into())
            .spawn(move || {
                let _ = handle.join();
                let pgid = lock(&ours).take();
                let _ = to_view.send(Event::Exit);
                if let Some(pgid) = pgid
                    && hang_up(pgid)
                {
                    kill_after_grace(pgid);
                }
            })?;
        let name = Path::new(program).file_name().unwrap_or(program);
        tracing::info!(program = %name.to_string_lossy(), pid, "terminal started");
        Ok(Self {
            term,
            events,
            writer,
            shared,
            size,
            group,
        })
    }

    /// A session with no PTY: what's written, and the answers to queries, go to the returned
    /// channel.
    #[cfg(test)]
    pub(crate) fn detached(
        size: Size,
        palette: Palette,
        config: Config,
    ) -> (Self, flume::Receiver<Vec<u8>>) {
        let (to_view, events) = flume::unbounded();
        let shared = Arc::new(Mutex::new(Shared { palette, size }));
        let (tx, rx) = flume::unbounded();
        let writer = Writer::Channel(tx);
        let listener = Listener {
            to_view,
            to_pty: Arc::new(OnceLock::from(writer.clone())),
            shared: shared.clone(),
        };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener)));
        let session = Self {
            term,
            events,
            writer,
            shared,
            size,
            group: Arc::new(Mutex::new(None)),
        };
        (session, rx)
    }

    /// Parses `bytes` as if the program had written them.
    #[cfg(test)]
    pub(crate) fn feed(&self, bytes: &[u8]) {
        let mut parser: alacritty_terminal::vte::ansi::Processor =
            alacritty_terminal::vte::ansi::Processor::new();
        parser.advance(&mut *self.term.lock(), bytes);
    }

    /// The program's pid while it runs: `None` once it has exited or been closed.
    pub(crate) fn pid(&self) -> Option<u32> {
        *lock(&self.group)
    }

    pub(crate) fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.writer.send(bytes);
        }
    }

    pub(crate) fn size(&self) -> Size {
        self.size
    }

    /// The grid reflows, then the PTY's winsize changes, which sends the program SIGWINCH.
    pub(crate) fn resize(&mut self, size: Size) {
        if size == self.size {
            return;
        }
        self.size = size;
        lock(&self.shared).size = size;
        self.term.lock().resize(size);
        self.writer.resize(size);
        tracing::debug!(cols = size.cols, rows = size.rows, "terminal resized");
    }

    pub(crate) fn set_palette(&self, palette: Palette) {
        lock(&self.shared).palette = palette;
    }

    /// Scrolls the view through the scrollback, by lines (up is positive).
    pub(crate) fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    /// Sends the program's group SIGHUP, and SIGKILL after [`GRACE`] if any of it is left.
    /// Returns at once: the wait is a thread's. The reader then sees the program end, and
    /// `Event::Exit` follows. After the program has exited, or a first `close`, it does nothing.
    pub(crate) fn close(&mut self) {
        let Some(pgid) = lock(&self.group).take() else {
            return;
        };
        if !hang_up(pgid) {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("term-close".into())
            .spawn(move || kill_after_grace(pgid));
        if let Err(e) = spawned {
            // No thread to wait: the group gets SIGKILL now.
            tracing::warn!(error = %e, "no thread to wait for the terminal's program");
            let _ = signal(pgid, libc::SIGKILL);
        }
    }
}

/// Sends the group SIGHUP if any of it is left; whether it was.
fn hang_up(pgid: u32) -> bool {
    alive(pgid) && signal(pgid, libc::SIGHUP).is_ok()
}

/// Waits up to [`GRACE`] for the group to go, then sends SIGKILL to what is left.
fn kill_after_grace(pgid: u32) {
    let end = Instant::now() + GRACE;
    while Instant::now() < end {
        if !alive(pgid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if alive(pgid) {
        tracing::info!(pgid, "a terminal process ignored SIGHUP: killed");
        let _ = signal(pgid, libc::SIGKILL);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// `env`'s arguments: `-i`, each `NAME=VALUE`, the program and its arguments. A variable that
/// isn't UTF-8, or whose name `env` would misread, is left out (by name, in the log); a
/// program or argument that isn't UTF-8 is an error, as alacritty takes strings.
fn env_argv(
    program: &OsStr,
    args: &[OsString],
    env: &[(OsString, OsString)],
) -> io::Result<Vec<String>> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidInput, what.to_owned());
    let mut argv = vec!["-i".to_owned()];
    for (k, v) in env {
        match (k.to_str(), v.to_str()) {
            (Some(k), Some(v)) if !k.is_empty() && !k.contains('=') && !k.starts_with('-') => {
                argv.push(format!("{k}={v}"));
            }
            _ => tracing::warn!(name = %k.to_string_lossy(), "variable left out of the terminal"),
        }
    }
    let program = program
        .to_str()
        .filter(|p| !p.is_empty() && !p.contains('=') && !p.starts_with('-'))
        .ok_or_else(|| invalid("the terminal's program is not a plain UTF-8 path"))?;
    argv.push(program.to_owned());
    for a in args {
        let a = a
            .to_str()
            .ok_or_else(|| invalid("an argument of the terminal's program is not UTF-8"))?;
        argv.push(a.to_owned());
    }
    Ok(argv)
}

/// Sends `sig` to every process in the group `pgid`. A pgid can't be taken by a new process
/// while any member of the group lives, so `-pgid` never reaches a stranger while it exists.
#[allow(unsafe_code)]
fn signal(pgid: u32, sig: libc::c_int) -> io::Result<()> {
    #[cfg(test)]
    if sig != 0 {
        lock(&tests::SENT).push((pgid, sig));
    }
    let pgid = libc::pid_t::try_from(pgid).map_err(|_| io::Error::other("pgid out of range"))?;
    if pgid <= 1 {
        // -1 would mean every process we may signal, and 0 our own group.
        return Err(io::Error::other("refusing to signal pgid ≤ 1"));
    }
    // SAFETY: kill(2) takes no pointers and has no memory-safety preconditions. A negative pid
    // names a process group; pgid > 1 was checked above.
    let rc = unsafe { libc::kill(-pgid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether any process is left in the group (zombies count until reaped).
fn alive(pgid: u32) -> bool {
    match signal(pgid, 0) {
        Ok(()) => true,
        Err(e) => e.raw_os_error() != Some(libc::ESRCH),
    }
}

#[cfg(test)]
mod tests;
