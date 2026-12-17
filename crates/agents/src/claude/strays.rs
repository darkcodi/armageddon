//! A net for one race, on Linux. Claude Code wires each Bash sandbox to die
//! with claude (measured on 2.1.351: `sh` waiting on its gate fd, then
//! `bwrap --die-with-parent`, then a PID namespace whose end ends every
//! process in it, `setsid` ones included), but nothing orders those deaths
//! before the end of claude's own group. So a Coder's claude carries a
//! variable of its own, and the run's end also waits until no process
//! carries it. A process can clear its environment, so this is a net, not a
//! proof; whatever it misses, the commit still holds only the reviewed bytes.
//!
//! Other processes' environments hold the person's secrets. Only processes
//! of our own uid, started at or after the run's leader, are read, and only
//! for the one exact entry. Nothing else is kept or logged.

use std::io;

/// The variable every Coder's claude gets, with a nonce of its run.
pub(crate) const VAR: &str = "ARMAGEDDON_CODER_RUN";

pub(crate) struct Mark {
    /// `VAR=<nonce>`, as environ holds it.
    entry: Vec<u8>,
    /// The leader's start time, in the kernel's ticks since boot.
    since: u64,
}

impl Mark {
    /// A fresh nonce: the value of [`VAR`] for one run.
    pub(crate) fn nonce() -> io::Result<String> {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(b.iter().map(|x| format!("{x:02x}")).collect())
    }

    /// Anchored on the leader just started: only processes that started at
    /// or after it can be the run's.
    pub(crate) fn new(nonce: &str, leader: u32) -> io::Result<Self> {
        Ok(Self {
            entry: format!("{VAR}={nonce}").into_bytes(),
            since: since(leader)?,
        })
    }

    /// Whether a process of ours still carries the run's entry. Blocking:
    /// one pass over /proc.
    #[cfg(target_os = "linux")]
    pub(crate) fn carried(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(dir) = std::fs::read_dir("/proc") else {
            // Can't look: count it as carried, so the end stays unproven.
            return true;
        };
        // SAFETY: geteuid has no preconditions and can't fail.
        #[allow(unsafe_code)]
        let uid = unsafe { libc::geteuid() };
        for entry in dir.flatten() {
            if !entry
                .file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
            {
                continue;
            }
            let base = entry.path();
            // The stat first: a process started before the run is never read.
            let Ok(stat) = std::fs::read_to_string(base.join("stat")) else {
                continue;
            };
            match crate::host::coder::start_field(&stat) {
                Ok(t) if t >= self.since => {}
                _ => continue,
            }
            if !std::fs::metadata(&base).is_ok_and(|m| m.uid() == uid) {
                continue;
            }
            let Ok(environ) = std::fs::read(base.join("environ")) else {
                continue;
            };
            if environ.split(|b| *b == 0).any(|e| e == self.entry) {
                return true;
            }
        }
        false
    }

    /// No /proc environ to read: the group and its session are all there is.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn carried(&self) -> bool {
        let _ = (&self.entry, self.since);
        false
    }
}

#[cfg(target_os = "linux")]
fn since(leader: u32) -> io::Result<u64> {
    crate::host::coder::start_field(&std::fs::read_to_string(format!("/proc/{leader}/stat"))?)
}

#[cfg(not(target_os = "linux"))]
fn since(_: u32) -> io::Result<u64> {
    Ok(0)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Child, Command};
    use std::time::Duration;

    struct Kids(Vec<Child>);
    impl Drop for Kids {
        fn drop(&mut self) {
            for c in &mut self.0 {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    fn sleeper(env: Option<&str>) -> std::io::Result<Child> {
        let mut c = Command::new("/bin/sleep");
        c.arg("30").env_clear();
        if let Some(nonce) = env {
            c.env(VAR, nonce);
        }
        c.spawn()
    }

    #[test]
    fn only_processes_started_with_or_after_the_run_and_carrying_its_exact_entry_count() {
        let nonce = Mark::nonce().unwrap();
        assert!(nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        let mut kids = Kids(vec![sleeper(Some(&nonce)).unwrap()]);
        // The kernel counts start times in ticks (10 ms at 100 Hz).
        std::thread::sleep(Duration::from_millis(60));
        kids.0.push(sleeper(None).unwrap());
        let mark = Mark::new(&nonce, kids.0[1].id()).unwrap();
        assert!(!mark.carried(), "an older carrier is never read");
        kids.0.push(sleeper(Some(&format!("{nonce}0"))).unwrap());
        kids.0.push(sleeper(nonce.get(..31)).unwrap());
        assert!(!mark.carried(), "only the exact entry");
        kids.0.push(sleeper(Some(&nonce)).unwrap());
        assert!(mark.carried());
        let last = kids.0.pop().unwrap();
        drop(Kids(vec![last]));
        assert!(!mark.carried());
    }
}
