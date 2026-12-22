//! A crash leaves the bridges running. They hold their folders, so no new copy can start. Every
//! bridge that starts is written down, and the next start ends the ones that still run.
use armageddon_agents::mcp::endpoint;
use rustix::process::{Pid, Signal, getpgid, kill_process_group, test_kill_process_group};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File, Metadata, TryLockError},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Child,
    thread,
    time::{Duration, Instant},
};

/// What a bridge gets to finish its work (SPEC §7.2).
pub(super) const GRACE: Duration = Duration::from_secs(10);

/// The number alone may be another process's by now. Its start tells them apart.
#[derive(Serialize, Deserialize)]
pub(super) struct Process {
    pid: i32,
    start: u64,
    boot: String,
    /// Where this belongs. A copy of the profile holds it too, but not the bridge.
    /// No `PathBuf`, because that can only be written down if it is valid text.
    record: OsString,
}

// Beside the bridges' own folders, which are theirs to write.
fn records(bridges: &Path) -> io::Result<PathBuf> {
    let profile = bridges.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = profile.canonicalize()?.join("processes");
    if dir.is_symlink() {
        return Err(io::Error::other("Linked process folder"));
    }
    Ok(dir)
}

/// Call this with a bridge that leads a process group of its own.
pub(super) fn record(bridges: &Path, bridge: &str, child: &Child) -> io::Result<()> {
    let dir = records(bridges)?;
    let pid = Pid::from_child(child).as_raw_pid();
    let process = Process {
        pid,
        start: started(pid)?,
        boot: boot()?,
        record: dir.join(bridge).into(),
    };
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &process)?;
    file.persist(&process.record)?;
    Ok(())
}

/// The bridges that still run. All other records go: nothing proves whose the number is now.
/// `own` names the folders of the bridges that this start is going to run.
pub(super) fn find<'a>(bridges: &Path, own: impl IntoIterator<Item = &'a str>) -> Vec<Process> {
    let files = records(bridges).and_then(fs::read_dir);
    let mut left: Vec<_> = files
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| {
            let process = read(file.path());
            if process.is_none() {
                let _ = fs::remove_file(file.path());
            }
            process
        })
        .collect();
    for name in own {
        let holder = holder(bridges, name);
        left.extend(holder.filter(|p| left.iter().all(|known| known.pid != p.pid)));
    }
    left
}
/// Earlier builds wrote nothing down. A bridge made with the SDK holds the lock of its folder for
/// as long as it lives, and its number is in there.
fn holder(bridges: &Path, name: &str) -> Option<Process> {
    let folder = bridges.join(name);
    // A link can lead to a bridge of another profile, whose app is running.
    if bridges.is_symlink() || folder.is_symlink() {
        return None;
    }
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(folder.join("lock"))
        .ok()?;
    let Err(TryLockError::WouldBlock) = lock.try_lock_shared() else {
        return None;
    };
    let mut text = String::new();
    (&lock).take(32).read_to_string(&mut text).ok()?;
    let pid = text.trim().parse().ok().filter(|pid| *pid > 1)?;
    let start = started(pid).ok()?;
    let ours = holds(pid, start, &lock.metadata().ok()?)
        && Pid::from_raw(pid).is_some_and(|p| getpgid(Some(p)) == Ok(p));
    ours.then_some(Process {
        pid,
        start,
        boot: boot().ok()?,
        record: records(bridges).ok()?.join(name).into(),
    })
}
/// Whether the holder itself has this number, and not another process by now.
#[cfg(target_os = "linux")]
fn holds(pid: i32, _: u64, lock: &Metadata) -> bool {
    let files = fs::read_dir(format!("/proc/{pid}/fd"));
    let mut files = files.into_iter().flatten().flatten();
    let is_lock = |m: Metadata| (m.dev(), m.ino()) == (lock.dev(), lock.ino());
    files.any(|file| fs::metadata(file.path()).is_ok_and(is_lock))
}
/// Whoever had the number when it was written down has it for life.
#[cfg(target_os = "macos")]
fn holds(_: i32, start: u64, lock: &Metadata) -> bool {
    u64::try_from(lock.mtime()).is_ok_and(|written| start / 1_000_000 <= written)
}
fn read(record: PathBuf) -> Option<Process> {
    let mut text = vec![];
    let file = File::open(&record).ok()?;
    // Each byte of a path takes up to four here.
    file.take(32 * 1024).read_to_end(&mut text).ok()?;
    let process = serde_json::from_slice::<Process>(&text).ok()?;
    let ours = process.pid > 1
        && process.record == record
        && boot().is_ok_and(|boot| boot == process.boot)
        && started(process.pid).is_ok_and(|start| start == process.start);
    ours.then_some(process)
}

/// Asks them to stop, and makes the rest after `grace`.
pub(super) fn end(mut left: Vec<Process>, grace: Duration) {
    for (signal, limit) in [
        (Signal::TERM, grace),
        (Signal::KILL, Duration::from_secs(5)),
    ] {
        for p in left.iter().filter(|p| p.runs()) {
            let _ = Pid::from_raw(p.pid).map(|group| kill_process_group(group, signal));
        }
        let end = Instant::now() + limit;
        while !left.is_empty() && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
            left.retain(|p| p.runs() || p.forget());
        }
    }
    for p in left {
        p.forget();
    }
}
impl Process {
    fn forget(&self) -> bool {
        let _ = fs::remove_file(&self.record);
        false
    }
    /// Whether the bridge or anything it started is still there. As long as a group has a member,
    /// nobody else gets its number.
    fn runs(&self) -> bool {
        match started(self.pid) {
            Ok(start) => start == self.start,
            Err(_) => Pid::from_raw(self.pid).is_some_and(|p| test_kill_process_group(p).is_ok()),
        }
    }
}

/// On Linux a start counts from the boot, so it means nothing in another one.
#[cfg(target_os = "linux")]
fn boot() -> io::Result<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Some(id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}
/// On macOS it is a time of day.
#[cfg(target_os = "macos")]
fn boot() -> io::Result<String> {
    Ok("any".into())
}

/// When a process started. An error when it has ended, even if nobody has asked for its status.
pub(super) fn started(pid: i32) -> io::Result<u64> {
    let process = u32::try_from(pid).ok().and_then(endpoint::process);
    let runs = process.filter(|p| !p.ended);
    runs.map(|p| p.start)
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}
