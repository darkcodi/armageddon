//! What Claude Code keeps of an admitted run outside the daemon's record,
//! and its removal once the run no longer needs it. Measured on 2.1.351 for
//! a `-p` stream-json run with `--session-id <id>` in a cwd of ours:
//!
//! - `<config>/projects/<slug>/<id>.jsonl`, the transcript, and
//!   `<config>/projects/<slug>/<id>/` (`tool-results/`, `subagents/`). The
//!   slug folder holds nothing else of the run;
//! - `<config>/session-env/<id>/`, empty, once Bash has run;
//! - everything under `CLAUDE_CODE_TMPDIR`, which the runtime points at a
//!   folder of the run's own ([`make_tmp`]): `claude-<uid>/<slug>/<id>/`
//!   with background tasks' whole output, and Claude Code's shared scratch.
//!
//! Nothing else is per run: no todos, shell snapshots or file history, and
//! no project entry in `.claude.json`.
//!
//! Only names our run decides are touched: the slug of a cwd of ours and
//! the run's session id. The config folder and its `projects` and
//! `session-env` are opened as Claude Code opens them; nothing below them
//! that is named by the run is followed, and nothing is opened for reading
//! or logged. A link at such a name loses only its name, except the slug
//! folder and `session-env/<id>`, which must be folders of ours: a link or
//! another owner there is [`Error::Changed`] and nothing is removed through
//! it. The slug folder goes only when empty: whatever else is in it (another
//! session's transcript, anything we didn't make) keeps it, and the run is
//! still done.
//!
//! The transcript goes last, so a removal cut short finds its folder again.
//! For a slug over [`SLUG_MAX`] characters the folder is found by the
//! transcript it holds, so a removal cut short between the transcript and
//! the folder leaves an empty folder behind: accepted, as Claude Code's
//! hashed suffix isn't computed here.

use std::{
    fs,
    io::ErrorKind,
    os::{fd::OwnedFd, unix::fs::DirBuilderExt as _, unix::fs::MetadataExt as _},
    path::{Path, PathBuf},
};

use rustix::{
    fs::{self as at, AtFlags, CWD, Dir, FileType, Mode, OFlags, Stat},
    io::Errno,
};

use crate::fdtree::{self, Id, id, kind, open_dir};
pub use crate::fdtree::{Progress, Step};
use crate::model::SessionId;

/// The longest slug Claude Code uses whole as a folder name (measured, 2.1.348).
pub const SLUG_MAX: usize = 200;
/// The most characters of `[0-9a-z]` after a shortened slug's `-`: a 32-bit hash in base36,
/// not padded, so 1 to 6 (seen: `kb72k` and `703wlk`).
const SUFFIX_MAX: usize = 6;

/// The cwd's slug: the canonical path with every character that isn't a letter or a digit
/// turned into `-` (S3). Claude Code's folder for the cwd's transcripts is named by it (see
/// [`named_by`]).
pub fn slug(cwd: &Path) -> String {
    let p = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Whether a folder of `<claude home>/projects` is named by `slug`, as Claude Code names
/// them: the slug itself, up to [`SLUG_MAX`] characters; past that, its first
/// [`SLUG_MAX`], `-`, and 1 to 6 of `[0-9a-z]` (a hash of the path, which isn't computed
/// here).
pub fn named_by(name: &str, slug: &str) -> bool {
    if slug.len() <= SLUG_MAX {
        return name == slug;
    }
    let Some(rest) = slug
        .get(..SLUG_MAX)
        .and_then(|head| name.strip_prefix(head))
    else {
        return false;
    };
    rest.strip_prefix('-').is_some_and(|suffix| {
        (1..=SUFFIX_MAX).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    })
}

/// Claude Code's config folder for an environment: `CLAUDE_CONFIG_DIR`, else
/// `HOME/.claude`. None when neither gives an absolute path.
pub fn config_dir<'a>(
    env: impl IntoIterator<Item = (&'a std::ffi::OsStr, &'a std::ffi::OsStr)>,
) -> Option<PathBuf> {
    let (mut config, mut home) = (None, None);
    for (k, v) in env {
        if k == "CLAUDE_CONFIG_DIR" && !v.is_empty() {
            config = Some(PathBuf::from(v));
        } else if k == "HOME" && !v.is_empty() {
            home = Some(Path::new(v).join(".claude"));
        }
    }
    config.or(home).filter(|p| p.is_absolute())
}

/// An admitted run, as its leftovers are found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Claude Code's session id.
    pub session: SessionId,
    /// The cwd the run had, under a canonical folder of ours. It may be gone.
    pub cwd: PathBuf,
    /// The run's `CLAUDE_CODE_TMPDIR`: `<data>/claude-tmp/<session>`.
    pub tmp: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A folder named by the run isn't a folder of ours on the same disk,
    /// or two folders hold its transcript. Nothing is removed through it.
    #[error("A folder Claude Code kept for this run has changed.")]
    Changed,
    #[error("Claude Code's files for this run could not be removed.")]
    Io,
}

impl From<fdtree::Changed> for Error {
    fn from(_: fdtree::Changed) -> Self {
        Self::Changed
    }
}

type Result<T> = std::result::Result<T, Error>;

fn io(_: Errno) -> Error {
    Error::Io
}

#[allow(unsafe_code)]
fn euid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}

/// Makes the run's `CLAUDE_CODE_TMPDIR`, 0700, in `<data>/claude-tmp`
/// (made 0700 too). Both must be folders of ours that no one else can
/// open; an existing run folder (a launch cut short) is used again.
pub fn make_tmp(tmp: &Path) -> std::io::Result<()> {
    let bad = || std::io::Error::from(ErrorKind::InvalidInput);
    let parent = tmp.parent().filter(|_| tmp.is_absolute()).ok_or_else(bad)?;
    for dir in [parent, tmp] {
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let m = fs::symlink_metadata(dir)?;
        if !m.is_dir() || m.uid() != euid() || m.mode() & 0o077 != 0 {
            return Err(bad());
        }
    }
    Ok(())
}

/// One bounded step of removing what `run` left with Claude Code, whose
/// config folder is `config` (none: only the run's tmp folder). Done once
/// none of it is left, including when it never was. Each part is
/// independent of the others, so a step cut short anywhere is finished by
/// the next.
pub fn remove(config: Option<&Path>, run: &Run, step: Step) -> Result<Progress> {
    if tmp(run, step)? == Progress::More {
        return Ok(Progress::More);
    }
    let Some(config) = config else {
        return Ok(Progress::Done);
    };
    let Some(config) = follow(config)? else {
        return Ok(Progress::Done);
    };
    let id = run.session.as_str();
    if let Some(env) = follow_at(&config, "session-env")?
        && own(&env, id.as_bytes(), false, step)? == Progress::More
    {
        return Ok(Progress::More);
    }
    match follow_at(&config, "projects")? {
        Some(projects) => transcript(&projects, &slug(&run.cwd), id, step),
        None => Ok(Progress::Done),
    }
}

/// A folder of the person's config, followed as Claude Code follows it.
fn follow(path: &Path) -> Result<Option<OwnedFd>> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    match at::openat(CWD, path, flags, Mode::empty()) {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(io(e)),
    }
}

fn follow_at(parent: &OwnedFd, name: &str) -> Result<Option<OwnedFd>> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    match at::openat(parent, name, flags, Mode::empty()) {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(io(e)),
    }
}

fn stat_at(parent: &OwnedFd, name: &[u8]) -> Result<Option<Stat>> {
    match at::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => Ok(Some(st)),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(io(e)),
    }
}

/// `parent/name`, a folder of ours on `parent`'s disk, held open. None
/// when nothing has the name.
fn ours(parent: &OwnedFd, name: &[u8], private: bool) -> Result<Option<(OwnedFd, Id)>> {
    let Some(st) = stat_at(parent, name)? else {
        return Ok(None);
    };
    let dev = id(&at::fstat(parent).map_err(io)?).0;
    if kind(&st) != FileType::Directory {
        return Err(Error::Changed);
    }
    let fd = match open_dir(parent, name) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP | Errno::NOTDIR) => return Err(Error::Changed),
        Err(e) => return Err(io(e)),
    };
    let held = at::fstat(&fd).map_err(io)?;
    if id(&held) != id(&st)
        || id(&held).0 != dev
        || held.st_uid != euid()
        || (private && held.st_mode & 0o077 != 0)
    {
        return Err(Error::Changed);
    }
    Ok(Some((fd, id(&held))))
}

/// Removes `parent/name`, emptied, only while the name still holds `was`.
/// False when something new is in it: it stays.
fn rmdir(parent: &OwnedFd, name: &[u8], was: Id) -> Result<bool> {
    match stat_at(parent, name)? {
        None => return Ok(true),
        Some(st) if id(&st) != was => return Err(Error::Changed),
        Some(_) => {}
    }
    match at::unlinkat(parent, name, AtFlags::REMOVEDIR) {
        Ok(()) | Err(Errno::NOENT) => Ok(true),
        Err(Errno::NOTEMPTY | Errno::EXIST) => Ok(false),
        Err(e) => Err(io(e)),
    }
}

/// Empties and removes the folder `parent/name` the run owns whole.
fn own(parent: &OwnedFd, name: &[u8], private: bool, step: Step) -> Result<Progress> {
    let Some((dir, was)) = ours(parent, name, private)? else {
        return Ok(Progress::Done);
    };
    if fdtree::empty(&dir, was.0, None, step)? == Progress::More {
        return Ok(Progress::More);
    }
    drop(dir);
    rmdir(parent, name, was)?;
    Ok(Progress::Done)
}

/// The run's tmp folder, inside `<data>/claude-tmp`, which must be ours.
fn tmp(run: &Run, step: Step) -> Result<Progress> {
    let (Some(parent), Some(name)) = (run.tmp.parent(), run.tmp.file_name()) else {
        return Err(Error::Changed);
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = match at::openat(CWD, parent, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(Progress::Done),
        Err(Errno::LOOP | Errno::NOTDIR) => return Err(Error::Changed),
        Err(e) => return Err(io(e)),
    };
    let st = at::fstat(&root).map_err(io)?;
    if st.st_uid != euid() || st.st_mode & 0o077 != 0 {
        return Err(Error::Changed);
    }
    own(&root, name.as_encoded_bytes(), true, step)
}

/// The run's files in its slug folder, then the folder when empty.
fn transcript(projects: &OwnedFd, slug: &str, id: &str, step: Step) -> Result<Progress> {
    let file = format!("{id}.jsonl");
    let Some(name) = folder(projects, slug, &file, id)? else {
        return Ok(Progress::Done);
    };
    let Some((dir, was)) = ours(projects, name.as_bytes(), false)? else {
        return Ok(Progress::Done);
    };
    match stat_at(&dir, id.as_bytes())? {
        None => {}
        Some(st) if kind(&st) == FileType::Directory => {
            if own(&dir, id.as_bytes(), false, step)? == Progress::More {
                return Ok(Progress::More);
            }
        }
        // A link or anything else under the run's name loses only its name.
        Some(_) => unlink(&dir, id.as_bytes())?,
    }
    match stat_at(&dir, file.as_bytes())? {
        None => {}
        Some(st) if kind(&st) == FileType::Directory => return Err(Error::Changed),
        Some(_) => unlink(&dir, file.as_bytes())?,
    }
    drop(dir);
    rmdir(projects, name.as_bytes(), was)?;
    Ok(Progress::Done)
}

fn unlink(dir: &OwnedFd, name: &[u8]) -> Result<()> {
    match at::unlinkat(dir, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(io(e)),
    }
}

/// The slug folder's name: the slug itself, or for a long slug the one
/// folder it names that still holds the run's transcript or its folder.
fn folder(projects: &OwnedFd, slug: &str, file: &str, id: &str) -> Result<Option<String>> {
    if slug.len() <= SLUG_MAX {
        return Ok(Some(slug.to_owned()));
    }
    let mut holding = Vec::new();
    for entry in Dir::read_from(projects).map_err(io)? {
        let entry = entry.map_err(io)?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if !named_by(name, slug) {
            continue;
        }
        let name = name.to_owned();
        // Only folders are looked into, and never through a link.
        let Ok(dir) = open_dir(projects, name.as_bytes()) else {
            continue;
        };
        if stat_at(&dir, file.as_bytes())?.is_some() || stat_at(&dir, id.as_bytes())?.is_some() {
            holding.push(name);
        }
    }
    match holding.len() {
        0 | 1 => Ok(holding.pop()),
        _ => Err(Error::Changed),
    }
}
