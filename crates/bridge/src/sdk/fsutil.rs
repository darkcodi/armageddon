//! Files that survive a power cut: written whole or not at all, owner-only.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Mode of every file the SDK writes: the owner's alone (SPEC §7.2's state folder is `0700`).
pub(crate) const FILE_MODE: u32 = 0o600;
/// Mode of every folder the SDK makes.
pub(crate) const DIR_MODE: u32 = 0o700;

/// Makes `dir` (and its parents) with mode `0700` if it is missing, rejects symlinks and
/// non-directories, tightens an existing directory's mode to `0700`, and makes a new entry
/// durable.
pub(crate) fn ensure_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "state directory must not be a symlink",
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "state path is not a directory",
                ));
            }
            if (meta.permissions().mode() & 0o777) != DIR_MODE {
                fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))?;
            }
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))?;
    if let Some(parent) = dir.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Makes the entries of `dir` durable: a new or removed file's name, which `sync_data` on the
/// file doesn't persist. Folders some filesystems can't sync are left as they are.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    match File::open(dir)?.sync_all() {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Creates `path` new, owner-only, or opens it for appending, refusing symlinks.
pub(crate) fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .mode(FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Opens a fresh temporary file at `temp`, refusing symlinks and unlinking a stale regular
/// file left by a prior crash.
fn create_temp(temp: &Path) -> io::Result<File> {
    match fs::symlink_metadata(temp) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "temporary file path must not be a symlink",
                ));
            }
            if meta.is_file() {
                fs::remove_file(temp)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "temporary file path is not a regular file",
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(temp)
}

/// Replaces `path` with `bytes`, durably and whole: a temporary file, synced, renamed over it,
/// and the folder synced. After a crash the file is the old one or the new one.
pub(crate) fn write_durably(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = temp_path(path);
    let mut file = create_temp(&temp)?;
    let write = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = write {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    fs::rename(&temp, path)?;
    sync_dir(parent(path))
}

/// Replaces `path` with `bytes` whole, without syncing: after a power cut it may be the old
/// file, the new one, empty or missing, and the reader copes with each.
pub(crate) fn write_lightly(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = temp_path(path);
    let mut file = create_temp(&temp)?;
    let write = file.write_all(bytes);
    drop(file);
    if let Err(e) = write {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    fs::rename(&temp, path)
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_durable_file_is_owner_only_and_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_durably(&path, b"one").unwrap();
        write_durably(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!dir.path().join("settings.json.tmp").exists());
    }

    #[test]
    fn a_missing_folder_is_made_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("a/b");
        ensure_dir(&state).unwrap();
        let mode = fs::metadata(&state).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn ensure_dir_tightens_existing_dir_and_rejects_symlinks_and_files() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();

        // Existing loose directory is tightened to 0700.
        let loose = dir.path().join("loose");
        fs::create_dir(&loose).unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_dir(&loose).unwrap();
        let mode = fs::metadata(&loose).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        // Symlink to a real directory is refused.
        let link = dir.path().join("link");
        symlink(&loose, &link).unwrap();
        let err = ensure_dir(&link).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Regular file at state path is refused.
        let file = dir.path().join("not-a-dir");
        fs::write(&file, b"x").unwrap();
        assert!(ensure_dir(&file).is_err());
    }

    #[test]
    fn writes_and_append_refuse_symlinks_and_recover_stale_regular_temp() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside");
        fs::write(&target, b"untouched").unwrap();

        // Planted symlink at `*.tmp` is refused by both `write_durably` and `write_lightly`.
        let path = dir.path().join("settings.json");
        let tmp = temp_path(&path);
        symlink(&target, &tmp).unwrap();
        assert!(write_durably(&path, b"evil").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
        assert!(write_lightly(&path, b"evil").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
        fs::remove_file(&tmp).unwrap();

        // A stale regular temp file from a crash is unlinked and replaced cleanly.
        fs::write(&tmp, b"stale").unwrap();
        write_durably(&path, b"fresh").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"fresh");
        fs::write(&tmp, b"stale2").unwrap();
        write_lightly(&path, b"fresh2").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"fresh2");

        // `open_append` refuses a symlink without modifying the target.
        let log_link = dir.path().join("outbox.log");
        symlink(&target, &log_link).unwrap();
        assert!(open_append(&log_link).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
    }
}
