//! Offline, detached reviewer checkouts. The caller supplies a trusted private
//! data root and Git executable, and current registration and intake facts.
//! Only object files are copied. Git never opens the selected repository.
//! No settings, remotes, templates, links or Git commands come from the MR.

pub(super) mod checkout;
pub(super) mod objects;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use armageddon_proto::{
    BridgeId, CommitSha, Ref, Timestamp,
    local_api::{
        ReviewMappingId, SessionId,
        agents::review::{ReviewDirectory, ReviewProject, contains_merge_request},
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::mcp::RunRef;

pub use objects::repository;

pub(super) const TIME: Duration = Duration::from_secs(30);
pub(super) const MAX_FILES: usize = 10_000;
pub(super) const MAX_TREE: u64 = 128 << 20;
pub(super) const MAX_BLOB: u64 = 8 << 20;
pub(super) const MAX_DEPTH: usize = 64;
const MAX_OBJECTS: usize = 100_000;
pub(super) const MAX_COPY: u64 = 512 << 20;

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

pub(super) type Result<T> = std::result::Result<T, Error>;

/// The current mapping read by the daemon. The opaque id changes on reconnect.
#[derive(Clone)]
pub struct Mapping {
    pub bridge: BridgeId,
    pub registered_at: Timestamp,
    pub project: ReviewProject,
    pub repository: [u8; 32],
}

/// Durable identity, with no local paths. Compare against a fresh mapping on
/// every admission, including after a restart.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub bridge: BridgeId,
    pub registered_at: Timestamp,
    pub project: Ref,
    pub mapping: ReviewMappingId,
    pub repository: [u8; 32],
    pub change: Ref,
    pub head: CommitSha,
    pub session: SessionId,
}

impl Binding {
    fn check(&self, current: &Mapping) -> Result<()> {
        if self.bridge != current.bridge
            || self.registered_at != current.registered_at
            || self.mapping != current.project.id
            || self.project != current.project.project
            || self.repository != current.repository
            || !contains_merge_request(&self.project, &self.change)
        {
            return Err(Error::Mapping);
        }
        if !matches!(self.head.as_str().len(), 40 | 64) {
            return Err(Error::Commit);
        }
        if repository(&current.project.directory)? != self.repository {
            return Err(Error::Mapping);
        }
        Ok(())
    }
}

fn directory(path: &Path) -> Result<fs::Metadata> {
    let m = path.symlink_metadata()?;
    if !path.is_absolute() || !m.is_dir() || path.canonicalize()? != path {
        return Err(Error::Directory);
    }
    Ok(m)
}

pub(super) fn private(path: &Path) -> Result<()> {
    let m = directory(path)?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    #[allow(unsafe_code)]
    let uid = unsafe { libc::geteuid() };
    if m.uid() != uid || m.mode() & 0o077 != 0 {
        return Err(Error::Directory);
    }
    Ok(())
}

pub(super) fn mkdir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}

pub(super) fn create_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}

pub(super) fn regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Directory);
    }
    Ok(file)
}

pub(super) fn time_left(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        Err(Error::Limit)
    } else {
        Ok(())
    }
}

/// Bind the final snapshot and its private lock to this session. Enumeration
/// is bounded even if someone has since replaced part of the checkout.
pub(super) struct Seal {
    hash: Sha256,
    entries: usize,
    bytes: u64,
    deadline: Instant,
}

impl Seal {
    fn visit(&mut self, path: &Path, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH + 4 {
            return Err(Error::Limit);
        }
        let mut children = Vec::new();
        for entry in fs::read_dir(path)? {
            self.entries = self.entries.checked_sub(1).ok_or(Error::Limit)?;
            children.push(entry?.path());
        }
        children.sort_unstable();
        for child in children {
            time_left(self.deadline)?;
            let meta = child.symlink_metadata()?;
            let name = child
                .file_name()
                .ok_or(Error::Directory)?
                .as_encoded_bytes();
            self.hash.update((name.len() as u64).to_be_bytes());
            self.hash.update(name);
            self.hash.update(meta.mode().to_be_bytes());
            self.hash.update(meta.dev().to_be_bytes());
            self.hash.update(meta.ino().to_be_bytes());
            if meta.is_dir() {
                self.visit(&child, depth + 1)?;
            } else if meta.is_file() && meta.nlink() == 1 {
                self.hash.update(meta.len().to_be_bytes());
                self.bytes = self.bytes.checked_sub(meta.len()).ok_or(Error::Limit)?;
                let mut file = regular(&child)?.take(meta.len() + 1);
                let mut buf = [0u8; 8192];
                loop {
                    time_left(self.deadline)?;
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    self.hash.update(&buf[..n]);
                }
                if file.limit() != 1 {
                    return Err(Error::Directory);
                }
            } else {
                return Err(Error::Directory);
            }
        }
        self.hash.update(0u64.to_be_bytes());
        Ok(())
    }

    fn of(path: &Path, binding: &Binding, deadline: Instant) -> Result<[u8; 32]> {
        let prefix = serde_json::to_vec(binding).map_err(|_| Error::Mapping)?;
        Self::digest(path, &prefix, MAX_TREE + 32, deadline)
    }

    pub(super) fn digest(
        path: &Path,
        prefix: &[u8],
        bytes: u64,
        deadline: Instant,
    ) -> Result<[u8; 32]> {
        let mut seal = Self {
            hash: Sha256::new(),
            entries: MAX_FILES * 2 + 2,
            bytes,
            deadline,
        };
        seal.hash.update(prefix);
        seal.visit(path, 0)?;
        time_left(deadline)?;
        Ok(seal.hash.finalize().into())
    }
}

/// Keep this in trusted local storage. Only the session id forms part of the
/// path. No directory name from the repository, event or saved cwd is used.
#[derive(Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub binding: Binding,
    owner: (u64, u64),
    seal: [u8; 32],
}

fn path(data: &Path, session: &SessionId) -> PathBuf {
    data.join("worktrees").join(format!("review-{session}"))
}

/// A reviewer's cwd: the checkout's tree, by name only.
pub(crate) fn tree(data: &Path, session: &SessionId) -> PathBuf {
    path(data, session).join("tree")
}

pub(super) fn owner(path: &Path) -> Result<(u64, u64)> {
    private(path)?;
    let m = path.symlink_metadata()?;
    Ok((m.dev(), m.ino()))
}

/// Durable proof of an unfinished private directory. Written before any
/// Git data enters it. No directory supplied by the event or the database.
#[derive(Clone, Serialize, Deserialize)]
pub struct CheckoutOwner {
    session: SessionId,
    owner: (u64, u64),
    generation: [u8; 32],
}

impl CheckoutOwner {
    /// The session that created this staging directory.
    pub fn session(&self) -> &SessionId {
        &self.session
    }

    pub(crate) fn remove(&self, data: &Path, session: &SessionId) -> Result<()> {
        if &self.session != session {
            return Err(Error::Mapping);
        }
        let dir = path(data, session);
        private(&data.join("worktrees"))?;
        if owner(&dir)? != self.owner {
            return Err(Error::Directory);
        }
        let lock = regular(&dir.join("lock"))?;
        lock.try_lock().map_err(|_| Error::Busy)?;
        let mut lock = CheckoutLock(lock);
        let mut token = [0; 32];
        lock.0.read_exact(&mut token)?;
        if token != self.generation
            || lock.0.metadata()?.len() != 32
            || lock.0.metadata()?.ino() != dir.join("lock").symlink_metadata()?.ino()
            || owner(&dir)? != self.owner
        {
            return Err(Error::Directory);
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}

/// A crash between verified deletion and its acknowledgement is harmless.
pub(crate) fn absent(data: &Path, session: &SessionId) -> Result<bool> {
    private(&data.join("worktrees"))?;
    match path(data, session).symlink_metadata() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

pub(super) struct Staging {
    dir: PathBuf,
    owner: (u64, u64),
    keep: bool,
}

impl Staging {
    pub(super) fn create(dir: PathBuf) -> Result<Self> {
        mkdir(&dir)?;
        Ok(Self {
            owner: owner(&dir)?,
            dir,
            keep: false,
        })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.keep && owner(&self.dir) == Ok(self.owner) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Prepare off the runtime workers. Dropping the caller cancels Git and
/// leaves staging cleanup to the worker. Never overwrite an existing session.
pub async fn create(
    data: &Path,
    git: &Path,
    current: Mapping,
    binding: Binding,
) -> Result<Receipt> {
    create_tracked(data, git, current, (), binding, |_| async { true }).await
}

pub(crate) async fn create_tracked<F, Fut>(
    data: &Path,
    git: &Path,
    current: Mapping,
    guard: impl Send + 'static,
    binding: Binding,
    checkpoint: F,
) -> Result<Receipt>
where
    F: FnOnce(CheckoutOwner) -> Fut + Send + 'static,
    Fut: Future<Output = bool> + Send,
{
    let data = data.to_owned();
    let git = git.to_owned();
    let deadline = Instant::now() + TIME;
    let (mut reply, receive) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        // Cancelled callers cannot free another worker while this one drains.
        let _guard = guard;
        let result: Result<(Staging, Receipt)> = (|| {
            time_left(deadline)?;
            if reply.is_closed() {
                return Err(Error::Directory);
            }
            binding.check(&current)?;
            let source = &current.project.directory;
            directory(&data)?;
            let root = data.join("worktrees");
            if root.starts_with(source.as_str()) || Path::new(source.as_str()).starts_with(&root) {
                return Err(Error::Directory);
            }
            match mkdir(&root) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
            private(&root)?;
            let stage = Staging::create(path(&data, &binding.session))?;
            let mut generation = [0u8; 32];
            getrandom::fill(&mut generation).map_err(|_| Error::Directory)?;
            let mut file = create_file(&stage.dir.join("lock"))?;
            file.try_lock().map_err(|_| Error::Busy)?;
            file.write_all(&generation)?;
            let _creating = CheckoutLock(file);
            let proof = CheckoutOwner {
                session: binding.session.clone(),
                owner: stage.owner,
                generation,
            };
            let ready = tokio::runtime::Handle::current().block_on(async {
                tokio::select! {
                    _ = reply.closed() => false,
                    _ = tokio::time::sleep_until(deadline.into()) => false,
                    ready = checkpoint(proof) => ready,
                }
            });
            if !ready {
                return Err(Error::Mapping);
            }
            let control = stage.dir.join("meta");
            mkdir(&control)?;
            objects::copy(
                source,
                &binding.repository,
                &control,
                MAX_COPY,
                deadline,
                || reply.is_closed(),
            )?;
            binding.check(&current)?;
            tokio::runtime::Handle::current().block_on(async {
                tokio::select! {
                    _ = reply.closed() => Err(Error::Directory),
                    _ = tokio::time::sleep_until(deadline.into()) => Err(Error::Limit),
                    result = checkout::populate(&git,&stage.dir,&binding.head) => result,
                }
            })?;
            binding.check(&current)?;
            let seal = Seal::of(&stage.dir, &binding, deadline)?;
            let receipt = Receipt {
                binding,
                owner: stage.owner,
                seal,
            };
            Ok((stage, receipt))
        })();
        // A caller can disappear even after send succeeds. Let the receiver
        // take ownership only when it actually consumes the receipt.
        let _ = reply.send(result);
    });
    let (mut stage, receipt) = tokio::time::timeout_at(deadline.into(), receive)
        .await
        .map_err(|_| Error::Limit)?
        .map_err(|_| Error::Directory)??;
    stage.keep = true;
    Ok(receipt)
}

/// Keep until this run's last reader has exited. Dropping releases only its
/// lock. The next run must prove both identities and the contents again.
pub struct Lease {
    lock: CheckoutLock,
    cwd: PathBuf,
    run: RunRef,
    binding: Binding,
}

impl Lease {
    pub fn run(&self) -> &RunRef {
        &self.run
    }

    pub(crate) fn binding(&self) -> &Binding {
        &self.binding
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
}

// A concurrent fork can hold another descriptor for the same open file
// until exec. Explicitly unlock on all exits, including failed seal checks.
pub(super) struct CheckoutLock(pub(super) File);

impl Drop for CheckoutLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
#[test]
fn a_descriptor_inherited_until_exec_cannot_extend_the_lease() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("lock");
    let file = File::create(&path)?;
    file.try_lock()?;
    let inherited = file.try_clone()?;
    let next = File::open(&path)?;
    assert!(next.try_lock().is_err());
    drop(CheckoutLock(file));
    next.try_lock()?;
    drop(inherited);
    Ok(())
}

impl Receipt {
    fn lock(&self, data: &Path) -> Result<(PathBuf, CheckoutLock)> {
        let dir = path(data, &self.binding.session);
        private(&data.join("worktrees"))?;
        if owner(&dir)? != self.owner {
            return Err(Error::Directory);
        }
        let lock = regular(&dir.join("lock"))?;
        lock.try_lock().map_err(|_| Error::Busy)?;
        let lock = CheckoutLock(lock);
        self.verify_lock(&dir, &lock)?;
        Ok((dir, lock))
    }

    fn verify_lock(&self, dir: &Path, lock: &CheckoutLock) -> Result<()> {
        let held = lock.0.metadata()?;
        let current = dir.join("lock").symlink_metadata()?;
        if held.ino() != current.ino()
            || held.dev() != current.dev()
            || owner(dir)? != self.owner
            || Seal::of(dir, &self.binding, Instant::now() + TIME)? != self.seal
        {
            return Err(Error::Directory);
        }
        Ok(())
    }

    /// A writer acknowledgement can be delayed. Keep the same lock across
    /// the transaction and recheck both ends of the mapping before exec.
    pub(crate) fn recheck(&self, data: &Path, current: &Mapping, lease: &Lease) -> Result<()> {
        if lease.binding != self.binding {
            return Err(Error::Mapping);
        }
        private(&data.join("worktrees"))?;
        self.verify_lock(&path(data, &self.binding.session), &lease.lock)?;
        self.binding.check(current)
    }

    /// On a blocking worker, just before launch. Supply the current session
    /// binding from the writer, never one chosen by a tool.
    pub fn acquire(
        &self,
        data: &Path,
        current: &Mapping,
        binding: &Binding,
        run: RunRef,
    ) -> Result<Lease> {
        if &self.binding != binding
            || !run
                .0
                .strip_prefix(binding.session.as_str())
                .and_then(|s| s.strip_prefix('/'))
                .is_some_and(|id| !id.is_empty() && !id.contains('/'))
        {
            return Err(Error::Mapping);
        }
        binding.check(current)?;
        let (dir, lock) = self.lock(data)?;
        binding.check(current)?;
        Ok(Lease {
            lock,
            cwd: dir.join("tree"),
            binding: binding.clone(),
            run,
        })
    }

    /// Only after the daemon has ruled out any live owner, including across
    /// restart. Never prune by age or follow a stored checkout path.
    pub fn remove(&self, data: &Path) -> Result<()> {
        let (dir, _lock) = self.lock(data)?;
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
