//! Bounded emptying of a folder by file descriptor only. Below the folder
//! no path is resolved by name: a symlink, a renamed or swapped directory,
//! a hard link or a FIFO is never followed or opened for reading, and no
//! mount is crossed. Each step stops at its unlink budget or its deadline.
use std::{
    ffi::OsString,
    os::{fd::OwnedFd, unix::ffi::OsStrExt as _},
    time::{Duration, Instant},
};

use rustix::{
    fs::{self as at, AtFlags, Dir, FileType, Mode, OFlags, Stat},
    io::Errno,
};

/// A device and inode.
pub(crate) type Id = (u64, u64);

/// Something below the folder isn't as it was a moment before, or can't be
/// opened or removed. Nothing more is said: no name leaves this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Changed;

fn gone(_: Errno) -> Changed {
    Changed
}

/// Directory descriptors one step may hold. A deeper directory is moved
/// up to the emptied folder's top instead, so depth never costs descriptors.
const DEPTH: usize = 48;
/// Entries read from a directory at once.
const BATCH: usize = 256;

/// One bounded step: at most `unlinks` removals, within `time`.
#[derive(Clone, Copy, Debug)]
pub struct Step {
    pub unlinks: usize,
    pub time: Duration,
}

impl Step {
    pub const DEFAULT: Self = Self {
        unlinks: 4096,
        time: Duration::from_secs(2),
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Done,
    More,
}

#[allow(clippy::unnecessary_cast)]
pub(crate) fn id(st: &Stat) -> Id {
    (st.st_dev as u64, st.st_ino as u64)
}

pub(crate) fn kind(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode as _)
}

pub(crate) fn open_dir(parent: &OwnedFd, name: &[u8]) -> rustix::io::Result<OwnedFd> {
    at::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
}

/// Names in `dir`, at most one batch, leaving out `skip`.
pub(crate) fn batch(dir: &OwnedFd, skip: Option<&str>) -> Result<Vec<OsString>, Changed> {
    let mut names = Vec::new();
    for entry in Dir::read_from(dir).map_err(gone)? {
        let name = entry.map_err(gone)?.file_name().to_bytes().to_owned();
        if name == b"." || name == b".." || skip.is_some_and(|s| s.as_bytes() == name) {
            continue;
        }
        names.push(OsString::from(std::ffi::OsStr::from_bytes(&name)));
        if names.len() == BATCH {
            break;
        }
    }
    Ok(names)
}

/// Give the owner access to a directory a Coder may have closed, on the
/// verified directory itself, never through a name that could be swapped.
fn open_up(parent: &OwnedFd, name: &OsString, st: &Stat) -> Result<(), Changed> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = at::openat(parent, name, flags, Mode::empty()).map_err(gone)?;
        if id(&at::fstat(&fd).map_err(gone)?) != id(st) {
            return Err(Changed);
        }
        at::chmod(format!("/proc/self/fd/{}", fd.as_raw_fd()), Mode::RWXU).map_err(gone)?;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = st;
        at::chmodat(parent, name, Mode::RWXU, AtFlags::SYMLINK_NOFOLLOW).map_err(gone)?;
    }
    Ok(())
}

fn spill() -> Result<String, Changed> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| Changed)?;
    Ok(format!(
        "spill-{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

/// Empty `top` except for `skip`, depth first, in at most one step.
pub(crate) fn empty(
    top: &OwnedFd,
    dev: u64,
    skip: Option<&str>,
    step: Step,
) -> Result<Progress, Changed> {
    let deadline = Instant::now() + step.time;
    let mut left = step.unlinks;
    let mut stack: Vec<(OwnedFd, Option<OsString>)> =
        vec![(rustix::io::fcntl_dupfd_cloexec(top, 0).map_err(gone)?, None)];
    'next: loop {
        if left == 0 || Instant::now() >= deadline {
            return Ok(Progress::More);
        }
        let depth = stack.len();
        let names = batch(&stack[depth - 1].0, if depth == 1 { skip } else { None })?;
        if names.is_empty() {
            let (fd, name) = stack.pop().ok_or(Changed)?;
            drop(fd);
            let (Some(name), Some((parent, _))) = (name, stack.last()) else {
                return Ok(Progress::Done);
            };
            at::unlinkat(parent, &name, AtFlags::REMOVEDIR).map_err(gone)?;
            left -= 1;
            continue;
        }
        for name in names {
            if left == 0 || Instant::now() >= deadline {
                return Ok(Progress::More);
            }
            let parent = &stack[stack.len() - 1].0;
            let st = match at::statat(parent, &name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) => st,
                Err(Errno::NOENT) => continue,
                Err(_) => return Err(Changed),
            };
            if kind(&st) != FileType::Directory {
                // A symlink, hard link, FIFO or socket loses only its name.
                at::unlinkat(parent, &name, AtFlags::empty()).map_err(gone)?;
                left -= 1;
                continue;
            }
            if id(&st).0 != dev {
                return Err(Changed);
            }
            if stack.len() >= DEPTH {
                at::renameat(parent, &name, &stack[0].0, spill()?).map_err(gone)?;
                left -= 1;
                continue;
            }
            if st.st_mode & 0o700 != 0o700 {
                open_up(parent, &name, &st)?;
            }
            let fd = open_dir(parent, name.as_bytes()).map_err(gone)?;
            if id(&at::fstat(&fd).map_err(gone)?) != id(&st) {
                return Err(Changed);
            }
            stack.push((fd, Some(name)));
            continue 'next;
        }
    }
}
