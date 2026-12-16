//! Who is on the other end of a local API connection (plan §3.3, S4), checked once, at accept.
//!
//! - **Linux:** `SO_PEERCRED` gives the uid and the pid at connect time. `SO_PEERPIDFD` gives a
//!   pidfd, so a pid reused while `/proc/<pid>/exe` is read is noticed. The link's target is
//!   compared with the app's path.
//! - **macOS:** `getpeereid` gives the uid, `LOCAL_PEERPID` the pid at connect time (not tokio's
//!   `peer_cred`, which reads the *effective* pid a process can set to another's), and
//!   `proc_pidpath` the path.
//!
//! Only the `armageddon` beside the daemon may `decide`. On Linux, a binary replaced since it
//! started (a reinstall) reads as its old path plus ` (deleted)`: that peer is told
//! `binary_changed`, and may decide again once it restarts. macOS has no such mark (`proc_pidpath`
//! on a replaced binary is unrun until a Mac runs it, S4), so there it is `not_the_app`.

use std::io;
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};

/// What the peer may do, by what it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The app beside the daemon: `decide` too.
    App,
    /// The app's binary, replaced since the process started.
    BinaryChanged,
    /// Anything else: `read` and `operate`.
    NotTheApp,
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub uid: u32,
    pub pid: i32,
    pub verdict: Verdict,
}

/// The app the daemon grants `decide` to: `armageddon` in the daemon's own folder, the folder
/// resolved once, at start (`realpath`), as the kernel reports a running binary's path.
pub fn app_beside_daemon() -> io::Result<PathBuf> {
    let me = std::env::current_exe()?;
    let dir = me
        .parent()
        .ok_or_else(|| io::Error::other("the daemon's path has no folder"))?;
    Ok(std::fs::canonicalize(dir)?.join("armageddon"))
}

/// The daemon's own uid: a peer with another is closed at accept.
pub fn my_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and can't fail.
    #[allow(unsafe_code)]
    unsafe {
        libc::geteuid()
    }
}

fn verdict(exe: Option<&str>, app: &Path) -> Verdict {
    let Some(exe) = exe else {
        return Verdict::NotTheApp;
    };
    if Path::new(exe) == app {
        return Verdict::App;
    }
    if cfg!(target_os = "linux")
        && exe
            .strip_suffix(" (deleted)")
            .is_some_and(|old| Path::new(old) == app)
    {
        return Verdict::BinaryChanged;
    }
    Verdict::NotTheApp
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn check(fd: RawFd, app: &Path) -> io::Result<Peer> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // SO_PEERPIDFD (Linux 6.5): not in libc yet; 77 on every architecture we build for.
    const SO_PEERPIDFD: libc::c_int = 77;

    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(size_of::<libc::ucred>()).unwrap_or(0);
    // SAFETY: `fd` is a socket the caller holds open for the call; `cred` and `len` are valid
    // for writes of the sizes given.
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

    let mut pidfd: libc::c_int = -1;
    let mut len = libc::socklen_t::try_from(size_of::<libc::c_int>()).unwrap_or(0);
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
    let pidfd = (rc == 0 && pidfd >= 0).then(|| {
        // SAFETY: the kernel just gave us this descriptor, and nothing else owns it.
        unsafe { OwnedFd::from_raw_fd(pidfd) }
    });

    let exe = std::fs::read_link(format!("/proc/{}/exe", cred.pid))
        .ok()
        .map(|p| p.to_string_lossy().into_owned());

    // A pidfd polls readable once its process has exited; the pid read above may then be
    // someone else's.
    let gone = pidfd.as_ref().is_some_and(|pidfd| {
        let mut p = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, and a zero timeout.
        let rc = unsafe { libc::poll(&mut p, 1, 0) };
        rc > 0 && (p.revents & libc::POLLIN) != 0
    });

    Ok(Peer {
        uid: cred.uid,
        pid: cred.pid,
        verdict: if gone {
            Verdict::NotTheApp
        } else {
            verdict(exe.as_deref(), app)
        },
    })
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn check(fd: RawFd, app: &Path) -> io::Result<Peer> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: `fd` is a socket the caller holds open; `uid` and `gid` are valid for writes.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }

    let mut pid: libc::pid_t = 0;
    let mut len = libc::socklen_t::try_from(size_of::<libc::pid_t>()).unwrap_or(0);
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

    let size = usize::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).unwrap_or(4096);
    let mut buf = vec![0u8; size];
    // SAFETY: `buf` is valid for `buf.len()` bytes, the size passed.
    let n = unsafe {
        libc::proc_pidpath(
            pid,
            buf.as_mut_ptr().cast(),
            u32::try_from(buf.len()).unwrap_or(0),
        )
    };
    let exe = usize::try_from(n).ok().filter(|&n| n > 0).map(|n| {
        buf.truncate(n);
        String::from_utf8_lossy(&buf).into_owned()
    });

    Ok(Peer {
        uid,
        pid,
        verdict: verdict(exe.as_deref(), app),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_app_s_own_path_decides() {
        let app = Path::new("/opt/armageddon/armageddon");
        assert_eq!(
            verdict(Some("/opt/armageddon/armageddon"), app),
            Verdict::App
        );
        let replaced = verdict(Some("/opt/armageddon/armageddon (deleted)"), app);
        if cfg!(target_os = "linux") {
            assert_eq!(replaced, Verdict::BinaryChanged);
        } else {
            assert_eq!(replaced, Verdict::NotTheApp);
        }
        for other in [
            Some("/opt/armageddon/armctl"),
            Some("/tmp/armageddon"),
            Some("/opt/armageddon/armageddon2"),
            Some("/opt/armageddon/other (deleted)"),
            None,
        ] {
            assert_eq!(verdict(other, app), Verdict::NotTheApp, "{other:?}");
        }
    }
}
