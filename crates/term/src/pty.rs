//! One program in a terminal: alacritty_terminal's `Term`, its PTY, and its reader thread
//! (`EventLoop`), which parses the program's output into the `Term` off GPUI's threads.
//!
//! Queries the program makes (device attributes, the cursor's position, the colours, the text
//! area's size) are answered here, on the reader's side, so they never wait for a frame. What
//! the view needs (new content, a clipboard write, the bell, the program's exit) goes to it
//! through a channel.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, Term};
use alacritty_terminal::tty::{self, ToWinsize as _};
use alacritty_terminal::vte::ansi::Rgb;

use crate::Spawn;
use crate::env::child_env;
use crate::palette::Palette;

pub(crate) mod live;
mod procs;

/// How long a program's session has to end after SIGHUP (live: SIGTERM) before what is left gets SIGKILL.
pub(crate) const GRACE: Duration = Duration::from_secs(2);
/// How often the groups known are looked at during the grace.
const POLL: Duration = Duration::from_millis(20);
/// How long [`end_all`] waits beyond [`GRACE`] for the last SIGKILL to go out.
const END_ALL_MARGIN: Duration = Duration::from_millis(500);

/// Sessions not yet ended, process-wide: each counts from its spawn until its end has finished
/// (the program's exit, or a close, and the grace after it).
static PENDING: Mutex<usize> = Mutex::new(0);
/// Told each time an end finishes.
static ENDED: Condvar = Condvar::new();
/// Every session started, for [`end_all`].
static LIVE: Mutex<Vec<Weak<Mutex<Option<Ending>>>>> = Mutex::new(Vec::new());

/// One session's place in [`PENDING`], given back when dropped, on every path.
struct Pending;

impl Pending {
    fn count() -> Self {
        *lock(&PENDING) += 1;
        Self
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut n = lock(&PENDING);
        *n = n.saturating_sub(1);
        ENDED.notify_all();
    }
}

/// What ends a session: its id, and its place in [`PENDING`] until the end has finished.
struct Ending {
    sid: u32,
    action: Action,
}

enum Action {
    Hangup { _pending: Pending },
    // The live waiter owns Pending until it has reaped its child.
    Live(flume::Sender<()>),
}

fn register(sid: u32, action: Action) -> Arc<Mutex<Option<Ending>>> {
    let session = Arc::new(Mutex::new(Some(Ending { sid, action })));
    let mut live = lock(&LIVE);
    live.retain(|s| s.strong_count() > 0);
    live.push(Arc::downgrade(&session));
    session
}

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
    /// The program's session: it leads one of its own (alacritty's PTY calls `setsid`), so its
    /// id is the program's pid, as is the program's own group's. Whoever ends the session first
    /// takes it, `close`, [`end_all`] or the reader's end, and nothing signals it again: once
    /// the session is empty, a stranger can take its id.
    session: Arc<Mutex<Option<Ending>>>,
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
        // Counted from here: a spawn that fails gives its place back as it returns.
        let pending = Pending::count();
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
        // A copy of the slave, kept until the reader has ended. alacritty's reader (0.26,
        // `EventLoop::pty_read`) reads into a buffer and parses it once it has the `Term`'s lock;
        // while the view holds the lock (drawing a frame), it reads again. On Linux, once the
        // program has exited and every copy of the slave is closed, that read fails with EIO,
        // and its `_ => return Err(err)` arm drops what it read but hadn't parsed: a program's
        // last output, all of it for one that prints and exits at once. While this copy is open,
        // the read is `WouldBlock` and the bytes wait for the lock, as for any live program; the
        // drain at the exit then reads to the end. On macOS a closed slave reads 0, which
        // already keeps the bytes, and the copy changes nothing. It is CLOEXEC: the program
        // never has it.
        let pair = rustix_openpty::openpty(None, Some(&size.window_size().to_winsize()))?;
        let slave = pair.user.try_clone()?;
        let pty = tty::from_fd(&options, 0, pair.controller, pair.user)?;
        let pid = pty.child().id();
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let writer = Writer::Pty(event_loop.channel());
        let _ = to_pty.set(writer.clone());
        let handle = event_loop.spawn();
        let session = register(pid, Action::Hangup { _pending: pending });
        let ours = session.clone();
        // Waits for the reader off GPUI's threads: the reader ends when the program has exited
        // and been reaped. The session is taken first, so `pid` is `None` by the time `Exit`
        // arrives and `close` signals nothing. Then what is left of the session (a job of its
        // own, a member that ignores the kernel's SIGHUP) is ended here, off the view.
        std::thread::Builder::new()
            .name("term-reader-join".into())
            .spawn(move || {
                let _ = handle.join();
                drop(slave);
                let ending = lock(&ours).take();
                let _ = to_view.send(Event::Exit);
                if let Some(ending) = ending {
                    let started = Instant::now();
                    // `handle.join()` already reaped `ending.sid`, so its PID may be reused:
                    // signal only surviving groups that `procs::groups(sid)` actually finds.
                    let known = hang_up(ending.sid, false);
                    kill_after_grace(ending.sid, known, started, false);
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
            session,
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
            session: Arc::new(Mutex::new(None)),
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
        lock(&self.session).as_ref().map(|e| e.sid)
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

    /// Sends SIGHUP (SIGTERM for live) to each session group, and SIGKILL after [`GRACE`]
    /// to each still there, found again then. Returns at once: the wait is a thread's. The
    /// reader then sees the program end, and `Event::Exit` follows. After the program has
    /// exited, or a first `close`, it does nothing.
    pub(crate) fn close(&mut self) {
        close(&self.session);
    }
}

/// Ends the session `slot` holds, if no one has, on a thread: finding the session's groups
/// reads every process, which the caller's thread (GPUI's) shouldn't wait for.
fn close(slot: &Mutex<Option<Ending>>) {
    let Some(ending) = lock(slot).take() else {
        return;
    };
    if let Action::Live(stop) = &ending.action {
        let _ = stop.try_send(());
        return;
    }
    let sid = ending.sid;
    let spawned = std::thread::Builder::new()
        .name("term-close".into())
        .spawn(move || {
            let started = Instant::now();
            let known = hang_up(ending.sid, true);
            kill_after_grace(ending.sid, known, started, true);
            drop(ending);
        });
    if let Err(e) = spawned {
        // No thread to wait: what is there gets SIGKILL now.
        tracing::warn!(error = %e, "no thread to wait for the terminal's program");
        let mut left = groups(sid, true);
        still_alive(&mut left, &mut BTreeSet::new());
        for pgid in left {
            let _ = send(sid, pgid, libc::SIGKILL);
        }
    }
}

/// Ends every terminal's session still running, as [`Session::close`] does, then waits until
/// every session's end has finished, at most [`GRACE`] and a little more: what ignored SIGHUP
/// has had its SIGKILL. Returns at once when nothing is pending.
pub(crate) fn end_all() {
    let live: Vec<_> = lock(&LIVE).drain(..).filter_map(|s| s.upgrade()).collect();
    for slot in &live {
        close(slot);
    }
    let pending = lock(&PENDING);
    let _ = ENDED.wait_timeout_while(pending, GRACE + END_ALL_MARGIN, |n| *n > 0);
}

/// Whether a group can still be signalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// A member is left (zombies count until reaped).
    Alive,
    Gone,
    /// Members are left, but none we may signal (setuid, EPERM).
    Barred,
}

fn probe(pgid: u32) -> Probe {
    match signal(pgid, 0) {
        Ok(()) => Probe::Alive,
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => Probe::Barred,
        // ESRCH, or an id `signal` refuses: nothing to wait for.
        Err(_) => Probe::Gone,
    }
}

/// Keeps the groups still alive, passing over (with one debug line each) those barred.
fn still_alive(groups: &mut BTreeSet<u32>, barred: &mut BTreeSet<u32>) {
    groups.retain(|&pgid| match probe(pgid) {
        Probe::Alive if !barred.contains(&pgid) => true,
        Probe::Barred => {
            if barred.insert(pgid) {
                tracing::debug!(pgid, "a terminal process we may not signal: passed over");
            }
            false
        }
        Probe::Alive | Probe::Gone => false,
    });
}

/// The session's groups as a scan finds them. When `include_leader` is true (an explicit
/// close while the leader has not yet been reaped), also includes `sid` itself so a scan that
/// reads nothing still signals the program's own group. After `handle.join()` has already
/// reaped `sid`, `include_leader` is false so a reused PID is never signalled.
fn groups(sid: u32, include_leader: bool) -> BTreeSet<u32> {
    let mut found = procs::groups(sid);
    if include_leader {
        found.insert(sid);
    }
    found
}

/// Sends SIGHUP to each group of the session still alive; the groups it reached.
fn hang_up(sid: u32, include_leader: bool) -> BTreeSet<u32> {
    let mut known = groups(sid, include_leader);
    let mut barred = BTreeSet::new();
    still_alive(&mut known, &mut barred);
    known.retain(|&pgid| send(sid, pgid, libc::SIGHUP).is_ok());
    known
}

/// Waits until [`GRACE`] after `started` for the session to empty, then sends SIGKILL to each
/// of its groups still alive, found again then: a group can start during the grace. Once a
/// scan finds the session empty, nothing is signalled again.
fn kill_after_grace(sid: u32, mut known: BTreeSet<u32>, started: Instant, include_leader: bool) {
    let end = started + GRACE;
    let mut barred = BTreeSet::new();
    while Instant::now() < end {
        still_alive(&mut known, &mut barred);
        if known.is_empty() {
            known = procs::groups(sid);
            still_alive(&mut known, &mut barred);
            if known.is_empty() {
                return;
            }
        }
        std::thread::sleep(POLL);
    }
    let mut left = procs::groups(sid);
    // The program's own group, when still live (not post-reap), whatever the scan reads.
    if include_leader && known.contains(&sid) {
        left.insert(sid);
    }
    still_alive(&mut left, &mut barred);
    for pgid in left {
        tracing::info!(pgid, "a terminal process ignored SIGHUP: killed");
        let _ = send(sid, pgid, libc::SIGKILL);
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

/// Sends `sig` to the group `pgid` of the session `sid`: a group lies within one session, and
/// the scan just before found it there.
fn send(sid: u32, pgid: u32, sig: libc::c_int) -> io::Result<()> {
    #[cfg(test)]
    {
        let in_session = procs::groups(sid).contains(&pgid);
        lock(&tests::SENT).push(tests::Sent {
            sid,
            pgid,
            sig,
            in_session,
        });
    }
    #[cfg(not(test))]
    let _ = sid;
    let sent = signal(pgid, sig);
    if let Err(e) = &sent
        && e.raw_os_error() == Some(libc::EPERM)
    {
        tracing::debug!(
            pgid,
            sig,
            "a terminal process we may not signal: passed over"
        );
    }
    sent
}

/// Sends `sig` to every process in the group `pgid`. A pgid can't be taken by a new process
/// while any member of the group lives, so `-pgid` never reaches a stranger while it exists.
#[allow(unsafe_code)]
fn signal(pgid: u32, sig: libc::c_int) -> io::Result<()> {
    #[cfg(test)]
    if lock(&tests::BARRED).contains(&pgid) {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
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

/// Whether any process is left in the group (zombies count until reaped), signalled or not.
#[cfg(test)]
fn alive(pgid: u32) -> bool {
    probe(pgid) != Probe::Gone
}

#[cfg(test)]
mod tests;
