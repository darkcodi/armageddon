//! The process groups of a session, read from the system, never from `ps`.
//!
//! What can't be read (a process gone mid-read, a field that doesn't parse, a call refused) is
//! passed over, never guessed. A zombie counts as gone: it can't be signalled, and a session of
//! zombies alone is empty. The caller adds what it knows for a fact (the program's own group).

use std::collections::BTreeSet;

/// The groups with a live member in the session `sid`, as far as the system lets them be read.
pub(crate) fn groups(sid: u32) -> BTreeSet<u32> {
    // A scan that reads nothing, as a refused one would.
    #[cfg(test)]
    if super::lock(&super::tests::BLIND).contains(&sid) {
        return BTreeSet::new();
    }
    read(sid)
}

/// The groups with a live member in the session `sid`.
#[cfg(target_os = "linux")]
fn read(sid: u32) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        // Bytes: a process names itself (`comm`) with anything, UTF-8 or not.
        let Ok(stat) = std::fs::read(format!("/proc/{pid}/stat")) else {
            continue;
        };
        if let Some(ids) = stat_ids(&stat)
            && ids.session == sid
            && !ids.zombie
        {
            out.insert(ids.group);
        }
    }
    out
}

/// The groups with a live member in the session `sid`: each pid `proc_listallpids` gives, with
/// `getsid` and `getpgid`, which fail on a zombie, a process gone, or one we may not read.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn read(sid: u32) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    let Ok(want) = libc::pid_t::try_from(sid) else {
        return out;
    };
    // SAFETY: a null buffer of size 0 asks only for the number of pids; nothing is written.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return out;
    };
    // Room for processes started since the count.
    let mut pids: Vec<libc::pid_t> = vec![0; count + 64];
    let Ok(bytes) = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())) else {
        return out;
    };
    // SAFETY: `pids` holds `bytes` bytes, and the call writes at most `bytes` into it.
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    let Ok(got) = usize::try_from(got) else {
        return out;
    };
    for &pid in pids.iter().take(got.min(pids.len())) {
        if pid <= 0 {
            continue;
        }
        // SAFETY: getsid and getpgid take a pid by value and touch no memory of ours.
        let (session, group) = unsafe { (libc::getsid(pid), libc::getpgid(pid)) };
        if session == want
            && let Ok(group) = u32::try_from(group)
            && group > 0
        {
            out.insert(group);
        }
    }
    out
}

/// Elsewhere nothing is read: the caller's own knowledge stands alone.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read(_sid: u32) -> BTreeSet<u32> {
    BTreeSet::new()
}

/// What a process's `/proc/PID/stat` says of it here.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ids {
    pub(crate) group: u32,
    pub(crate) session: u32,
    /// A zombie (`Z`) or dead (`X`) process.
    pub(crate) zombie: bool,
}

/// Reads `pid (comm) state ppid pgrp session …`. `comm` may hold spaces and parentheses, so
/// the fields are read after its last `)`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn stat_ids(stat: &[u8]) -> Option<Ids> {
    let close = stat.iter().rposition(|b| *b == b')')?;
    let rest = std::str::from_utf8(stat.get(close + 1..)?).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?;
    let _parent = fields.next()?;
    let group = fields.next()?.parse().ok()?;
    let session = fields.next()?.parse().ok()?;
    Some(Ids {
        group,
        session,
        zombie: matches!(state, "Z" | "X"),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn stat_is_read_after_the_last_parenthesis() {
        let ids = |s: &[u8]| stat_ids(s);
        assert_eq!(
            ids(b"42 (sleep) S 1 40 30 34816 40 4194304"),
            Some(Ids {
                group: 40,
                session: 30,
                zombie: false
            })
        );
        // A name that looks like fields.
        assert_eq!(
            ids(b"42 (a) S 1 7 7 (b) R 9 40 30 0 0"),
            Some(Ids {
                group: 40,
                session: 30,
                zombie: false
            })
        );
        // A name that isn't UTF-8.
        assert_eq!(
            ids(b"42 (\xff\xfe) Z 1 40 30 0").map(|i| (i.group, i.zombie)),
            Some((40, true))
        );
        assert_eq!(ids(b"42 (x) X 1 40 30 0").map(|i| i.zombie), Some(true));
        for bad in [
            &b""[..],
            b"42 sleep S 1 40 30",
            b"42 (sleep) S 1 40",
            b"42 (sleep) S 1 forty 30",
            b"42 (sleep) S 1 40 -3",
        ] {
            assert_eq!(ids(bad), None, "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn our_own_session_holds_our_group_and_an_unused_one_nothing() {
        // SAFETY: getsid and getpgid take a pid by value and touch no memory of ours.
        #[allow(unsafe_code)]
        let (sid, group) = unsafe { (libc::getsid(0), libc::getpgid(0)) };
        let (sid, group) = (u32::try_from(sid).unwrap(), u32::try_from(group).unwrap());
        assert!(groups(sid).contains(&group));
        // Above Linux's largest pid_max (2^22) and macOS's (99998): no process has it.
        assert!(groups(4_194_305).is_empty());
    }
}
