//! One private commit of exactly the reviewed edits, for a later push.
//! The sealed administration stays untouched: new objects go to a sibling
//! `commit` store that reads the checkout's objects as an alternate. Only
//! plumbing runs. No configuration, attributes, filters or hooks apply.
//! A commit is never permission to publish.

use std::{
    collections::BTreeSet, fs, future::Future, os::unix::fs::DirBuilderExt, path::Path,
    process::Stdio, time::Instant,
};

use armageddon_proto::{
    CommitSha, local_api::agents::transcript::MAX_DIFF_LINES, text::is_escaped,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{
    Binding, Digest32, Error, Id, Parked, Receipt, Result, Seal, Source, TIME,
    changes::{Change, FileIdentity, Observed, hunk},
    mkdir, owner, path,
};
use crate::git::review::{MAX_BLOB, checkout::Git, time_left};
use armageddon_proto::requests::FileStatus;

const MAX_MESSAGE: usize = 8 << 10;
const MAX_NAME: usize = 128;
const MAX_EMAIL: usize = 254;
/// Blobs (at most 1 MiB of edits), trees and the commit, with headroom.
const STORE: u64 = 16 << 20;

/// Characters Git trims from either end of a name or email.
fn crud(c: char) -> bool {
    c <= ' ' || matches!(c, '.' | ',' | ':' | ';' | '<' | '>' | '"' | '\\' | '\'')
}

/// The author and committer. Supplied by the person's settings or fixed by
/// the product, never by a model or a bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signature {
    name: String,
    email: String,
}

impl Signature {
    /// Refuse anything Git would rewrite, so the commit carries it exactly.
    pub fn new(name: &str, email: &str) -> Result<Self> {
        let ends = |s: &str| {
            s.chars().next().is_some_and(|c| !crud(c)) && s.chars().last().is_some_and(|c| !crud(c))
        };
        let name_ok = name.chars().count() <= MAX_NAME
            && ends(name)
            && !name
                .chars()
                .any(|c| is_escaped(c) || c.is_control() || matches!(c, '<' | '>'));
        let email_ok = email.len() <= MAX_EMAIL
            && ends(email)
            && email
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'<' | b'>'))
            && email.split_once('@').is_some_and(|(user, host)| {
                !user.is_empty() && !host.is_empty() && !host.contains('@')
            });
        if !name_ok || !email_ok {
            return Err(Error::Signature);
        }
        Ok(Self {
            name: name.to_owned(),
            email: email.to_owned(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn email(&self) -> &str {
        &self.email
    }
}

/// Who a commit is by: its author and its committer, each a [`Signature`],
/// as the person's git config gives them for their own role.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub author: Signature,
    pub committer: Signature,
}

/// Private writer record. The push verifies `store` and `seal` again and
/// sends `sha` only. `left_out` lists ignored additions it never includes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub sha: CommitSha,
    pub base: CommitSha,
    pub tree: String,
    pub left_out: Vec<String>,
    identity: Identity,
    at: i64,
    message: String,
    store: Id,
    seal: Digest32,
}

impl Commit {
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    pub fn message(&self) -> &str {
        &self.message
    }
    pub fn at(&self) -> i64 {
        self.at
    }
}

fn message_ok(message: &str) -> bool {
    !message.is_empty()
        && message.len() <= MAX_MESSAGE
        && message.ends_with('\n')
        && !message.starts_with('\n')
        && !message.chars().any(|c| c != '\n' && is_escaped(c))
}

fn oid(bytes: &[u8], len: usize) -> Result<String> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Commit)?;
    let id = text.strip_suffix('\n').ok_or(Error::Commit)?;
    if id.len() != len
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Error::Commit);
    }
    Ok(id.to_owned())
}

struct Plumbing<'a> {
    git: Git<'a>,
    index: &'a Path,
    len: usize,
}

impl Plumbing<'_> {
    /// One plumbing command with optional input, a private index and an
    /// explicit identity. Output beyond `limit` is refused.
    async fn run(
        &self,
        args: &[&str],
        input: &[u8],
        identity: Option<(&Identity, i64)>,
        limit: u64,
    ) -> Result<(Option<i32>, Vec<u8>)> {
        let mut command = self.git.command();
        command
            .env("GIT_INDEX_FILE", self.index)
            .stdin(Stdio::piped());
        if let Some((who, at)) = identity {
            let date = format!("@{at} +0000");
            let (a, c) = (&who.author, &who.committer);
            command
                .env("GIT_AUTHOR_NAME", &a.name)
                .env("GIT_AUTHOR_EMAIL", &a.email)
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_NAME", &c.name)
                .env("GIT_COMMITTER_EMAIL", &c.email)
                .env("GIT_COMMITTER_DATE", &date);
        }
        let mut child = command.args(args).spawn().map_err(|_| Error::Commit)?;
        let mut stdin = child.stdin.take().ok_or(Error::Commit)?;
        let mut stdout = child.stdout.take().ok_or(Error::Commit)?;
        let mut output = Vec::new();
        let mut reader = (&mut stdout).take(limit + 1);
        let (written, read) = tokio::join!(
            async {
                let result = stdin.write_all(input).await;
                drop(stdin);
                result
            },
            reader.read_to_end(&mut output)
        );
        written?;
        read?;
        if output.len() as u64 > limit {
            return Err(Error::Limit);
        }
        // The exact code: None for a signal. Only 0 is success.
        Ok((child.wait().await?.code(), output))
    }

    async fn ok(&self, args: &[&str], input: &[u8], limit: u64) -> Result<Vec<u8>> {
        match self.run(args, input, None, limit).await? {
            (Some(0), output) => Ok(output),
            _ => Err(Error::Commit),
        }
    }

    /// Added paths the edited tree's own ignore files exclude. The cleared
    /// environment has no home, so no global excludes apply.
    async fn ignored(&self, added: &[&str]) -> Result<BTreeSet<String>> {
        if added.is_empty() {
            return Ok(BTreeSet::new());
        }
        let mut input = Vec::new();
        for path in added {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        let (code, output) = self
            .run(
                &["check-ignore", "--no-index", "-z", "--stdin"],
                &input,
                None,
                input.len() as u64,
            )
            .await?;
        let text = std::str::from_utf8(&output).map_err(|_| Error::Commit)?;
        let ignored = text
            .split_terminator('\0')
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        // Exactly 0 with names, or 1 with none. A fatal exit (128, as for a
        // path Git reads as pathspec magic) or a signal must never read as
        // "nothing ignored": refuse the commit instead.
        let complete = match code {
            Some(0) => !ignored.is_empty(),
            Some(1) => output.is_empty(),
            _ => false,
        };
        if !complete || !ignored.iter().all(|p| added.contains(&p.as_str())) {
            return Err(Error::Commit);
        }
        Ok(ignored)
    }

    async fn blob(&self, id: &str) -> Result<Vec<u8>> {
        self.ok(&["cat-file", "blob", id], &[], MAX_BLOB).await
    }

    /// The commit's own changes against its parent, from objects alone.
    async fn diff(&self, base: &str, sha: &str) -> Result<Vec<Change>> {
        let raw = self
            .ok(
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--raw",
                    "--no-abbrev",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    base,
                    sha,
                ],
                &[],
                1 << 20,
            )
            .await?;
        let text = std::str::from_utf8(&raw).map_err(|_| Error::Commit)?;
        let mut fields = text.split_terminator('\0');
        let zero = "0".repeat(self.len);
        let mut left = MAX_DIFF_LINES;
        let mut files = Vec::new();
        while let Some(info) = fields.next() {
            let path = fields.next().ok_or(Error::Commit)?;
            let parts = info
                .strip_prefix(':')
                .ok_or(Error::Commit)?
                .split(' ')
                .collect::<Vec<_>>();
            let [old_mode, new_mode, old_id, new_id, status] = parts[..] else {
                return Err(Error::Commit);
            };
            let side = |mode: &str, id: &str| -> Result<Option<(bool, String)>> {
                match mode {
                    "000000" if id == zero => Ok(None),
                    "100644" | "100755" if id.len() == self.len => {
                        Ok(Some((mode == "100755", id.to_owned())))
                    }
                    _ => Err(Error::Commit),
                }
            };
            let (old, new) = (side(old_mode, old_id)?, side(new_mode, new_id)?);
            let status = match (status, &old, &new) {
                ("A", None, Some(_)) => FileStatus::Added,
                ("D", Some(_), None) => FileStatus::Deleted,
                ("M", Some(_), Some(_)) => FileStatus::Modified,
                _ => return Err(Error::Commit),
            };
            let read = async |side: &Option<(bool, String)>| -> Result<_> {
                Ok(match side {
                    Some((executable, id)) => {
                        let bytes = self.blob(id).await?;
                        Some((FileIdentity::of(*executable, &bytes), bytes))
                    }
                    None => None,
                })
            };
            let (old, new) = (read(&old).await?, read(&new).await?);
            let lines = hunk(
                old.as_ref().map_or(&[][..], |(_, b)| b),
                new.as_ref().map_or(&[][..], |(_, b)| b),
                &mut left,
            )?;
            files.push(Change {
                path: path.to_owned(),
                status,
                old: old.map(|(id, _)| id),
                new: new.map(|(id, _)| id),
                lines,
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    /// The commit object must say exactly what the record says.
    async fn verify(&self, commit: &Commit) -> Result<()> {
        let body = self
            .ok(
                &["cat-file", "commit", commit.sha.as_str()],
                &[],
                MAX_MESSAGE as u64 + 4096,
            )
            .await?;
        let line = |s: &Signature| format!("{} <{}> {} +0000", s.name, s.email, commit.at);
        let expected = format!(
            "tree {}\nparent {}\nauthor {}\ncommitter {}\n\n{}",
            commit.tree,
            commit.base,
            line(&commit.identity.author),
            line(&commit.identity.committer),
            commit.message
        );
        if body != expected.as_bytes() {
            return Err(Error::Commit);
        }
        Ok(())
    }
}

fn json(files: &[Change]) -> Result<Vec<u8>> {
    serde_json::to_vec(files).map_err(|_| Error::Limit)
}

/// Run `work` on this blocking worker unless the caller leaves or time runs out.
fn block<T>(
    deadline: Instant,
    closed: impl Future<Output = ()>,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::runtime::Handle::current().block_on(async {
        tokio::select! {
            biased;
            () = closed => Err(Error::Directory),
            _ = tokio::time::sleep_until(deadline.into()) => Err(Error::Limit),
            result = work => result,
        }
    })
}

/// Whether the fix puts new bytes where Git LFS keeps a pointer: an added path, or a modified
/// one whose bytes differ, that the base's tree marks `filter=lfs`. Our commit runs no filter,
/// so the whole file would go where the pointer belongs. A deletion or a mode-only change
/// pushes right without LFS. When the fix changes a `.gitattributes`, the edited tree's rules
/// are asked too, and only ever to refuse more. No attributes of the person's apply: meta has
/// no `info/`, and the cleared environment has no home, system file or global config.
async fn lfs(git: &Plumbing<'_>, base: &str, files: &[Change]) -> Result<bool> {
    let entering = files
        .iter()
        .filter(|f| match (&f.old, &f.new) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(old), Some(new)) => old.sha256 != new.sha256 || old.bytes != new.bytes,
        })
        .map(|f| f.path.as_str())
        .collect::<Vec<_>>();
    if entering.is_empty() {
        return Ok(false);
    }
    // The base's tree as the index, which `check-attr --cached` reads its rules from alone
    // (git 1.7.8; `--source` would need 2.40). A base git can't read fails here, closed.
    git.ok(&["read-tree", &format!("{base}^{{tree}}")], &[], 0)
        .await?;
    if filtered(git, &entering, true).await? {
        return Ok(true);
    }
    let rules = files.iter().any(|f| is_gitattributes(&f.path));
    Ok(rules && filtered(git, &entering, false).await?)
}

fn is_gitattributes(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(".gitattributes"))
}

/// Whether any of `paths` has `filter=lfs`: by the base's index alone when `cached`, else by
/// the edited tree's rules.
async fn filtered(git: &Plumbing<'_>, paths: &[&str], cached: bool) -> Result<bool> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let mut args = vec!["check-attr"];
    if cached {
        args.push("--cached");
    }
    args.extend(["-z", "--stdin", "filter"]);
    let limit = (input.len() + paths.len() * 64) as u64;
    let out = git.ok(&args, &input, limit).await?;
    lfs_listed(&out, paths).ok_or(Error::Commit)
}

/// `check-attr -z` output: exactly `path\0filter\0value\0` for each path, in order. None for
/// anything else, which never reads as "not LFS".
fn lfs_listed(out: &[u8], paths: &[&str]) -> Option<bool> {
    let text = std::str::from_utf8(out).ok()?;
    let fields = text.strip_suffix('\0')?.split('\0').collect::<Vec<_>>();
    if fields.len() != paths.len() * 3 {
        return None;
    }
    let mut kept = false;
    for (entry, path) in fields.chunks(3).zip(paths) {
        let [named, attribute, value] = entry else {
            return None;
        };
        if named != path || *attribute != "filter" {
            return None;
        }
        kept |= *value == "lfs";
    }
    Some(kept)
}

/// What the person will see for a commit: its own diff, recomputed from
/// objects, and the ignored additions it leaves out.
pub struct Preview {
    pub files: Vec<Change>,
    pub left_out: Vec<String>,
}

impl Receipt {
    /// Under the same parked lease as the review. Refuses unless the files
    /// are still exactly the reviewed observation `expected`, before and
    /// after. None when nothing but ignored additions would be committed.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit(
        &self,
        root: &Path,
        git: &Path,
        source: &Source,
        binding: &Binding,
        parked: &Parked,
        expected: Digest32,
        identity: &Identity,
        at: i64,
        message: &str,
    ) -> Result<Option<(Commit, Preview)>> {
        if !git.is_absolute() || source.identity(binding)? != self.owner.binding {
            return Err(Error::Binding);
        }
        if !message_ok(message) || at < 0 {
            return Err(Error::Commit);
        }
        let parked = Parked {
            lock: parked.lock.clone(),
            cwd: parked.cwd.clone(),
        };
        let receipt = self.clone();
        let (root, program, source, binding, identity, message) = (
            root.to_owned(),
            git.to_owned(),
            source.clone(),
            binding.clone(),
            identity.clone(),
            message.to_owned(),
        );
        let deadline = Instant::now() + TIME;
        let (mut tx, rx) = tokio::sync::oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = (|| {
                let observed = receipt.observe(
                    &root,
                    &program,
                    &binding,
                    &parked,
                    &source,
                    deadline,
                    tx.closed(),
                )?;
                if observed.changes.identity != expected {
                    return Err(Error::Changed);
                }
                let built = receipt.build(
                    &root,
                    &program,
                    &binding,
                    &parked,
                    &source,
                    &observed,
                    &identity,
                    at,
                    &message,
                    deadline,
                    tx.closed(),
                )?;
                // Nothing in the tree, ignore files included, moved meanwhile.
                let checked = (|| {
                    observed
                        .before
                        .recheck(&parked.cwd, receipt.tree, deadline, |_, _| Ok(()))?;
                    receipt.verify(&root, &source, &binding, &parked, false)?;
                    time_left(deadline)?;
                    Ok(())
                })();
                if let Err(e) = checked {
                    if built.is_some() {
                        let _ =
                            fs::remove_dir_all(path(&root, &binding.setup.session).join("commit"));
                    }
                    return Err(e);
                }
                Ok(built)
            })();
            super::changes::hand_back(parked, || {
                let _ = tx.send(result);
            });
        });
        tokio::time::timeout_at(deadline.into(), rx)
            .await
            .map_err(|_| Error::Limit)?
            .map_err(|_| Error::Directory)?
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        &self,
        root: &Path,
        program: &Path,
        binding: &Binding,
        parked: &Parked,
        source: &Source,
        observed: &Observed,
        identity: &Identity,
        at: i64,
        message: &str,
        deadline: Instant,
        closed: impl Future<Output = ()>,
    ) -> Result<Option<(Commit, Preview)>> {
        let dir = path(root, &binding.setup.session);
        let store = dir.join("commit");
        let objects = store.join("objects");
        let alternate = dir.join("meta/objects");
        let index = store.join("index");
        let base = binding.candidate.head.as_str();
        let plumbing = Plumbing {
            git: Git {
                program,
                root: &dir,
                objects: Some(&objects),
                alternate: Some(&alternate),
            },
            index: &index,
            len: base.len(),
        };
        let files = &observed.changes.files;
        let added = files
            .iter()
            .filter(|f| f.status == FileStatus::Added)
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>();
        let mut closed = std::pin::pin!(closed);
        // Before any store exists: new bytes where Git LFS keeps a pointer are never committed.
        // The base's tree is read into an index of ours alone, gone again on every path; one a
        // killed attempt left goes first.
        self.discard(root, "attrs")?;
        let attrs = dir.join("attrs");
        mkdir(&attrs)?;
        let attributes = Plumbing {
            git: Git {
                program,
                root: &dir,
                objects: None,
                alternate: None,
            },
            index: &attrs.join("index"),
            len: base.len(),
        };
        let kept = block(deadline, closed.as_mut(), lfs(&attributes, base, files));
        let removed = self.discard(root, "attrs");
        if kept? {
            return Err(Error::Lfs);
        }
        removed?;
        // Exclusive: an earlier attempt is never adopted or overwritten.
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&store)
            .map_err(|_| Error::Directory)?;
        mkdir(&objects)?;
        let work = async {
            let ignored = plumbing.ignored(&added).await?;
            let kept = files
                .iter()
                .filter(|f| !ignored.contains(&f.path))
                .collect::<Vec<_>>();
            if kept.is_empty() {
                return Ok(None);
            }
            plumbing.ok(&["read-tree", base], &[], 0).await?;
            let mut entries = Vec::new();
            for change in &kept {
                let line = match &change.new {
                    Some(id) => {
                        let bytes = observed.after.get(&change.path).ok_or(Error::Changed)?;
                        if FileIdentity::of(id.executable, bytes) != *id {
                            return Err(Error::Changed);
                        }
                        let out = plumbing
                            .ok(
                                &["hash-object", "-w", "--no-filters", "--stdin"],
                                bytes,
                                256,
                            )
                            .await?;
                        let blob = oid(&out, plumbing.len)?;
                        let mode = if id.executable { "100755" } else { "100644" };
                        format!("{mode} {blob}\t{}", change.path)
                    }
                    None => format!("0 {}\t{}", "0".repeat(plumbing.len), change.path),
                };
                entries.extend_from_slice(line.as_bytes());
                entries.push(0);
            }
            plumbing
                .ok(&["update-index", "-z", "--index-info"], &entries, 0)
                .await?;
            let tree = oid(&plumbing.ok(&["write-tree"], &[], 256).await?, plumbing.len)?;
            let (ok, out) = plumbing
                .run(
                    &["commit-tree", &tree, "-p", base, "-F", "-"],
                    message.as_bytes(),
                    Some((identity, at)),
                    256,
                )
                .await?;
            if ok != Some(0) {
                return Err(Error::Commit);
            }
            let sha = oid(&out, plumbing.len)?;
            let commit = Commit {
                sha: sha.parse().map_err(|_| Error::Commit)?,
                base: binding.candidate.head.clone(),
                tree,
                left_out: ignored.into_iter().collect(),
                identity: identity.clone(),
                at,
                message: message.to_owned(),
                store: (0, 0),
                seal: [0; 32],
            };
            plumbing.verify(&commit).await?;
            let preview = plumbing.diff(base, &sha).await?;
            let reviewed = kept.iter().map(|c| (*c).clone()).collect::<Vec<_>>();
            if json(&preview)? != json(&reviewed)? {
                return Err(Error::Commit);
            }
            Ok(Some((commit, preview)))
        };
        // Only this call's own private objects, never the editable files.
        let built = block(deadline, closed, work).inspect_err(|_| {
            let _ = fs::remove_dir_all(&store);
        })?;
        fs::remove_file(&index).or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(Error::Directory)
            }
        })?;
        let Some((mut commit, files)) = built else {
            // Nothing was written into the store created above.
            fs::remove_dir(&objects)?;
            fs::remove_dir(&store)?;
            return Ok(None);
        };
        self.verify(root, source, binding, parked, false)?;
        let stamp = source.identity(binding)?;
        commit.store = owner(&store)?;
        commit.seal = Seal::digest(&store, &stamp, STORE, deadline)?;
        let left_out = commit.left_out.clone();
        Ok(Some((commit, Preview { files, left_out })))
    }

    /// Recompute a recorded commit's preview from its sealed objects. The
    /// editable files play no part. Refuses any change to the store.
    pub async fn preview(
        &self,
        root: &Path,
        git: &Path,
        source: &Source,
        binding: &Binding,
        parked: &Parked,
        commit: &Commit,
    ) -> Result<Preview> {
        if !git.is_absolute()
            || source.identity(binding)? != self.owner.binding
            || commit.base != binding.candidate.head
        {
            return Err(Error::Binding);
        }
        let deadline = Instant::now() + TIME;
        let receipt = self.clone();
        let (root, program, source, binding, commit) = (
            root.to_owned(),
            git.to_owned(),
            source.clone(),
            binding.clone(),
            commit.clone(),
        );
        let parked = Parked {
            lock: parked.lock.clone(),
            cwd: parked.cwd.clone(),
        };
        let (mut tx, rx) = tokio::sync::oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = (|| {
                receipt.verify(&root, &source, &binding, &parked, false)?;
                let dir = path(&root, &binding.setup.session);
                let store = dir.join("commit");
                let stamp = source.identity(&binding)?;
                let sealed = |deadline| -> Result<()> {
                    if owner(&store)? != commit.store
                        || Seal::digest(&store, &stamp, STORE, deadline)? != commit.seal
                    {
                        return Err(Error::Directory);
                    }
                    Ok(())
                };
                sealed(deadline)?;
                let objects = store.join("objects");
                let alternate = dir.join("meta/objects");
                let index = store.join("index");
                let plumbing = Plumbing {
                    git: Git {
                        program: &program,
                        root: &dir,
                        objects: Some(&objects),
                        alternate: Some(&alternate),
                    },
                    index: &index,
                    len: commit.base.as_str().len(),
                };
                let files = block(deadline, tx.closed(), async {
                    plumbing.verify(&commit).await?;
                    plumbing
                        .diff(commit.base.as_str(), commit.sha.as_str())
                        .await
                })?;
                sealed(deadline)?;
                receipt.verify(&root, &source, &binding, &parked, false)?;
                Ok(Preview {
                    files,
                    left_out: commit.left_out.clone(),
                })
            })();
            super::changes::hand_back(parked, || {
                let _ = tx.send(result);
            });
        });
        tokio::time::timeout_at(deadline.into(), rx)
            .await
            .map_err(|_| Error::Limit)?
            .map_err(|_| Error::Directory)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_check_attr_answer_says_whether_lfs_keeps_a_path() {
        let paths = ["a.bin", "sub/x.dat"];
        let answer = |text: &str| lfs_listed(text.as_bytes(), &paths);
        assert_eq!(
            answer("a.bin\0filter\0lfs\0sub/x.dat\0filter\0unspecified\0"),
            Some(true)
        );
        assert_eq!(
            answer("a.bin\0filter\0unset\0sub/x.dat\0filter\0deny\0"),
            Some(false)
        );
        for broken in [
            "",
            "a.bin\0filter\0lfs\0",
            "a.bin\0filter\0lfs\0sub/x.dat\0filter\0unspecified",
            "sub/x.dat\0filter\0unspecified\0a.bin\0filter\0lfs\0",
            "a.bin\0diff\0lfs\0sub/x.dat\0filter\0unspecified\0",
            "a.bin\0filter\0lfs\0sub/x.dat\0filter\0unspecified\0x\0filter\0lfs\0",
        ] {
            assert_eq!(answer(broken), None, "{broken:?}");
        }
        assert_eq!(lfs_listed(b"a.bin\0filter\0\xff\0", &["a.bin"]), None);
    }

    #[test]
    fn gitattributes_matching_is_case_insensitive_for_apfs() {
        for matched in [
            ".gitattributes",
            ".GITATTRIBUTES",
            "sub/.GitAttributes",
            "a/b/.gitAttributes",
        ] {
            assert!(is_gitattributes(matched), "{matched}");
        }
        for other in [
            ".gitattributes.bak",
            "x.gitattributes",
            ".gitattributes/file",
            "README.md",
        ] {
            assert!(!is_gitattributes(other), "{other}");
        }
    }
}
