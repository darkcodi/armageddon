//! When a process started, as the OS keeps it, and in which boot: what tells a bridge the daemon
//! started from a stranger that took its pid later. The values mean nothing but themselves, and
//! are only compared, read the same way at spawn and at the next start.

use std::io;

/// The boot this machine runs in: what a start time counts from, so that a record of another
/// boot names nothing of this one (a daemon that died without its stop, by a power loss, say,
/// leaves its records across the reboot).
///
/// Linux: `/proc/sys/kernel/random/boot_id`, read once. A start time there counts ticks since
/// boot, so a process of a later boot can share a recorded one, pid and all.
#[cfg(target_os = "linux")]
pub fn boot_id() -> io::Result<String> {
    static BOOT: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    BOOT.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map(|id| id.trim().to_owned())
            .map_err(|e| format!("this boot's id can't be read: {e}"))
            .and_then(|id| {
                if id.is_empty() {
                    Err("this boot's id is empty".to_owned())
                } else {
                    Ok(id)
                }
            })
    })
    .clone()
    .map_err(io::Error::other)
}

/// macOS: a start time there is wall-clock time, in microseconds, which no process of a later
/// boot can share; every boot is the same one here.
#[cfg(target_os = "macos")]
pub fn boot_id() -> io::Result<String> {
    Ok("wall-clock".to_owned())
}

/// When process `pid` started. An error when it is gone, or can't be read.
#[cfg(target_os = "linux")]
pub fn start_time(pid: u32) -> io::Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    from_stat(&stat).ok_or_else(|| io::Error::other(format!("/proc/{pid}/stat can't be read")))
}

/// `starttime`, field 22 of `/proc/<pid>/stat`: in clock ticks since boot. The command, field
/// 2, is in parentheses and may hold anything, spaces and `)` among them, so the fields are
/// counted after its last `)`: `state` is the first of them, and `starttime` the 20th.
#[cfg(any(target_os = "linux", test))]
fn from_stat(stat: &str) -> Option<u64> {
    let (_, after) = stat.rsplit_once(')')?;
    after.split_ascii_whitespace().nth(19)?.parse().ok()
}

/// When process `pid` started, in microseconds since 1970: `proc_pidinfo`'s BSD info.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn start_time(pid: u32) -> io::Result<u64> {
    let pid = libc::c_int::try_from(pid).map_err(|_| io::Error::other("pid out of range"))?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>())
        .map_err(|_| io::Error::other("proc_bsdinfo's size"))?;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes, which proc_pidinfo fills
    // at most; it keeps no pointer past the call.
    let wrote = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<libc::c_void>(),
            size,
        )
    };
    if wrote != size {
        return Err(if wrote <= 0 {
            io::Error::last_os_error()
        } else {
            io::Error::other("proc_pidinfo gave part of a proc_bsdinfo")
        });
    }
    // SAFETY: proc_pidinfo wrote the whole struct (`wrote == size`), and it was zeroed first;
    // every field is a plain integer or byte array, valid for any bits.
    let info = unsafe { info.assume_init() };
    Ok(info
        .pbi_start_tvsec
        .saturating_mul(1_000_000)
        .saturating_add(info.pbi_start_tvusec))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_process_s_start_reads_the_same_twice_and_a_child_s_differs() {
        let me = std::process::id();
        let first = start_time(me).unwrap();
        assert_eq!(start_time(me).unwrap(), first);
        // Linux counts in 10 ms ticks: a child started in this test's first tick would share
        // it.
        std::thread::sleep(std::time::Duration::from_millis(30));
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let theirs = start_time(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_ne!(theirs.unwrap(), first);
        // Reaped, it is gone.
        assert!(start_time(child.id()).is_err());
    }

    #[test]
    fn this_boot_has_one_id() {
        let id = boot_id().unwrap();
        assert!(!id.is_empty());
        assert_eq!(boot_id().unwrap(), id);
    }

    #[test]
    fn the_start_is_counted_after_the_command_s_last_parenthesis() {
        let fields = |command: &str| {
            format!(
                "4242 ({command}) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 \
                 987654 12345678 100 18446744073709551615"
            )
        };
        assert_eq!(from_stat(&fields("sleep")), Some(987_654));
        assert_eq!(from_stat(&fields("a) b ) c")), Some(987_654));
        assert_eq!(from_stat("4242 (cut"), None);
    }
}
