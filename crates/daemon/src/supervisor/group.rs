//! Signalling a bridge's whole process group, so its children go with it.
//!
//! A bridge starts as the leader of a group of its own (`process_group(0)`), so its
//! pgid is its pid. A pgid can't be taken by a new process while any member of the
//! group lives, so `-pgid` never reaches a stranger while the group exists. Once the
//! group is empty, nothing more is sent to it.
//!
//! A child that calls `setsid()` leaves the group and survives a stop. That is not
//! handled here; under systemd the unit's cgroup catches it (`KillMode=mixed`).
//!
//! [`end`] ends a group an earlier run of the daemon left: no child of ours, so nothing here
//! reaps it, and its new parent does.

use std::io;
use std::time::Duration;

use tokio::process::Child;
use tokio::time::{Instant, sleep, timeout_at};

/// How often an emptying group is looked at once its leader has exited. Nothing
/// reports a group emptying, and the grace period bounds the looking.
const POLL: Duration = Duration::from_millis(50);

/// How long [`end`] waits, after SIGKILL, for a group that isn't our child to be reaped by its
/// own parent.
const REAPED_WITHIN: Duration = Duration::from_secs(5);

/// Sends `sig` to every process in the group `pgid`.
fn signal(pgid: u32, sig: libc::c_int) -> io::Result<()> {
    kill(pgid, true, sig)
}

/// Sends `sig` to process `pid` alone.
fn signal_pid(pid: u32, sig: libc::c_int) -> io::Result<()> {
    kill(pid, false, sig)
}

#[allow(unsafe_code)]
fn kill(id: u32, group: bool, sig: libc::c_int) -> io::Result<()> {
    let id = libc::pid_t::try_from(id).map_err(|_| io::Error::other("pid out of range"))?;
    if id <= 1 {
        // -1 would mean every process we may signal, 0 our own group, and 1 init.
        return Err(io::Error::other("refusing to signal a pid or pgid ≤ 1"));
    }
    let target = if group { -id } else { id };
    // SAFETY: kill(2) takes no pointers and has no memory-safety preconditions. A
    // negative pid names a process group; id > 1 was checked above.
    let rc = unsafe { libc::kill(target, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn lives(sent: io::Result<()>) -> bool {
    match sent {
        Ok(()) => true,
        Err(e) => e.raw_os_error() != Some(libc::ESRCH),
    }
}

/// Whether any process is left in the group (zombies count until reaped).
pub fn alive(pgid: u32) -> bool {
    lives(signal(pgid, 0))
}

/// Ends a group an earlier run of the daemon left, led by `pid`, as a stop does: SIGTERM to
/// the group and to `pid` (in case it left its group), SIGKILL to both at `grace`. Returns
/// once both are gone, or [`REAPED_WITHIN`] after SIGKILL, with whether anything was left.
pub async fn end(pid: u32, grace: Duration) -> bool {
    let gone = || !alive(pid) && !lives(signal_pid(pid, 0));
    let _ = signal(pid, libc::SIGTERM);
    let _ = signal_pid(pid, libc::SIGTERM);
    let deadline = Instant::now() + grace;
    while !gone() {
        if Instant::now() >= deadline {
            let _ = signal(pid, libc::SIGKILL);
            let _ = signal_pid(pid, libc::SIGKILL);
            let reaped = Instant::now() + REAPED_WITHIN;
            while !gone() {
                if Instant::now() >= reaped {
                    return true;
                }
                sleep(POLL).await;
            }
            return false;
        }
        sleep(POLL).await;
    }
    false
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
