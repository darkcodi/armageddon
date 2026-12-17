//! Bounded removal of a private checkout, by file descriptor only. Below
//! the private root no path is resolved by name: nothing a Coder planted
//! (a symlink, a renamed or swapped directory, a hard link, a FIFO) is
//! followed or opened for reading, and no mount is crossed. Each step stops
//! at its unlink budget or its deadline, and the next step proves the same
//! directory and lock again before going on.
use std::{
    ffi::OsString,
    fs::File,
    io::Read as _,
    os::{fd::OwnedFd, unix::ffi::OsStrExt as _},
    time::Duration,
};

use rustix::{
    fs::{self as at, AtFlags, CWD, Dir, FileType, Mode, OFlags, Stat},
    io::Errno,
};

use super::*;

/// Directory descriptors one step may hold. A deeper directory is moved
/// up to the checkout's top instead, so depth never costs descriptors.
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

fn gone(_: Errno) -> Error {
    Error::Directory
}

#[allow(clippy::unnecessary_cast)]
fn id(st: &Stat) -> Id {
    (st.st_dev as u64, st.st_ino as u64)
}

fn kind(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode as _)
}

fn private_dir(st: &Stat, root: &Stat) -> bool {
    kind(st) == FileType::Directory
        && st.st_uid == root.st_uid
        && st.st_dev == root.st_dev
        && st.st_mode & 0o077 == 0
}

fn open_dir(parent: &OwnedFd, name: &[u8]) -> rustix::io::Result<OwnedFd> {
    at::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
}

/// The verified checkout directory, held open, and the root it sits in.
struct Top {
    root: OwnedFd,
    dir: OwnedFd,
    name: String,
    id: Id,
    dev: u64,
}

impl Top {
    /// None when the checkout is already gone.
    fn open(root: &Path, session: &SessionId, expected: Option<Id>) -> Result<Option<Self>> {
        private(root)?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let root = at::openat(CWD, root, flags, Mode::empty()).map_err(gone)?;
        let rs = at::fstat(&root).map_err(gone)?;
        let name = format!("coder-{session}");
        let dir = match open_dir(&root, name.as_bytes()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(_) => return Err(Error::Directory),
        };
        let st = at::fstat(&dir).map_err(gone)?;
        if rs.st_mode & 0o077 != 0
            || !private_dir(&st, &rs)
            || expected.is_some_and(|e| e != id(&st))
        {
            return Err(Error::Directory);
        }
        Ok(Some(Self {
            root,
            dir,
            name,
            id: id(&st),
            dev: id(&st).0,
        }))
    }

    /// Remove the emptied directory itself, only if its name still holds it.
    fn finish(self) -> Result<Progress> {
        let st = at::statat(&self.root, &self.name, AtFlags::SYMLINK_NOFOLLOW).map_err(gone)?;
        if id(&st) != self.id {
            return Err(Error::Directory);
        }
        at::unlinkat(&self.root, &self.name, AtFlags::REMOVEDIR).map_err(gone)?;
        Ok(Progress::Done)
    }
}

/// Opens `lock` without following it. None when it is already removed.
fn open_lock(top: &Top) -> Result<Option<(File, std::fs::Metadata)>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = match at::openat(&top.dir, "lock", flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err(Error::Directory),
    };
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.mode() & 0o077 != 0 || m.dev() != top.dev {
        return Err(Error::Directory);
    }
    file.try_lock().map_err(|_| Error::Busy)?;
    Ok(Some((file, m)))
}

/// Names in `dir`, at most one batch, leaving out `skip`.
fn batch(dir: &OwnedFd, skip: Option<&str>) -> Result<Vec<OsString>> {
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
fn open_up(parent: &OwnedFd, name: &OsString, st: &Stat) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = at::openat(parent, name, flags, Mode::empty()).map_err(gone)?;
        if id(&at::fstat(&fd).map_err(gone)?) != id(st) {
            return Err(Error::Directory);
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

fn spill() -> Result<String> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| Error::Directory)?;
    Ok(format!(
        "spill-{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

/// Empty `top` except for `skip`, depth first, in at most one step.
fn empty(top: &OwnedFd, dev: u64, skip: Option<&str>, step: Step) -> Result<Progress> {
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
            let (fd, name) = stack.pop().ok_or(Error::Directory)?;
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
                Err(_) => return Err(Error::Directory),
            };
            if kind(&st) != FileType::Directory {
                // A symlink, hard link, FIFO or socket loses only its name.
                at::unlinkat(parent, &name, AtFlags::empty()).map_err(gone)?;
                left -= 1;
                continue;
            }
            if id(&st).0 != dev {
                return Err(Error::Directory);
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
                return Err(Error::Directory);
            }
            stack.push((fd, Some(name)));
            continue 'next;
        }
    }
}

impl Owner {
    /// One bounded step. Only the exact directory, lock and generation this
    /// owner recorded, under that lock. Seals are not needed: a removal may
    /// already have taken part of meta or tree.
    pub fn remove(&self, root: &Path, step: Step) -> Result<Progress> {
        let Some(top) = Top::open(root, &self.session, Some(self.directory))? else {
            return Ok(Progress::Done);
        };
        let Some((mut lock, m)) = open_lock(&top)? else {
            // Only after a crash between the lock's unlink and the rmdir.
            // The rmdir itself refuses a directory that isn't empty.
            return top.finish();
        };
        let mut generation = [0; 32];
        if (m.dev(), m.ino()) != self.lock || m.len() != 32 {
            return Err(Error::Directory);
        }
        lock.read_exact(&mut generation)?;
        if generation != self.generation {
            return Err(Error::Directory);
        }
        if empty(&top.dir, top.dev, Some("lock"), step)? == Progress::More {
            return Ok(Progress::More);
        }
        at::unlinkat(&top.dir, "lock", AtFlags::empty()).map_err(gone)?;
        top.finish()
    }
}

impl Receipt {
    pub fn remove(&self, root: &Path, step: Step) -> Result<Progress> {
        self.owner.remove(root, step)
    }

    /// Restart only, before any commit can start: remove a commit store
    /// that no record names, so it can't refuse every later attempt.
    /// Under the checkout's own lock. False when there is none.
    pub fn discard_store(&self, root: &Path) -> Result<bool> {
        let deadline = Instant::now() + TIME;
        let parked = self.take(root)?;
        self.check_dirs(&path(root, &self.owner.session), &parked.lock)?;
        let top = Top::open(root, &self.owner.session, Some(self.owner.directory))?
            .ok_or(Error::Directory)?;
        let rs = at::fstat(&top.dir).map_err(gone)?;
        let store = match open_dir(&top.dir, b"commit") {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(false),
            Err(_) => return Err(Error::Directory),
        };
        let st = at::fstat(&store).map_err(gone)?;
        if !private_dir(&st, &rs) {
            return Err(Error::Directory);
        }
        while empty(&store, top.dev, None, Step::DEFAULT)? == Progress::More {
            time_left(deadline)?;
        }
        drop(store);
        let now = at::statat(&top.dir, "commit", AtFlags::SYMLINK_NOFOLLOW).map_err(gone)?;
        if id(&now) != id(&st) {
            return Err(Error::Directory);
        }
        at::unlinkat(&top.dir, "commit", AtFlags::REMOVEDIR).map_err(gone)?;
        Ok(true)
    }
}

/// A claimed session whose Creating checkpoint never committed. Its
/// directory can hold at most our own lock, since nothing was copied and
/// no Coder ran before that checkpoint. Anything else is left alone.
pub fn remove_unowned(root: &Path, session: &SessionId) -> Result<Progress> {
    let Some(top) = Top::open(root, session, None)? else {
        return Ok(Progress::Done);
    };
    let names = batch(&top.dir, None)?;
    if names.iter().any(|n| n != "lock") {
        return Err(Error::Directory);
    }
    if let Some((_lock, m)) = open_lock(&top)? {
        if m.len() > 32 {
            return Err(Error::Directory);
        }
        at::unlinkat(&top.dir, "lock", AtFlags::empty()).map_err(gone)?;
    }
    top.finish()
}

/// Session ids of the `coder-*` entries under `root`, at most `limit`.
/// Names only: nothing is opened.
pub fn listed(root: &Path, limit: usize) -> Result<Vec<String>> {
    private(root)?;
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name();
        if let Some(session) = name.to_str().and_then(|n| n.strip_prefix("coder-")) {
            if found.len() == limit {
                return Err(Error::Limit);
            }
            found.push(session.to_owned());
        }
    }
    Ok(found)
}
