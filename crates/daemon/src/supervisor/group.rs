//! Signalling a bridge's whole process group, so its children go with it.
//!
//! A bridge starts as the leader of a group of its own (`process_group(0)`), so its
//! pgid is its pid. A pgid can't be taken by a new process while any member of the
//! group lives, so `-pgid` never reaches a stranger while the group exists. Once the
//! group is empty, nothing more is sent to it.
//!
//! A child that calls `setsid()` leaves the group and survives a stop. That is not
//! handled here; under systemd the unit's cgroup catches it (`KillMode=mixed`).

use std::io;
use std::time::Duration;

use tokio::process::Child;
use tokio::time::{Instant, sleep, timeout_at};

/// How often an emptying group is looked at once its leader has exited. Nothing
/// reports a group emptying, and the grace period bounds the looking.
const POLL: Duration = Duration::from_millis(50);

/// Sends `sig` to every process in the group `pgid`.
#[allow(unsafe_code)]
fn signal(pgid: u32, sig: libc::c_int) -> io::Result<()> {
    let pgid = libc::pid_t::try_from(pgid).map_err(|_| io::Error::other("pgid out of range"))?;
    if pgid <= 1 {
        // -1 would mean every process we may signal, and 0 our own group.
        return Err(io::Error::other("refusing to signal pgid ≤ 1"));
    }
    // SAFETY: kill(2) takes no pointers and has no memory-safety preconditions. A
    // negative pid names a process group; pgid > 1 was checked above.
    let rc = unsafe { libc::kill(-pgid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether any process is left in the group (zombies count until reaped).
pub fn alive(pgid: u32) -> bool {
    match signal(pgid, 0) {
        Ok(()) => true,
        Err(e) => e.raw_os_error() != Some(libc::ESRCH),
    }
}

/// SIGTERM to the group; SIGKILL to whatever is left of it at `grace`. Returns once
/// the leader is reaped and the group is empty, or SIGKILL has been sent, with whether
/// it was.
pub async fn terminate(
    pgid: u32,
    leader: &mut Child,
    grace: Duration,
) -> (io::Result<std::process::ExitStatus>, bool) {
    let deadline = Instant::now() + grace;
    let _ = signal(pgid, libc::SIGTERM);
    let status = match timeout_at(deadline, leader.wait()).await {
        Ok(status) => status,
        Err(_) => {
            let _ = signal(pgid, libc::SIGKILL);
            return (leader.wait().await, true);
        }
    };
    let killed = drain(pgid, deadline).await;
    (status, killed)
}

/// For a group whose leader has already exited: SIGTERM to what is left, SIGKILL at
/// `grace`.
pub async fn clear(pgid: u32, grace: Duration) {
    if !alive(pgid) {
        return;
    }
    let _ = signal(pgid, libc::SIGTERM);
    let _ = drain(pgid, Instant::now() + grace).await;
}

/// Waits for the group to empty, and SIGKILLs it at `deadline`: whether it did.
async fn drain(pgid: u32, deadline: Instant) -> bool {
    while alive(pgid) {
        if Instant::now() >= deadline {
            let _ = signal(pgid, libc::SIGKILL);
            return true;
        }
        sleep(POLL).await;
    }
    false
}
