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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// The groups a caller started, to wait for before it removes what they wrote.
pub(crate) type Started = Arc<Mutex<Vec<u32>>>;

pub(crate) fn note(started: &Started, pgid: u32) {
    started
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(pgid);
}

/// Kills the group, if it is still there, when dropped.
pub(crate) struct KillOnDrop(pub Option<u32>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(p) = self.0
            && alive(p)
        {
            kill(p);
        }
    }
}

/// How long a killed group has to be gone before it is given up on.
const AFTER_KILL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);

/// Ends every group in `started`: SIGTERM, `grace` to end, then SIGKILL, and a wait for
/// each to be gone. Returns those still there after that.
pub(crate) async fn end_all(started: &Started, grace: Duration) -> Vec<u32> {
    let groups = started
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let live = |gs: &[u32]| gs.iter().copied().filter(|g| alive(*g)).collect::<Vec<_>>();
    let mut left = live(&groups);
    left.iter().for_each(|g| term(*g));
    let until = Instant::now() + grace;
    while !left.is_empty() && Instant::now() < until {
        tokio::time::sleep(POLL).await;
        left = live(&left);
    }
    left.iter().for_each(|g| kill(*g));
    let until = Instant::now() + AFTER_KILL;
    while !left.is_empty() && Instant::now() < until {
        tokio::time::sleep(POLL).await;
        left = live(&left);
    }
    left
}

/// [`end_all`] for a caller that can't wait asynchronously (a `Drop`): it blocks.
pub(crate) fn end_all_blocking(started: &Started, grace: Duration) -> Vec<u32> {
    let groups = started
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let live = |gs: &[u32]| gs.iter().copied().filter(|g| alive(*g)).collect::<Vec<_>>();
    let mut left = live(&groups);
    left.iter().for_each(|g| term(*g));
    let until = Instant::now() + grace;
    while !left.is_empty() && Instant::now() < until {
        std::thread::sleep(POLL);
        left = live(&left);
    }
    left.iter().for_each(|g| kill(*g));
    let until = Instant::now() + AFTER_KILL;
    while !left.is_empty() && Instant::now() < until {
        std::thread::sleep(POLL);
        left = live(&left);
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_group_that_ignores_term_is_killed_and_waited_for() {
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; sleep 60 & wait"])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pgid = child.id().unwrap();
        // Reaped as it ends, as a session's task does.
        let reaper = tokio::spawn(async move { child.wait().await });
        // Let the shell set its trap.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = Started::default();
        note(&started, pgid);
        let t = Instant::now();
        let left = end_all(&started, Duration::from_millis(300)).await;
        assert_eq!(left, Vec::<u32>::new());
        assert!(!alive(pgid));
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let _ = reaper.await;
    }
}
