//! Inspect the explicit bare source without asking Git to discover or open it.
//! Only ordinary loose objects and pack/index pairs enter the private copy.

use super::{Error, MAX_OBJECTS, Result, ReviewDirectory, directory, regular};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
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
    let mut id = [0; 32];
    for (chunk, n) in id
        .chunks_mut(8)
        .zip([repo.dev(), repo.ino(), db.dev(), db.ino()])
    {
        chunk.copy_from_slice(&n.to_be_bytes());
    }
    Ok(id)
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
        if !dir.file_type()?.is_dir() {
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
