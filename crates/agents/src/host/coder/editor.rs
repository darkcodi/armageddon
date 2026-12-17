//! Who a started job's editor was, recorded before it could run, and what
//! became of it. Never a name or a pid alone: the boot, the pid and the
//! kernel's start time of that pid together.

use std::{
    io,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::claude::group;

/// How long a killed group has to be gone before the job stays uncertain.
const KILLED: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);

/// The leader of the editor's process group, as observed right after spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Editor {
    pub boot: [u8; 16],
    pub pid: u32,
    /// Linux: clock ticks since boot. macOS: microseconds since 1970.
    pub started: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Another boot, or no process left of it.
    Gone,
    /// The same leader: same boot, pid and start time.
    Ours,
    /// The leader is gone but a group with its number lives. The kernel
    /// keeps no record of who formed a group, so our orphaned children (a
    /// server that outlived the editor) and a stranger's group that took the
    /// number after ours ended look the same. Never signalled: only a reboot
    /// proves it gone.
    Ambiguous,
}

impl Editor {
    pub fn observe(pid: u32) -> io::Result<Self> {
        Ok(Self {
            boot: boot()?,
            pid,
            started: started(pid)?.ok_or_else(|| io::Error::other("no such process"))?,
        })
    }

    pub fn seen(&self) -> io::Result<Seen> {
        if boot()? != self.boot {
            return Ok(Seen::Gone);
        }
        Ok(match started(self.pid)? {
            Some(t) if t == self.started => Seen::Ours,
            // A live stranger holds the pid. While any member of our group
            // lived, the kernel couldn't hand out its number as a pid.
            Some(_) => Seen::Gone,
            None if group::alive(self.pid) => Seen::Ambiguous,
            None => Seen::Gone,
        })
    }

    /// Blocking. SIGKILL our own group, then wait a bound for it to go.
    /// Only after `seen` said Ours. False while it is still there.
    pub fn kill(&self) -> bool {
        group::kill(self.pid);
        let until = Instant::now() + KILLED;
        while group::alive(self.pid) {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(POLL);
        }
        true
    }
}

fn uuid(text: &str) -> io::Result<[u8; 16]> {
    let hex: Vec<u8> = text.trim().bytes().filter(|b| *b != b'-').collect();
    let mut out = [0; 16];
    if hex.len() != 32 {
        return Err(io::Error::other("boot id"));
    }
    for (i, pair) in hex.chunks(2).enumerate() {
        let s = std::str::from_utf8(pair).map_err(io::Error::other)?;
        out[i] = u8::from_str_radix(s, 16).map_err(io::Error::other)?;
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
pub fn boot() -> io::Result<[u8; 16]> {
    uuid(&std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?)
}

/// Field 22 of /proc/PID/stat, read after the last ')' so a command name
/// with spaces or parentheses can't shift it. None: no such process.
#[cfg(target_os = "linux")]
pub fn started(pid: u32) -> io::Result<Option<u64>> {
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(start_field(&stat)?))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn start_field(stat: &str) -> io::Result<u64> {
    let (_, rest) = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("stat"))?;
    // rest starts at field 3 (state), so field 22 is the 20th.
    rest.split_ascii_whitespace()
        .nth(19)
        .and_then(|f| f.parse().ok())
        .ok_or_else(|| io::Error::other("stat"))
}

#[cfg(target_os = "macos")]
pub fn boot() -> io::Result<[u8; 16]> {
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: the name is NUL-terminated, buf and len describe a writable
    // buffer of that size, and no new value is set.
    #[allow(unsafe_code)]
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let text = std::str::from_utf8(&buf[..len.min(buf.len())])
        .map_err(io::Error::other)?
        .trim_end_matches('\0');
    uuid(text)
}

#[cfg(target_os = "macos")]
pub fn started(pid: u32) -> io::Result<Option<u64>> {
    let pid = libc::c_int::try_from(pid).map_err(io::Error::other)?;
    // SAFETY: proc_bsdinfo is plain data, zeroed is a valid value of it.
    #[allow(unsafe_code)]
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>())
        .map_err(io::Error::other)?;
    // SAFETY: the buffer is a proc_bsdinfo of exactly `size` bytes.
    #[allow(unsafe_code)]
    let n =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if n == size {
        return Ok(Some(
            info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        ));
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::ESRCH) {
        Ok(None)
    } else {
        Err(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_time_is_read_after_the_last_parenthesis() {
        let tail = "S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 424242 20 21";
        for comm in ["sleep", "a b", ") (", "x) S 9 9 9"] {
            assert_eq!(
                start_field(&format!("1234 ({comm}) {tail}")).unwrap(),
                424242
            );
        }
        assert!(start_field("1234 (sleep) S 1 2").is_err());
        assert!(start_field("no parenthesis").is_err());
    }

    #[test]
    fn this_process_is_ours_until_its_boot_or_start_differs() {
        let me = Editor::observe(std::process::id()).unwrap();
        assert_eq!(me.seen().unwrap(), Seen::Ours);
        let other = Editor {
            started: me.started + 1,
            ..me
        };
        assert_eq!(other.seen().unwrap(), Seen::Gone);
        let rebooted = Editor {
            boot: [0; 16],
            ..me
        };
        assert_eq!(rebooted.seen().unwrap(), Seen::Gone);
        assert!(uuid("0123456789abcdef0123456789ABCDEF").is_ok());
        assert!(uuid("01234567-89ab-cdef-0123-456789abcdef\n").is_ok());
        assert!(uuid("0123").is_err());
    }
}
