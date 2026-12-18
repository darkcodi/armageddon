//! The bridge holds its state folder (SPEC §7.2): an exclusive `flock` on `<dir>/lock`, kept for
//! the bridge's life, with its pid in the file for the words of a copy that finds it held. The
//! kernel lets it go however the process ends, so it is never stale.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// The lock's file in the state folder.
pub const LOCK_FILE: &str = "lock";

/// The most of the lock's file a copy that finds it held reads: a pid and a line break.
const MAX_LOCK_BYTES: u64 = 32;

/// The state folder, held. Dropping it lets the folder go.
#[derive(Debug)]
pub struct StateLock {
    _file: File,
}

/// Why the folder couldn't be held.
#[derive(Debug)]
pub enum LockError {
    /// Another process holds it: the pid its file names, when it can be read.
    Held {
        holder: Option<u32>,
    },
    Io(io::Error),
}

impl StateLock {
    /// Holds `dir`, or says who does. It opens the lock's file without truncating it, so a
    /// copy that finds the folder held changes nothing in it.
    pub fn take(dir: &Path) -> Result<Self, LockError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join(LOCK_FILE))
            .map_err(LockError::Io)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(LockError::Held {
                    holder: holder_in(&mut file),
                });
            }
            Err(TryLockError::Error(e)) => return Err(LockError::Io(e)),
        }
        let pid = format!("{}\n", std::process::id());
        file.set_len(0)
            .and_then(|()| file.rewind())
            .and_then(|()| file.write_all(pid.as_bytes()))
            .and_then(|()| file.sync_data())
            .map_err(LockError::Io)?;
        Ok(Self { _file: file })
    }
}

/// The pid the lock's file names: its first [`MAX_LOCK_BYTES`], trimmed. None when it names
/// none: empty, or the holder is between its lock and its write.
fn holder_in(file: &mut File) -> Option<u32> {
    let mut text = String::new();
    file.take(MAX_LOCK_BYTES).read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_held_folder_names_its_holder_and_is_left_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let held = StateLock::take(dir.path()).unwrap();
        let file = dir.path().join(LOCK_FILE);
        let written = std::fs::read(&file).unwrap();
        assert_eq!(written, format!("{}\n", std::process::id()).into_bytes());
        // A second open of the file is a second holder, in this process as in another.
        match StateLock::take(dir.path()) {
            Err(LockError::Held { holder }) => assert_eq!(holder, Some(std::process::id())),
            other => panic!("{other:?}"),
        }
        assert_eq!(std::fs::read(&file).unwrap(), written);
        drop(held);
        let _again = StateLock::take(dir.path()).unwrap();
    }

    #[test]
    fn a_holder_whose_file_names_no_pid_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(LOCK_FILE);
        for text in ["", "not a pid", &"9".repeat(200)] {
            std::fs::write(&file, text).unwrap();
            let held = File::open(&file).unwrap();
            held.try_lock().unwrap();
            match StateLock::take(dir.path()) {
                Err(LockError::Held { holder }) => assert_eq!(holder, None, "{text:?}"),
                other => panic!("{other:?}"),
            }
            drop(held);
        }
    }

    #[test]
    fn a_symlink_lock_file_is_refused_without_touching_its_target() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside");
        std::fs::write(&target, b"untouched").unwrap();
        symlink(&target, dir.path().join(LOCK_FILE)).unwrap();
        assert!(matches!(StateLock::take(dir.path()), Err(LockError::Io(_))));
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    }
}
