//! Enumerate the editable tree itself, including ignored entries. Directory
//! descriptors pin each parent while opening the next single component.
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString},
    fs::{File, Metadata, OpenOptions},
    io::Read,
    os::{
        fd::{AsRawFd, IntoRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    time::Instant,
};

use super::{Error, FileIdentity, Result, check_path};
use crate::git::review::{MAX_BLOB, MAX_DEPTH, MAX_FILES, MAX_TREE, objects::child, time_left};

#[derive(PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    mode: u32,
    len: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}

impl From<&Metadata> for Stamp {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode(),
            len: m.len(),
            changed: (m.ctime(), m.ctime_nsec()),
            modified: (m.mtime(), m.mtime_nsec()),
        }
    }
}

#[derive(PartialEq, Eq)]
pub(in crate::git::coder) struct Inventory {
    stamps: BTreeMap<String, Stamp>,
    pub files: BTreeMap<String, FileIdentity>,
}

struct Budget {
    files: usize,
    dirs: usize,
    remaining: u64,
    deadline: Instant,
    device: u64,
}

impl Inventory {
    pub fn read(
        root: &Path,
        owner: (u64, u64),
        deadline: Instant,
        mut visit: impl FnMut(&str, &[u8]) -> Result<()>,
    ) -> Result<Self> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_NONBLOCK)
            .open(root)?;
        let meta = dir.metadata()?;
        if (meta.dev(), meta.ino()) != owner {
            return Err(Error::Directory);
        }
        let mut budget = Budget {
            files: MAX_FILES,
            dirs: MAX_FILES,
            remaining: MAX_TREE,
            deadline,
            device: meta.dev(),
        };
        let mut data = Self {
            stamps: BTreeMap::new(),
            files: BTreeMap::new(),
        };
        data.walk(&dir, "", 0, &mut budget, &mut visit)?;
        Ok(data)
    }

    pub fn recheck(
        &self,
        root: &Path,
        owner: (u64, u64),
        deadline: Instant,
        visit: impl FnMut(&str, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let after = Self::read(root, owner, deadline, visit)?;
        if &after != self {
            return Err(Error::Directory);
        }
        Ok(())
    }

    pub fn contains(&self, path: &str) -> bool {
        self.stamps.contains_key(path)
    }

    // A volume can fold case or normalize Unicode. A different spelling
    // in readdir must never make a still-accessible file look deleted.
    pub fn confirm_missing(&self, root: &Path, old: &str) -> Result<()> {
        let mut dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root)?;
        let mut path = String::new();
        for part in old.split('/') {
            if self.stamps.get(&path) != Some(&Stamp::from(&dir.metadata()?)) {
                return Err(Error::Directory);
            }
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(part);
            if self.contains(&path) {
                dir = child(&dir, part, true).map_err(|_| Error::Directory)?;
                continue;
            }
            let name = CString::new(part).map_err(|_| Error::Changes)?;
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: valid directory, one NUL-terminated component and
            // writable storage for stat. Its contents are never read.
            #[allow(unsafe_code)]
            let result = unsafe {
                libc::fstatat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    stat.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            return if result == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT)
            {
                Ok(())
            } else {
                Err(Error::Changes)
            };
        }
        Err(Error::Changes)
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.stamps
            .keys()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    fn walk(
        &mut self,
        dir: &File,
        parent: &str,
        depth: usize,
        budget: &mut Budget,
        visit: &mut impl FnMut(&str, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let before = Stamp::from(&dir.metadata()?);
        names(dir, |name, is_dir| {
            time_left(budget.deadline)?;
            if parent.is_empty() && name == ".git" {
                return Ok(());
            }
            if depth >= MAX_DEPTH {
                return Err(Error::Limit);
            }
            let path = if parent.is_empty() {
                name.to_owned()
            } else {
                format!("{parent}/{name}")
            };
            check_path(&path)?;
            let left = if is_dir {
                &mut budget.dirs
            } else {
                &mut budget.files
            };
            *left = left.checked_sub(1).ok_or(Error::Limit)?;
            let file = child(dir, name, is_dir).map_err(|_| Error::Changes)?;
            let m = file.metadata()?;
            if m.dev() != budget.device || m.mode() & 0o7000 != 0 {
                return Err(Error::Changes);
            }
            if is_dir {
                return self.walk(&file, &path, depth + 1, budget, visit);
            }
            if !m.is_file() || m.nlink() != 1 {
                return Err(Error::Changes);
            }
            if m.len() > MAX_BLOB {
                return Err(Error::Limit);
            }
            budget.remaining = budget.remaining.checked_sub(m.len()).ok_or(Error::Limit)?;
            let mut bytes = vec![0; m.len() as usize];
            let mut input = &file;
            input.read_exact(&mut bytes)?;
            let stamp = Stamp::from(&m);
            if input.read(&mut [0])? != 0 || Stamp::from(&file.metadata()?) != stamp {
                return Err(Error::Directory);
            }
            visit(&path, &bytes)?;
            self.files.insert(
                path.clone(),
                FileIdentity::of(m.mode() & 0o100 != 0, &bytes),
            );
            self.insert(path, stamp)
        })?;
        if Stamp::from(&dir.metadata()?) != before {
            return Err(Error::Directory);
        }
        self.insert(parent.to_owned(), before)
    }

    fn insert(&mut self, path: String, stamp: Stamp) -> Result<()> {
        if self.stamps.insert(path, stamp).is_some() {
            return Err(Error::Changes);
        }
        Ok(())
    }
}

#[test]
fn a_rewrite_between_passes_invalidates_the_snapshot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let meta = dir.path().metadata()?;
    let owner = (meta.dev(), meta.ino());
    let end = Instant::now() + crate::git::review::TIME;
    let p = dir.path().join("first");
    std::fs::write(&p, b"one")?;
    let read = || Inventory::read(dir.path(), owner, end, |_, _| Ok(()));
    let check = |i: &Inventory| i.recheck(dir.path(), owner, end, |_, _| Ok(()));
    let first = read()?;
    check(&first)?;
    first.confirm_missing(dir.path(), "absent/file")?;
    let mut alias = read()?;
    alias.stamps.remove("first");
    assert_eq!(
        alias.confirm_missing(dir.path(), "first"),
        Err(Error::Changes)
    );
    std::fs::write(&p, b"two")?;
    assert_eq!(check(&first), Err(Error::Directory));
    let second = read()?;
    let replacement = dir.path().join("replacement");
    std::fs::write(&replacement, b"two")?;
    std::fs::rename(replacement, &p)?;
    assert_eq!(check(&second), Err(Error::Directory));
    Ok(())
}

struct Stream(*mut libc::DIR);
impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: only a successful fdopendir creates this unique stream.
        #[allow(unsafe_code)]
        unsafe {
            libc::closedir(self.0);
        }
    }
}

// read_dir takes a path. Using fdopendir here keeps enumeration on the
// pinned directory even if the name in its parent has since changed.
#[allow(unsafe_code)]
fn names(dir: &File, mut visit: impl FnMut(&str, bool) -> Result<()>) -> Result<()> {
    let copy = dir.try_clone()?;
    // SAFETY: a fresh duplicate of an open directory. fdopendir takes
    // ownership only on success, so leave the File intact on failure.
    let stream = unsafe { libc::fdopendir(copy.as_raw_fd()) };
    if stream.is_null() {
        return Err(Error::Directory);
    }
    let _ = copy.into_raw_fd();
    let stream = Stream(stream);
    loop {
        // SAFETY: the stream is open and exclusive. readdir returns null
        // for both EOF and errors, distinguished by this thread's errno.
        let entry = unsafe {
            #[cfg(target_os = "macos")]
            let errno = libc::__error();
            #[cfg(target_os = "linux")]
            let errno = libc::__errno_location();
            *errno = 0;
            let entry = libc::readdir(stream.0);
            if entry.is_null() {
                return if *errno == 0 {
                    Ok(())
                } else {
                    Err(Error::Directory)
                };
            }
            entry
        };
        // SAFETY: the non-null entry and NUL-terminated name stay valid
        // until the next read of this stream. The visitor only borrows.
        let (name, kind) = unsafe {
            (
                CStr::from_ptr(std::ptr::addr_of!((*entry).d_name).cast()),
                (*entry).d_type,
            )
        };
        let name = name.to_str().map_err(|_| Error::Changes)?;
        if matches!(name, "." | "..") {
            continue;
        }
        match kind {
            libc::DT_DIR => visit(name, true)?,
            libc::DT_REG => visit(name, false)?,
            _ => return Err(Error::Changes),
        }
    }
}
