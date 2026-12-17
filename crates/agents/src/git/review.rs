//! Check explicit local bare repositories without opening them in Git.
mod objects;

use armageddon_proto::local_api::agents::review::ReviewDirectory;
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub use objects::repository;
const MAX_OBJECTS: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Choose a local bare repository with its own object store.")]
    Repository,
    #[error("The connected project or review request has changed.")]
    Mapping,
    #[error("The exact review commit is unavailable locally.")]
    Commit,
    #[error("This tree cannot be represented safely for review.")]
    Tree,
    #[error("This review exceeds the local checkout limits.")]
    Limit,
    #[error("The review checkout is unavailable or has changed.")]
    Directory,
    #[error("The review checkout is in use.")]
    Busy,
    #[error("Git could not prepare this review.")]
    Git,
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Directory
    }
}

type Result<T> = std::result::Result<T, Error>;

fn directory(path: &Path) -> Result<fs::Metadata> {
    let m = path.symlink_metadata()?;
    if !path.is_absolute() || !m.is_dir() || path.canonicalize()? != path {
        return Err(Error::Directory);
    }
    Ok(m)
}

fn regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Directory);
    }
    Ok(file)
}
