//! The app's own binary, as it was when the app started: what *Restart* would run, and whether
//! it would run something new.
//!
//! GPUI restarts by running the binary's path again once the app has ended. On Linux it reads
//! the path from `current_exe()` at that moment, which ends in " (deleted)" once an install has
//! replaced the binary: the app would end and nothing start. So the app reads the path at start
//! and hands it to GPUI (`set_restart_path`). On macOS GPUI `open`s the app's bundle, whose path
//! an update keeps, so it keeps that default there: the bundle's inner binary given as the path
//! would be `open`ed as a bare program.
//!
//! The pill offers *Restart* only while restarting would run a different binary: the file at
//! that path is there, and it isn't the one the app started from. Otherwise a restart would bring
//! back the same app to the same answer, again and again.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often, while the app or the daemon says it was updated, the app looks at its binary.
pub const LOOK_EVERY: Duration = Duration::from_secs(1);

/// A binary, by its path and the identity of the file that was there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binary {
    path: PathBuf,
    /// Device and inode: a replaced file is a new one, even at the same path and size.
    id: (u64, u64),
}

impl Binary {
    /// This process's binary, read now: call it at start, before an install can replace it.
    pub fn at_start() -> Option<Self> {
        Self::of(std::env::current_exe().ok()?)
    }

    /// The file at `path`, as it is now.
    pub fn of(path: PathBuf) -> Option<Self> {
        let id = identity(&path)?;
        Some(Self { path, id })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether restarting would run a different binary: a file is at the path, and it isn't the
    /// one read at start.
    pub fn replaced(&self) -> bool {
        identity(&self.path).is_some_and(|now| now != self.id)
    }
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_file_at_the_path_is_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("armageddon");
        fs::write(&path, b"one").unwrap();
        let binary = Binary::of(path.clone()).unwrap();
        assert!(!binary.replaced(), "the same file");

        // Written over in place: the same file, so a restart would run what runs now.
        fs::write(&path, b"two").unwrap();
        assert!(!binary.replaced());

        // Removed: nothing to run.
        fs::remove_file(&path).unwrap();
        assert!(!binary.replaced());

        // A new file there, as an install leaves it.
        fs::write(dir.path().join("new"), b"three").unwrap();
        fs::rename(dir.path().join("new"), &path).unwrap();
        assert!(binary.replaced());
    }

    #[test]
    fn this_process_binary_is_not_replaced() {
        let binary = Binary::at_start().unwrap();
        assert!(binary.path().is_absolute());
        assert!(!binary.replaced());
    }
}
