//! Local preparation only. The writer reserves a fresh session, supplies its
//! current Coder opt-in and checked failure, and keeps receipts privately.
//! No checkout, lock or branch is permission to launch or publish.
//!
//! Only the tree may later be editable by a Coder. The caller must isolate
//! the sibling administration and keep the lock until the last writer exits.
pub mod changes;
pub mod commit;
mod pack;
pub mod push;
mod remove;

pub use remove::{Progress, Step, listed, remove_unowned};

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use armageddon_proto::{
    local_api::{SessionId, agents::review::ReviewDirectory},
    text::is_escaped,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::review::{
    self, CheckoutLock, MAX_COPY, MAX_TREE, Seal, Staging, TIME, create_file, mkdir, objects,
    owner, private, regular, repository, time_left,
};
use crate::{
    mcp::RunRef,
    playbook::coder::plan::{Binding, Setup, checked_branch},
};

// Simultaneous file payloads, even during preparation. Reserve 32 MiB for
// indexes (8 MiB listing, <=20,002 objects), lock, pointer and small refs.
const OVERHEAD: u64 = 32 << 20;
const COPY: u64 = MAX_COPY - MAX_TREE - pack::PACK - OVERHEAD;
const POINTER: u64 = 4096;
const ADMIN: u64 = pack::PACK + OVERHEAD - POINTER - 32;
use crate::fdtree::Id;
type Digest32 = [u8; 32];
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The approved local fix or its source has changed.")]
    Binding,
    #[error("The private checkout is unavailable or has changed.")]
    Directory,
    #[error("The private checkout is in use.")]
    Busy,
    #[error("The exact commit could not be prepared locally.")]
    Commit,
    #[error("The local fix exceeds the checkout limits.")]
    Limit,
    #[error("The complete local changes cannot be reviewed safely.")]
    Changes,
    #[error("The local files differ from the reviewed changes.")]
    Changed,
    #[error("The commit author's name or email cannot be used exactly.")]
    Signature,
    #[error("This fix changes a file Git LFS keeps, which can't be pushed from here.")]
    Lfs,
    #[error(
        "Git is too old or couldn't report its version (Armageddon's Coder needs git 2.32.0 or newer)."
    )]
    GitVersion,
}

impl From<review::Error> for Error {
    fn from(err: review::Error) -> Self {
        match err {
            review::Error::Repository | review::Error::Mapping => Self::Binding,
            review::Error::Commit | review::Error::Tree | review::Error::Git => Self::Commit,
            review::Error::Limit => Self::Limit,
            review::Error::Busy => Self::Busy,
            review::Error::Directory => Self::Directory,
        }
    }
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Directory
    }
}

/// Explicitly selected bare source and current Coder-specific settings.
#[derive(Clone)]
pub struct Source {
    pub directory: ReviewDirectory,
    pub current: Setup,
}

impl Source {
    fn check(&self, root: &Path) -> Result<()> {
        private(root)?;
        let src = Path::new(self.directory.as_str());
        if root.starts_with(src)
            || src.starts_with(root)
            || repository(&self.directory)? != self.current.repository
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub(crate) fn identity(&self, binding: &Binding) -> Result<Digest32> {
        let head = binding.candidate.head.as_str();
        if self.current != binding.setup
            || !matches!(head.len(), 40 | 64)
            || !head
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || checked_branch(&binding.candidate, &self.current).map_err(|_| Error::Binding)?
                != binding.branch
        {
            return Err(Error::Binding);
        }
        let mut hash = Sha256::new();
        hash.update(b"armageddon/coder/checkout/v1\0");
        let mut data = vec![0; 128 << 10];
        let mut writer = io::Cursor::new(data.as_mut_slice());
        serde_json::to_writer(&mut writer, binding).map_err(|_| Error::Limit)?;
        let size = writer.position() as usize;
        data.truncate(size);
        hash.update(data);
        Ok(hash.finalize().into())
    }
}

fn path(root: &Path, session: &SessionId) -> PathBuf {
    root.join(format!("coder-{session}"))
}

/// A Coder's cwd: the checkout's tree, by name only.
pub(crate) fn tree(root: &Path, session: &SessionId) -> PathBuf {
    path(root, session).join("tree")
}

fn file_id(path: &Path) -> Result<Id> {
    let m = path.symlink_metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.mode() & 0o077 != 0 {
        return Err(Error::Directory);
    }
    Ok((m.dev(), m.ino()))
}

fn lock(file: File) -> Result<CheckoutLock> {
    file.try_lock().map_err(|_| Error::Busy)?;
    Ok(CheckoutLock(file))
}

/// Checkpoint before copying. A checkpoint without a final receipt is an
/// incomplete preparation. Leave it alone, never adopt it by name.
#[derive(Clone, Serialize, Deserialize)]
pub struct Owner {
    session: SessionId,
    binding: Digest32,
    directory: Id,
    lock: Id,
    generation: Digest32,
}

impl Owner {
    pub fn session(&self) -> &SessionId {
        &self.session
    }

    fn verify(&self, dir: &Path, held: &CheckoutLock) -> Result<()> {
        let m = held.0.metadata()?;
        let file = dir.join("lock");
        let mut bytes = [0; 32];
        if owner(dir)? != self.directory
            || self.lock != (m.dev(), m.ino())
            || file_id(&file)? != self.lock
            || m.len() != 32
        {
            return Err(Error::Directory);
        }
        regular(&file)?.read_exact(&mut bytes)?;
        if bytes != self.generation {
            return Err(Error::Directory);
        }
        Ok(())
    }
}

/// Only a fully prepared checkout gets a receipt. Keep it in trusted storage.
#[derive(Clone, Serialize, Deserialize)]
pub struct Receipt {
    owner: Owner,
    tree: Id,
    meta: Id,
    pointer: Id,
    admin: Digest32,
    original: Digest32,
}

/// Run off the runtime workers. Cancellation never rolls back a branch or
/// removes an editable tree. Only the temporary object copy is disposable.
pub async fn create<F, Fut>(
    root: &Path,
    git: &Path,
    source: Source,
    binding: &Binding,
    checkpoint: F,
) -> Result<Receipt>
where
    F: FnOnce(Owner) -> Fut + Send + 'static,
    Fut: Future<Output = bool> + Send,
{
    let binding_id = source.identity(binding)?;
    if !git.is_absolute() {
        return Err(Error::Directory);
    }
    super::version::check(git)
        .await
        .map_err(|_| Error::GitVersion)?;
    let branch = binding.branch.clone();
    let root = root.to_owned();
    let git = git.to_owned();
    let deadline = Instant::now() + TIME;
    let (mut reply, receive) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let result = (|| -> Result<Receipt> {
            source.check(&root)?;
            time_left(deadline)?;
            let session = source.current.session.clone();
            let dir = path(&root, &session);
            let meta = dir.join("meta");
            let tree = dir.join("tree");
            let name = meta.to_str().ok_or(Error::Directory)?;
            if !git.is_absolute()
                || name.chars().any(is_escaped)
                || name.len() + 9 > POINTER as usize
                || reply.is_closed()
            {
                return Err(Error::Directory);
            }
            mkdir(&dir)?;
            let mut generation = [0; 32];
            getrandom::fill(&mut generation).map_err(|_| Error::Directory)?;
            let file = dir.join("lock");
            let mut held = lock(create_file(&file)?)?;
            held.0.write_all(&generation)?;
            let proof = Owner {
                session,
                binding: binding_id,
                directory: owner(&dir)?,
                lock: file_id(&file)?,
                generation,
            };
            let runtime = tokio::runtime::Handle::current();
            let ready = runtime.block_on(async {
                tokio::select! {
                    biased;
                    _ = reply.closed() => false,
                    _ = tokio::time::sleep_until(deadline.into()) => false,
                    ok = checkpoint(proof.clone()) => ok,
                }
            });
            if !ready {
                return Err(Error::Binding);
            }
            proof.verify(&dir, &held)?;
            source.check(&root)?;
            mkdir(&meta)?;
            let scratch = dir.join("scratch");
            let temporary = Staging::create(scratch.clone())?;
            objects::copy(
                &source.directory,
                &source.current.repository,
                &scratch,
                COPY,
                deadline,
                || reply.is_closed(),
            )?;
            runtime.block_on(async {
                tokio::select! {
                    biased;
                    _ = reply.closed() => Err(Error::Directory),
                    _ = tokio::time::sleep_until(deadline.into()) => Err(Error::Limit),
                    result = pack::populate(&git,&dir,&source.current.verified_head,&branch) => result.map_err(Error::from),
                }
            })?;
            drop(temporary);
            let receipt = Receipt {
                owner: proof,
                tree: owner(&tree)?,
                meta: owner(&meta)?,
                pointer: file_id(&tree.join(".git"))?,
                admin: Seal::digest(&meta, &binding_id, ADMIN, deadline)?,
                original: Seal::digest(&tree, &binding_id, MAX_TREE + POINTER, deadline)?,
            };
            receipt.check_dirs(&dir, &held)?;
            source.check(&root)?;
            time_left(deadline)?;
            Ok(receipt)
        })();
        let _ = reply.send(result);
    });
    tokio::time::timeout_at(deadline.into(), receive)
        .await
        .map_err(|_| Error::Limit)?
        .map_err(|_| Error::Directory)?
}

/// Exclusive access to a parked tree. Its contents are untrusted. A later
/// diff must bound and validate all edits, including untracked files.
pub struct Parked {
    lock: Arc<CheckoutLock>,
    cwd: PathBuf,
}

impl Parked {
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
}

/// Only a pristine checkout can be leased for a fresh run.
pub struct Lease {
    parked: Parked,
    run: RunRef,
}

impl Lease {
    pub fn cwd(&self) -> &Path {
        self.parked.cwd()
    }
    pub fn run(&self) -> &RunRef {
        &self.run
    }

    /// Transfer the existing lock only after the driver has reaped every editor.
    pub(crate) fn park(self) -> Parked {
        self.parked
    }
}

impl Receipt {
    pub fn session(&self) -> &SessionId {
        &self.owner.session
    }

    fn check_dirs(&self, dir: &Path, held: &CheckoutLock) -> Result<()> {
        self.owner.verify(dir, held)?;
        let tree = dir.join("tree");
        let meta = dir.join("meta");
        for entry in fs::read_dir(dir)? {
            if !matches!(
                entry?.file_name().to_str(),
                Some("lock" | "meta" | "tree" | "commit" | "push" | "attrs")
            ) {
                return Err(Error::Directory);
            }
        }
        if self.tree != owner(&tree)?
            || self.meta != owner(&meta)?
            || self.pointer != file_id(&tree.join(".git"))?
        {
            return Err(Error::Directory);
        }
        super::check_link(&tree, &meta)?;
        Ok(())
    }

    fn verify(
        &self,
        root: &Path,
        source: &Source,
        binding: &Binding,
        parked: &Parked,
        pristine: bool,
    ) -> Result<()> {
        let deadline = Instant::now() + TIME;
        let dir = path(root, &binding.setup.session);
        let stamp = source.identity(binding)?;
        if stamp != self.owner.binding
            || binding.setup.session != self.owner.session
            || parked.cwd != dir.join("tree")
        {
            return Err(Error::Binding);
        }
        self.check_dirs(&dir, &parked.lock)?;
        if self.admin != Seal::digest(&dir.join("meta"), &stamp, ADMIN, deadline)?
            || (pristine
                && self.original
                    != Seal::digest(&parked.cwd, &stamp, MAX_TREE + POINTER, deadline)?)
        {
            return Err(Error::Directory);
        }
        source.check(root)?;
        self.check_dirs(&dir, &parked.lock)?;
        time_left(deadline)?;
        Ok(())
    }

    fn take(&self, root: &Path) -> Result<Parked> {
        private(root)?;
        let dir = path(root, &self.owner.session);
        if owner(&dir)? != self.owner.directory || file_id(&dir.join("lock"))? != self.owner.lock {
            return Err(Error::Directory);
        }
        Ok(Parked {
            lock: Arc::new(lock(regular(&dir.join("lock"))?)?),
            cwd: dir.join("tree"),
        })
    }

    /// Blocking worker only. The writer must first rule out a surviving
    /// process or an unresolved start. This never grants a new run.
    pub fn recover(&self, root: &Path, source: &Source, binding: &Binding) -> Result<Parked> {
        let parked = self.take(root)?;
        self.verify(root, source, binding, &parked, false)?;
        Ok(parked)
    }

    /// Blocking worker only, for a writer-reserved session and run.
    pub fn acquire(
        &self,
        root: &Path,
        source: &Source,
        binding: &Binding,
        run: RunRef,
    ) -> Result<Lease> {
        let lease = Lease {
            parked: self.take(root)?,
            run,
        };
        self.recheck(root, source, binding, &lease)?;
        Ok(lease)
    }

    /// Keep this same lease across writer awaits and until exit.
    pub fn recheck(
        &self,
        root: &Path,
        source: &Source,
        binding: &Binding,
        lease: &Lease,
    ) -> Result<()> {
        if !lease
            .run
            .0
            .strip_prefix(binding.setup.session.as_str())
            .and_then(|s| s.strip_prefix('/'))
            .is_some_and(|suffix| !suffix.is_empty() && !suffix.contains('/'))
        {
            return Err(Error::Binding);
        }
        self.verify(root, source, binding, &lease.parked, true)
    }
}

impl From<crate::fdtree::Changed> for Error {
    fn from(_: crate::fdtree::Changed) -> Self {
        Self::Directory
    }
}
