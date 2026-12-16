// Same as daemon/src/supervisor/group.rs.
//! Signalling a `claude`'s whole process group, so its MCP server and hooks go with it.
//!
//! `claude` starts as the leader of a group of its own (`process_group(0)`), so its pgid
//! is its pid. A pgid can't be taken by a new process while any member of the group
//! lives, so `-pgid` never reaches a stranger while the group exists.
//!
//! A child that calls `setsid()` leaves the group and survives a stop. That is not handled
//! here.

use std::io;

/// Sends `sig` to every process in the group `pgid`.
#[allow(unsafe_code)]
pub fn signal(pgid: u32, sig: libc::c_int) -> io::Result<()> {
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

pub fn term(pgid: u32) {
    let _ = signal(pgid, libc::SIGTERM);
}

pub fn kill(pgid: u32) {
    let _ = signal(pgid, libc::SIGKILL);
}
