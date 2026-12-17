//! Inspect the explicit bare source without asking Git to discover or open it.
//! Only ordinary loose objects and pack/index pairs enter the private copy.

use super::{
    Error, MAX_OBJECTS, Result, ReviewDirectory, create_file, directory, mkdir, regular, time_left,
};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Instant,
};

/// Settings calls this on a blocking worker. Identity is the directory and
/// objects directory (device, inode), in that order, as four big-endian u64s.
pub fn repository(source: &ReviewDirectory) -> Result<[u8; 32]> {
    inspect(Path::new(source.as_str())).map_err(|_| Error::Repository)
}

fn absent(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Error::Repository),
    }
}

fn small(path: &Path, limit: u64) -> Result<String> {
    let mut text = String::new();
    if regular(path)?.take(limit + 1).read_to_string(&mut text)? as u64 > limit {
        return Err(Error::Repository);
    }
    Ok(text)
}

// Recognize the explicit core.bare marker in a conventional bare repository.
// Never resolve includes, interpret remote settings or pass this config to Git.
fn bare(config: &str) -> bool {
    let mut core = false;
    let mut declared = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            core = line.eq_ignore_ascii_case("[core]");
        } else if core
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("bare")
        {
            if !value.trim().eq_ignore_ascii_case("true") {
                return false;
            }
            declared = true;
        }
    }
    declared
}

fn hex(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_hexdigit())
}

fn inspect(root: &Path) -> Result<[u8; 32]> {
    let repo = directory(root)?;
    let objects = root.join("objects");
    let db = directory(&objects)?;
    directory(&root.join("refs"))?;
    for name in [
        ".git",
        "commondir",
        "gitdir",
        "index",
        "config.worktree",
        "shallow",
    ] {
        absent(&root.join(name))?;
    }
    let head = small(&root.join("HEAD"), 4096)?;
    let head = head.trim_end();
    if !(head
        .strip_prefix("ref: refs/")
        .is_some_and(|s| !s.is_empty())
        || (matches!(head.len(), 40 | 64) && hex(head)))
        || !bare(&small(&root.join("config"), 64 << 10)?)
    {
        return Err(Error::Repository);
    }
    // Check redirections even if the requested SHA is already available locally.
    let mut count = MAX_OBJECTS;
    visit(&objects, &mut count, &mut |_, _| Ok(()))?;
    Ok(identity(&repo, &db))
}

fn identity(repo: &fs::Metadata, db: &fs::Metadata) -> [u8; 32] {
    let mut id = [0; 32];
    for (chunk, n) in id
        .chunks_mut(8)
        .zip([repo.dev(), repo.ino(), db.dev(), db.ino()])
    {
        chunk.copy_from_slice(&n.to_be_bytes());
    }
    id
}

fn visit(
    objects: &Path,
    count: &mut usize,
    take: &mut impl FnMut(&Path, u64) -> Result<()>,
) -> Result<()> {
    for dir in fs::read_dir(objects)? {
        *count = count.checked_sub(1).ok_or(Error::Limit)?;
        let dir = dir?;
        let name = dir.file_name();
        let name = name.to_str().ok_or(Error::Repository)?;
        let path = dir.path();
        let kind = dir.file_type()?;
        // Git's own transient state, never an object source: the lock a
        // detached `maintenance run --auto` holds after commit or fetch, and
        // a push's quarantine before its objects migrate. Never opened.
        if (kind.is_file() && name == "maintenance.lock")
            || (kind.is_dir() && name.starts_with("incoming-"))
        {
            continue;
        }
        if !kind.is_dir() {
            return Err(Error::Repository);
        }
        if name == "info" {
            for f in ["alternates", "http-alternates"] {
                absent(&path.join(f))?;
            }
            continue;
        }
        if name != "pack" && !(name.len() == 2 && hex(name)) {
            return Err(Error::Repository);
        }
        directory(&path)?;
        for entry in fs::read_dir(&path)? {
            *count = count.checked_sub(1).ok_or(Error::Limit)?;
            let entry = entry?;
            let filename = entry.file_name();
            let file = filename.to_str().ok_or(Error::Repository)?;
            if !entry.file_type()?.is_file() {
                return Err(Error::Repository);
            }
            // A pack being written by repack, or a loose object being written,
            // before Git renames it into place.
            if file.starts_with(if name == "pack" { ".tmp-" } else { "tmp_obj_" }) {
                continue;
            }
            if name == "pack" {
                if file.ends_with(".promisor") {
                    return Err(Error::Repository);
                }
                let Some((stem, ext)) = file.rsplit_once('.') else {
                    continue;
                };
                if !matches!(ext, "idx" | "pack") {
                    continue;
                }
                if !stem
                    .strip_prefix("pack-")
                    .is_some_and(|s| matches!(s.len(), 40 | 64) && hex(s))
                {
                    return Err(Error::Repository);
                }
            } else if !matches!(file.len(), 38 | 62) || !hex(file) {
                return Err(Error::Repository);
            }
            take(&Path::new(name).join(file), entry.metadata()?.len())?;
        }
    }
    Ok(())
}

// Pin both directories while copying. Enumeration supplies names only. Even
// if a fanout directory is swapped for a symlink, open relative to the
// checked directory descriptors, one component at a time.
pub(in crate::git) fn child(parent: &File, component: &str, dir: bool) -> Result<File> {
    if component.contains('/') || matches!(component, "" | "." | "..") {
        return Err(Error::Repository);
    }
    let name = CString::new(component).map_err(|_| Error::Repository)?;
    let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    if dir {
        flags |= libc::O_DIRECTORY;
    }
    // SAFETY: the parent fd and NUL-terminated name are alive for the call.
    // O_CREAT is absent, and only a newly opened descriptor is adopted.
    #[allow(unsafe_code)]
    let file = unsafe {
        let fd = libc::openat(parent.as_raw_fd(), name.as_ptr(), flags);
        if fd < 0 {
            return Err(Error::Repository);
        }
        File::from_raw_fd(fd)
    };
    if !dir && !file.metadata()?.is_file() {
        return Err(Error::Repository);
    }
    Ok(file)
}

pub(in crate::git) fn copy(
    source: &ReviewDirectory,
    expected: &[u8; 32],
    control: &Path,
    mut bytes: u64,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    let from = Path::new(source.as_str()).join("objects");
    let source_dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source.as_str())?;
    let db = child(&source_dir, "objects", true)?;
    if &identity(&source_dir.metadata()?, &db.metadata()?) != expected {
        return Err(Error::Mapping);
    }
    let to = control.join("objects");
    mkdir(&to)?;
    let mut count = MAX_OBJECTS;
    visit(&from, &mut count, &mut |relative, len| {
        time_left(deadline)?;
        if cancelled() {
            return Err(Error::Directory);
        }
        bytes = bytes.checked_sub(len).ok_or(Error::Limit)?;
        let (dir, object) = relative
            .to_str()
            .and_then(|s| s.split_once('/'))
            .ok_or(Error::Repository)?;
        let fanout = child(&db, dir, true)?;
        let mut file = child(&fanout, object, false)?.take(len);
        let dest = to.join(relative);
        let dir = dest.parent().ok_or(Error::Directory)?;
        if !dir.exists() {
            mkdir(dir)?;
        }
        let mut out = create_file(&dest)?;
        if io::copy(&mut file, &mut out)? != len || file.into_inner().read(&mut [0])? != 0 {
            return Err(Error::Repository);
        }
        Ok(())
    })
}
