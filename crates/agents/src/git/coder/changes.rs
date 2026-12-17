//! A complete local review of the parked files. Inclusion here says only
//! that the person must see a change. It never selects files for publication.
//! Paths and code are private and untrusted, including ignored files.
mod scan;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    time::Instant,
};

use armageddon_proto::{
    local_api::agents::transcript::{MAX_DIFF_LINE_CHARS, MAX_DIFF_LINES, MAX_TOOL_PATH_CHARS},
    requests::FileStatus,
    text::is_escaped,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Binding, Digest32, Error, Parked, Receipt, Result, Source, TIME, path};
use crate::git::review::{self, checkout::Git, time_left};
use scan::Inventory;

const MAX_CHANGED: usize = 64;
const MAX_INPUT: usize = 1 << 20;
const MAX_REVIEW: usize = 256 << 10;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FileIdentity {
    pub executable: bool,
    pub bytes: u64,
    pub sha256: [u8; 32],
}

impl FileIdentity {
    pub(super) fn of(executable: bool, bytes: &[u8]) -> Self {
        Self {
            executable,
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Ending {
    Lf,
    CrLf,
    None,
}

#[derive(Clone, Serialize)]
pub struct Line {
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
    pub ending: Ending,
}

/// One contiguous hunk per changed file. Empty additions, empty deletions
/// and mode-only changes are distinguished by their two sides and status.
#[derive(Clone, Serialize)]
pub struct Change {
    pub path: String,
    pub status: FileStatus,
    pub old: Option<FileIdentity>,
    pub new: Option<FileIdentity>,
    pub lines: Vec<Line>,
}

pub struct Changes {
    pub(super) identity: Digest32,
    pub(super) files: Vec<Change>,
}

impl Changes {
    pub fn files(&self) -> &[Change] {
        &self.files
    }

    /// Recompute under a new exclusive check immediately before relying on
    /// the review. This value alone neither authorizes nor freezes anything.
    pub fn identity(&self) -> [u8; 32] {
        self.identity
    }
}

fn check_path(path: &str) -> Result<()> {
    if path.chars().count() > MAX_TOOL_PATH_CHARS {
        return Err(Error::Limit);
    }
    if path.chars().any(is_escaped)
        || path.contains('\\')
        || path.split('/').any(|s| {
            s.is_empty() || s.trim() != s || s.ends_with('.') || s.eq_ignore_ascii_case(".git")
        })
    {
        return Err(Error::Changes);
    }
    Ok(())
}

fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

fn identity(receipt: &Receipt, inventory: &Inventory, files: &[Change]) -> Result<Digest32> {
    let mut hash = Sha256::new();
    hash.update(b"armageddon/coder/changes/v1\0");
    field(&mut hash, &receipt.owner.binding);
    field(&mut hash, &receipt.owner.generation);
    hash.update((inventory.files.len() as u64).to_be_bytes());
    for (name, file) in &inventory.files {
        field(&mut hash, name.as_bytes());
        hash.update([u8::from(file.executable)]);
        hash.update(file.bytes.to_be_bytes());
        hash.update(file.sha256);
    }
    // Enforce the bound including escaping, headers and every line number.
    let mut buffer = vec![0; MAX_REVIEW];
    let mut writer = io::Cursor::new(buffer.as_mut_slice());
    serde_json::to_writer(&mut writer, files).map_err(|_| Error::Limit)?;
    let used = writer.position() as usize;
    buffer.truncate(used);
    field(&mut hash, &buffer);
    Ok(hash.finalize().into())
}

struct Edit {
    old: Option<FileIdentity>,
    before: Vec<u8>,
    after: Vec<u8>,
}

struct Pending {
    edits: BTreeMap<String, Edit>,
    remaining: usize,
}

impl Pending {
    fn note(
        &mut self,
        path: &str,
        original: Option<(FileIdentity, &[u8])>,
        current: Option<&FileIdentity>,
    ) -> review::Result<()> {
        if self.edits.len() >= MAX_CHANGED {
            return Err(review::Error::Limit);
        }
        let before = original.map_or(&[][..], |(_, bytes)| bytes);
        let cost = before.len() + current.map_or(0, |f| f.bytes as usize);
        self.remaining = self
            .remaining
            .checked_sub(cost)
            .ok_or(review::Error::Limit)?;
        let edit = Edit {
            old: original.map(|(id, _)| id),
            before: before.to_vec(),
            after: Vec::new(),
        };
        if self.edits.insert(path.to_owned(), edit).is_some() {
            return Err(review::Error::Tree);
        }
        Ok(())
    }

    async fn compare(git: &Git<'_>, head: &str, inventory: &Inventory) -> Result<Self> {
        let mut pending = Self {
            edits: BTreeMap::new(),
            remaining: MAX_INPUT,
        };
        let mut aliases = BTreeMap::new();
        for path in inventory.paths() {
            if aliases
                .insert(path.to_lowercase(), path.to_owned())
                .is_some()
            {
                return Err(Error::Changes);
            }
        }
        let mut base = BTreeSet::new();
        git.visit(head, |path, _, blob| {
            check_path(path).map_err(|_| review::Error::Tree)?;
            if !base.insert(path.to_owned())
                || aliases
                    .insert(path.to_lowercase(), path.to_owned())
                    .is_some_and(|p| p != path)
                || (inventory.contains(path)
                    && blob.is_some() != inventory.files.contains_key(path))
            {
                return Err(review::Error::Tree);
            }
            if let Some((executable, bytes)) = blob {
                let old = FileIdentity::of(executable, bytes);
                let new = inventory.files.get(path);
                if Some(&old) != new {
                    pending.note(path, Some((old, bytes)), new)?;
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| match e {
            review::Error::Tree => Error::Changes,
            _ => e.into(),
        })?;
        for (path, id) in &inventory.files {
            if !base.contains(path) {
                pending.note(path, None, Some(id))?;
            }
        }
        Ok(pending)
    }

    fn finish(self, inventory: &Inventory) -> Result<(Vec<Change>, After)> {
        let mut left = MAX_DIFF_LINES;
        let mut after = BTreeMap::new();
        let files = self
            .edits
            .into_iter()
            .map(|(path, edit)| {
                let new = inventory.files.get(&path).copied();
                let status = match (edit.old, new) {
                    (None, Some(_)) => FileStatus::Added,
                    (Some(_), None) => FileStatus::Deleted,
                    (Some(_), Some(_)) => FileStatus::Modified,
                    _ => return Err(Error::Changes),
                };
                let lines = hunk(&edit.before, &edit.after, &mut left)?;
                if new.is_some() {
                    after.insert(path.clone(), edit.after);
                }
                Ok(Change {
                    path,
                    old: edit.old,
                    new,
                    status,
                    lines,
                })
            })
            .collect::<Result<_>>()?;
        Ok((files, after))
    }
}

// The receiver may immediately drop its own Parked and try to recover the
// checkout, even on an error. Only the caller's lock should remain by then.
pub(super) fn hand_back(worker: Parked, notify: impl FnOnce()) {
    drop(worker);
    notify();
}

/// Current bytes of each added or modified path.
type After = BTreeMap<String, Vec<u8>>;

/// One complete observation of the parked files, bracketed by two scans.
/// `after` holds the current bytes of every added or modified path.
pub(super) struct Observed {
    pub before: Inventory,
    pub changes: Changes,
    pub after: After,
}

impl Receipt {
    /// Blocking worker only, under the parked lease. The caller rechecks
    /// `before` again after anything it does with these bytes.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe(
        &self,
        root: &Path,
        program: &Path,
        binding: &Binding,
        parked: &Parked,
        source: &Source,
        deadline: Instant,
        closed: impl Future<Output = ()>,
    ) -> Result<Observed> {
        time_left(deadline)?;
        self.verify(root, source, binding, parked, false)?;
        let before = Inventory::read(&parked.cwd, self.tree, deadline, |_, _| Ok(()))?;
        let dir = path(root, &binding.setup.session);
        let git = Git {
            program,
            root: &dir,
            objects: None,
            alternate: None,
        };
        let mut pending = tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                () = closed => Err(Error::Directory),
                _ = tokio::time::sleep_until(deadline.into())=> Err(Error::Limit),
                result = Pending::compare(&git,binding.candidate.head.as_str(),&before)=>result,
            }
        })?;
        self.verify(root, source, binding, parked, false)?;
        for name in pending.edits.keys() {
            if !before.files.contains_key(name) {
                before.confirm_missing(&parked.cwd, name)?;
            }
        }
        before.recheck(&parked.cwd, self.tree, deadline, |name, bytes| {
            if let Some(edit) = pending.edits.get_mut(name) {
                if before
                    .files
                    .get(name)
                    .is_none_or(|f| f.bytes != bytes.len() as u64)
                {
                    return Err(Error::Directory);
                }
                edit.after.extend_from_slice(bytes);
            }
            Ok(())
        })?;
        let (files, after) = pending.finish(&before)?;
        let identity = identity(self, &before, &files)?;
        self.check_dirs(&dir, &parked.lock)?;
        time_left(deadline)?;
        Ok(Observed {
            before,
            changes: Changes { identity, files },
            after,
        })
    }

    /// The writer must have ruled out a surviving editor. Keep the same
    /// exclusive lock through cancellation until the worker finishes checking.
    pub async fn changes(
        &self,
        root: &Path,
        git: &Path,
        source: &Source,
        binding: &Binding,
        parked: &Parked,
    ) -> Result<Changes> {
        if !git.is_absolute() || source.identity(binding)? != self.owner.binding {
            return Err(Error::Binding);
        }
        let parked = Parked {
            lock: parked.lock.clone(),
            cwd: parked.cwd.clone(),
        };
        let receipt = self.clone();
        let (root, program, source, binding) = (
            root.to_owned(),
            git.to_owned(),
            source.clone(),
            binding.clone(),
        );
        let deadline = Instant::now() + TIME;
        let (mut tx, rx) = tokio::sync::oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = receipt
                .observe(
                    &root,
                    &program,
                    &binding,
                    &parked,
                    &source,
                    deadline,
                    tx.closed(),
                )
                .map(|o| o.changes);
            hand_back(parked, || {
                let _ = tx.send(result);
            });
        });
        tokio::time::timeout_at(deadline.into(), rx)
            .await
            .map_err(|_| Error::Limit)?
            .map_err(|_| Error::Directory)?
    }
}

fn split(line: &str) -> (&str, Ending) {
    if let Some(text) = line.strip_suffix("\r\n") {
        (text, Ending::CrLf)
    } else if let Some(text) = line.strip_suffix('\n') {
        (text, Ending::Lf)
    } else {
        (line, Ending::None)
    }
}

fn text(bytes: &[u8]) -> Result<&str> {
    let s = std::str::from_utf8(bytes).map_err(|_| Error::Changes)?;
    for line in s.split_inclusive('\n') {
        if split(line).0.chars().any(|c| c != '\t' && is_escaped(c)) {
            return Err(Error::Changes);
        }
    }
    Ok(s)
}

// A single replacement with three lines of context. Common ends never
// overlap. Count with iterators before allocating even for a million LFs.
pub(super) fn hunk(old: &[u8], new: &[u8], left: &mut usize) -> Result<Vec<Line>> {
    let old = text(old)?;
    let new = text(new)?;
    if old == new {
        return Ok(Vec::new());
    }
    let a = old.split_inclusive('\n');
    let b = new.split_inclusive('\n');
    let prefix = a.clone().zip(b.clone()).take_while(|(x, y)| x == y).count();
    let removed = a.clone().count() - prefix;
    let added = b.clone().count() - prefix;
    let suffix = a
        .clone()
        .rev()
        .zip(b.clone().rev())
        .take(removed.min(added))
        .take_while(|(x, y)| x == y)
        .count();
    let (removed, added) = (removed - suffix, added - suffix);
    let (front, back) = (prefix.min(3), suffix.min(3));
    let count = front + removed + added + back;
    *left = left.checked_sub(count).ok_or(Error::Limit)?;
    let mut lines = Vec::with_capacity(count);
    let mut push = |line: &str, old: Option<usize>, new: Option<usize>| {
        let (text, ending) = split(line);
        if text.chars().count() > MAX_DIFF_LINE_CHARS {
            return Err(Error::Limit);
        }
        let number = |n: usize| (n + 1) as u32;
        lines.push(Line {
            old: old.map(number),
            new: new.map(number),
            text: text.to_owned(),
            ending,
        });
        Ok(())
    };
    for (i, line) in a.enumerate().skip(prefix - front).take(front + removed) {
        push(line, Some(i), (i < prefix).then_some(i))?;
    }
    for (i, line) in b.enumerate().skip(prefix).take(added + back) {
        let prior = if i >= prefix + added {
            Some(i - added + removed)
        } else {
            None
        };
        push(line, prior, Some(i))?;
    }
    Ok(lines)
}

#[test]
fn capture_releases_only_the_worker_lock_before_notification() -> Result<()> {
    use std::{fs::File, sync::Arc};
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("lock");
    let owner = Arc::new(super::lock(File::create(&file)?)?);
    let worker = Parked {
        lock: owner.clone(),
        cwd: dir.path().into(),
    };
    let next = File::open(file)?;
    // Run the receiver's first actions synchronously inside the notification.
    hand_back(worker, || {
        assert!(next.try_lock().is_err());
        drop(owner);
        assert!(next.try_lock().is_ok(), "worker still owns the checkout");
    });
    Ok(())
}

#[test]
fn repeated_lines_cannot_overlap_and_context_keeps_both_numbers() -> Result<()> {
    let before = "0\n1\n2\n3\na\na\na\na\n";
    let after = "0\n1\n2\n3\na\na\na\na\na\n";
    let mut left = 4;
    let lines = hunk(before.as_bytes(), after.as_bytes(), &mut left)?;
    assert_eq!(left, 0);
    assert_eq!(
        lines.iter().map(|l| (l.old, l.new)).collect::<Vec<_>>(),
        [
            (Some(6), Some(6)),
            (Some(7), Some(7)),
            (Some(8), Some(8)),
            (None, Some(9))
        ]
    );
    let mut left = 7;
    let lines = hunk(
        b"0\n1\n2\n3\n4\n5\n6\n7\n",
        b"0\n1\n2\n4\n5\n6\n7\n",
        &mut left,
    )?;
    assert_eq!(left, 0);
    assert_eq!((lines[3].old, lines[3].new), (Some(4), None));
    assert_eq!((lines[6].old, lines[6].new), (Some(7), Some(6)));
    Ok(())
}
