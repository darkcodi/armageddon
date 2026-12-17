//! A live handover must exec the program directly. Alacritty's Unix launcher
//! inherits the app's environment. Its reader and parser work unchanged with
//! our PTY and a private child-exit notification in place of SIGCHLD.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use alacritty_terminal::event::{Event, OnResize, WindowSize};
use alacritty_terminal::event_loop::EventLoop;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Term;
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, ToWinsize as _};
use armageddon_proto::local_api::agents::live::{LiveHandover, MAX_ARGS, MAX_ENV};
use polling::{Event as Interest, PollMode, Poller};

use super::{
    Action, GRACE, Listener, POLL, Pending, Session, Shared, Size, Writer, config, lock, procs,
    register, send,
};
use crate::env::SET;
use crate::palette::Palette;

/// The one process to report to the daemon. This receipt can outlive the
/// terminal entity. Dropping the receipt does not end the terminal.
pub struct LiveProcess {
    pid: u32,
    pub(super) done: flume::Receiver<io::Result<Option<i32>>>,
}

impl LiveProcess {
    /// The direct child's original PID for live_started, never a signal target.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Resolves after reaping, including on close, drop or application quit.
    /// A signal gives None. An error is not confirmation of a safe hand-back.
    pub async fn wait(self) -> io::Result<Option<i32>> {
        self.done
            .recv_async()
            .await
            .map_err(|_| io::Error::other("terminal waiter lost"))?
    }
}

pub(crate) fn start(
    handover: &LiveHandover,
    size: Size,
    palette: Palette,
) -> io::Result<(Session, LiveProcess)> {
    handover
        .check()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid live handover"))?;
    let pair = rustix_openpty::openpty(None, Some(&size.window_size().to_winsize()))?;
    prepare(&pair.controller, true)?;
    prepare(&pair.user, false)?;
    // Keep a slave open through the final drain, as in Session::spawn.
    let slave = pair.user.try_clone()?;
    let mut command = command(handover, pair.user)?;
    let (to_view, events) = flume::unbounded();
    let to_pty = Arc::new(OnceLock::new());
    let shared = Arc::new(Mutex::new(Shared { palette, size }));
    let listener = Listener {
        to_view: to_view.clone(),
        to_pty: to_pty.clone(),
        shared: shared.clone(),
    };
    let term = Arc::new(FairMutex::new(Term::new(config(), &size, listener.clone())));
    let (exit, mut notify) = UnixStream::pair()?;
    let status = Arc::new(OnceLock::new());
    let pty = Pty {
        master: pair.controller.into(),
        exit,
        status: status.clone(),
        poll: Weak::new(),
    };
    let reader = EventLoop::new(term.clone(), listener, pty, true, false)?;
    let writer = Writer::Pty(reader.channel());
    let _ = to_pty.set(writer.clone());
    let (started, launch) = flume::bounded(1);
    let (complete, done) = flume::bounded(1);
    let pending = Pending::count();
    // Start both threads before creating the child. No fallible thread
    // creation can leave the caller owning an unreported running program.
    let reader = reader.spawn();
    std::thread::Builder::new()
        .name("term-live-wait".into())
        .spawn(move || {
            let result = command.spawn();
            drop(command);
            let mut child = match result {
                Ok(child) => child,
                Err(err) => {
                    let _ = started.send(Err(err));
                    // EOF on the notification socket also stops the reader.
                    return;
                }
            };
            let pid = child.id();
            let (stop, closing) = flume::bounded(1);
            let slot = register(pid, Action::Live(stop));
            if started.send(Ok((pid, slot.clone()))).is_err() {
                super::close(&slot);
            }
            let reaped = supervise(&mut child, &closing, || reader.is_finished());
            lock(&slot).take();
            if let Ok(code) = &reaped {
                let _ = status.set(*code);
            }
            let _ = notify.write_all(&[1]);
            let _ = complete.send(reaped.map(|s| s.code()));
            drop(pending);
            let _ = reader.join();
            drop(slave);
            let _ = to_view.send(Event::Exit);
        })?;
    let (pid, session) = launch
        .recv()
        .map_err(|_| io::Error::other("terminal launch lost"))??;
    Ok((
        Session {
            term,
            events,
            writer,
            shared,
            size,
            session,
        },
        LiveProcess { pid, done },
    ))
}

#[allow(unsafe_code)]
fn prepare(fd: &OwnedFd, nonblocking: bool) -> io::Result<()> {
    let fd = fd.as_raw_fd();
    // SAFETY: fd is owned and valid. These fcntl commands take integer arguments.
    unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        if nonblocking {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[allow(unsafe_code)]
fn command(h: &LiveHandover, slave: OwnedFd) -> io::Result<Command> {
    let program = CString::new(h.program.as_bytes())?;
    let args = std::iter::once(&h.program)
        .chain(&h.args)
        .map(|s| CString::new(s.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let env = h
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(SET)
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .map(|(k, v)| CString::new(format!("{k}={v}")))
        .collect::<Result<Vec<_>, _>>()?;
    let mut cmd = Command::new(&h.program);
    cmd.env_clear()
        .current_dir(&h.cwd)
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: only stack storage, prepared C strings and async-signal-safe
    // calls after fork. std has attached the slave on 0/1/2. execve (not
    // execvp) never interprets a bad executable as a shell script. Returning
    // Err reports the errno through Command's exec pipe and reaps the child.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            for sig in [
                libc::SIGCHLD,
                libc::SIGHUP,
                libc::SIGINT,
                libc::SIGQUIT,
                libc::SIGTERM,
                libc::SIGALRM,
                libc::SIGPIPE,
                libc::SIGTSTP,
                libc::SIGTTIN,
                libc::SIGTTOU,
                libc::SIGWINCH,
            ] {
                if libc::signal(sig, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
            }
            let mut mask = std::mem::zeroed();
            if libc::sigemptyset(&mut mask) < 0
                || libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut()) < 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut argv = [std::ptr::null(); MAX_ARGS + 2];
            let mut envp = [std::ptr::null(); MAX_ENV + SET.len() + 1];
            for (dst, src) in argv.iter_mut().zip(&args) {
                *dst = src.as_ptr();
            }
            for (dst, src) in envp.iter_mut().zip(&env) {
                *dst = src.as_ptr();
            }
            libc::execve(program.as_ptr(), argv.as_ptr(), envp.as_ptr());
            Err(io::Error::last_os_error())
        });
    }
    Ok(cmd)
}

/// Observe without reaping: the session leader's id stays reserved through
/// the last signal. A failed wait never licenses a signal to a numeric PID.
#[allow(unsafe_code)]
fn exited(pid: u32) -> io::Result<bool> {
    loop {
        // SAFETY: waitid writes to a valid zeroed siginfo_t. WEXITED yields
        // child information, with si_pid zero if there was no change.
        let err = unsafe {
            let mut info = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                pid,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
            {
                return Ok(info.si_pid() != 0);
            }
            io::Error::last_os_error()
        };
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn supervise(
    child: &mut Child,
    stop: &flume::Receiver<()>,
    reader_lost: impl Fn() -> bool,
) -> io::Result<ExitStatus> {
    let sid = child.id();
    while !exited(sid)? && !reader_lost() {
        if !matches!(
            stop.recv_timeout(POLL),
            Err(flume::RecvTimeoutError::Timeout)
        ) {
            break;
        }
    }
    // The leader's group is known even on systems refusing process scans.
    // Once the leader has exited, signal only groups with surviving members.
    let groups = || -> io::Result<_> {
        let mut groups = procs::groups(sid);
        if !exited(sid)? {
            groups.insert(sid);
        }
        Ok(groups)
    };
    let until = Instant::now() + GRACE;
    let first = groups()?;
    for &group in &first {
        let _ = send(sid, group, libc::SIGTERM);
    }
    if !first.is_empty() {
        loop {
            if Instant::now() >= until {
                for group in groups()? {
                    let _ = send(sid, group, libc::SIGKILL);
                }
                break;
            }
            if exited(sid)? && procs::groups(sid).is_empty() {
                break;
            }
            std::thread::sleep(POLL);
        }
    }
    child.wait()
}

/// Alacritty 0.26.0's Unix EventLoop uses tokens 0 (PTY) and 1 (child).
/// Only the reader owns these descriptors. Unregister on error/unwind too.
struct Pty {
    master: File,
    exit: UnixStream,
    status: Arc<OnceLock<ExitStatus>>,
    poll: Weak<Poller>,
}

const IO: usize = 0;
const EXIT: usize = 1;

#[allow(unsafe_code)]
impl EventedReadWrite for Pty {
    type Reader = File;
    type Writer = File;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        mut interest: Interest,
        mode: PollMode,
    ) -> io::Result<()> {
        self.poll = Arc::downgrade(poll);
        interest.key = IO;
        // SAFETY: neither descriptor is closed or replaced until deregistration
        // or Drop, including if the second registration fails.
        unsafe {
            poll.add_with_mode(&self.master, interest, mode)?;
            poll.add_with_mode(&self.exit, Interest::readable(EXIT), PollMode::Level)
        }
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        mut interest: Interest,
        mode: PollMode,
    ) -> io::Result<()> {
        interest.key = IO;
        poll.modify_with_mode(&self.master, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        poll.delete(&self.master)?;
        poll.delete(&self.exit)?;
        self.poll = Weak::new();
        Ok(())
    }

    fn reader(&mut self) -> &mut File {
        &mut self.master
    }
    fn writer(&mut self) -> &mut File {
        &mut self.master
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if let Some(poll) = self.poll.upgrade() {
            let _ = poll.delete(&self.master);
            let _ = poll.delete(&self.exit);
        }
    }
}

impl EventedPty for Pty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        Some(ChildEvent::Exited(self.status.get().copied()))
    }
}

impl OnResize for Pty {
    #[allow(unsafe_code)]
    fn on_resize(&mut self, size: WindowSize) {
        let win = size.to_winsize();
        // SAFETY: a valid PTY controller and pointer to the kernel's winsize.
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &win) };
    }
}
