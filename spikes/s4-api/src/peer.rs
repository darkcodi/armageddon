//! Who is on the other end of an API connection.
//!
//! Linux: `SO_PEERCRED` (uid, pid at connect time), `SO_PEERPIDFD` to notice the pid
//! being reused while we look, then `/proc/<pid>/exe`.
//! macOS: `getpeereid` (uid), `LOCAL_PEERPID` (pid at connect time), then `proc_pidpath`.
//! (Not tokio's `peer_cred`: on macOS it reads `LOCAL_PEEREPID`, the *effective* pid,
//! which a process can set to another's when it delegates.)
//!
//! The expected binaries are the daemon's siblings: `armageddon` and `armctl` next to
//! `current_exe()`. A peer is compared with them two ways, by path and by (dev, inode),
//! so the spike can show where the two disagree.

use std::fs;
use std::io;
use std::os::fd::RawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    App,
    Armctl,
    Other,
}

#[derive(Debug, Clone)]
pub struct Binary {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

impl Binary {
    pub fn at(path: PathBuf) -> io::Result<Self> {
        let m = fs::metadata(&path)?;
        Ok(Self {
            path,
            dev: m.dev(),
            ino: m.ino(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Expected {
    pub app: Option<Binary>,
    pub armctl: Option<Binary>,
}

impl Expected {
    /// `armageddon` and `armctl` beside the running daemon.
    pub fn siblings() -> io::Result<Self> {
        let me = std::env::current_exe()?;
        let dir = me.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok(Self {
            app: Binary::at(dir.join("armageddon")).ok(),
            armctl: Binary::at(dir.join("armctl")).ok(),
        })
    }
}

/// What the daemon found out about a peer.
#[derive(Debug, Clone, Serialize)]
pub struct Peer {
    pub uid: u32,
    pub pid: i32,
    /// The executable's path as the kernel reports it; `None` if unreadable.
    pub exe: Option<String>,
    /// Errno text if the executable couldn't be read.
    pub exe_error: Option<String>,
    pub by_path: Kind,
    pub by_inode: Kind,
    /// Linux only: loader variables in the process's initial environment.
    pub loader_env: Vec<String>,
    /// Linux only: the process had exited by the time we finished looking.
    pub gone: bool,
    /// Nanoseconds the whole check took.
    pub cost_ns: u64,
}

impl Peer {
    /// The rule the spike recommends (see the plan's S4 answer).
    pub fn kind(&self) -> Kind {
        if self.gone {
            return Kind::Other;
        }
        self.by_path
    }
}

fn classify_path(exe: &str, e: &Expected) -> Kind {
    let p = Path::new(exe);
    if e.app.as_ref().is_some_and(|b| b.path == p) {
        Kind::App
    } else if e.armctl.as_ref().is_some_and(|b| b.path == p) {
        Kind::Armctl
    } else {
        Kind::Other
    }
}

fn classify_inode(dev: u64, ino: u64, e: &Expected) -> Kind {
    let is = |b: &Option<Binary>| b.as_ref().is_some_and(|b| b.dev == dev && b.ino == ino);
    if is(&e.app) {
        Kind::App
    } else if is(&e.armctl) {
        Kind::Armctl
    } else {
        Kind::Other
    }
}

#[cfg(target_os = "linux")]
pub fn check(fd: RawFd, expected: &Expected) -> io::Result<Peer> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let start = std::time::Instant::now();

    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `fd` is a socket we own for the duration of the call; `cred` and `len`
    // are valid for writes of the sizes given.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }

    // SO_PEERPIDFD (Linux 6.5): a pidfd for the peer, so a pid reused while we read
    // /proc is noticed. Not in libc yet; 77 on every architecture we build for.
    const SO_PEERPIDFD: libc::c_int = 77;
    let mut pidfd: libc::c_int = -1;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: as above; `pidfd` is valid for a c_int write.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            SO_PEERPIDFD,
            (&raw mut pidfd).cast(),
            &mut len,
        )
    };
    let pidfd = if rc == 0 && pidfd >= 0 {
        // SAFETY: the kernel just gave us this descriptor; nothing else owns it.
        Some(unsafe { OwnedFd::from_raw_fd(pidfd) })
    } else {
        None
    };

    let proc_exe = format!("/proc/{}/exe", cred.pid);
    let (exe, exe_error) = match fs::read_link(&proc_exe) {
        Ok(p) => (Some(p.to_string_lossy().into_owned()), None),
        Err(e) => (None, Some(e.to_string())),
    };
    // stat through the magic link: the inode the process runs, even if deleted.
    let by_inode = match fs::metadata(&proc_exe) {
        Ok(m) => classify_inode(m.dev(), m.ino(), expected),
        Err(_) => Kind::Other,
    };
    let by_path = exe
        .as_deref()
        .map_or(Kind::Other, |p| classify_path(p, expected));

    let loader_env = match fs::read(format!("/proc/{}/environ", cred.pid)) {
        Ok(env) => env
            .split(|&b| b == 0)
            .filter_map(|kv| {
                let name = kv.split(|&b| b == b'=').next()?;
                let name = std::str::from_utf8(name).ok()?;
                matches!(name, "LD_PRELOAD" | "LD_AUDIT" | "LD_LIBRARY_PATH")
                    .then(|| name.to_owned())
            })
            .collect(),
        Err(_) => Vec::new(),
    };

    // A pidfd polls readable once its process has exited. If it has, the pid we read
    // /proc for may already belong to someone else.
    let gone = match &pidfd {
        Some(pfd) => {
            use std::os::fd::AsRawFd;
            let mut p = libc::pollfd {
                fd: pfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, zero timeout.
            let rc = unsafe { libc::poll(&mut p, 1, 0) };
            rc > 0 && (p.revents & libc::POLLIN) != 0
        }
        None => false,
    };

    Ok(Peer {
        uid: cred.uid,
        pid: cred.pid,
        exe,
        exe_error,
        by_path,
        by_inode,
        loader_env,
        gone,
        cost_ns: u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX),
    })
}

#[cfg(target_os = "macos")]
pub fn check(fd: RawFd, expected: &Expected) -> io::Result<Peer> {
    let start = std::time::Instant::now();

    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: `fd` is a socket we own; `uid` and `gid` are valid for writes.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }

    let mut pid: libc::pid_t = 0;
    let mut len = size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: as above; `pid` is valid for a pid_t write.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }

    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is valid for `buf.len()` bytes, which is the size we pass.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    let (exe, exe_error) = if n > 0 {
        buf.truncate(n as usize);
        (Some(String::from_utf8_lossy(&buf).into_owned()), None)
    } else {
        (None, Some(io::Error::last_os_error().to_string()))
    };
    let by_path = exe
        .as_deref()
        .map_or(Kind::Other, |p| classify_path(p, expected));
    // macOS has no /proc/<pid>/exe to stat through: this stats whatever is at the
    // path *now*, which after a reinstall is the new file, not the one running.
    let by_inode = match exe.as_deref().map(fs::metadata) {
        Some(Ok(m)) => classify_inode(m.dev(), m.ino(), expected),
        _ => Kind::Other,
    };

    Ok(Peer {
        uid,
        pid,
        exe,
        exe_error,
        by_path,
        by_inode,
        loader_env: Vec::new(),
        gone: false,
        cost_ns: u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX),
    })
}
