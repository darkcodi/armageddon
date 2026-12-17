//! Plumbing against an independent private object store. Never check out
//! through Git: project attributes must not invoke filters or rewrite bytes.
use super::{Error, MAX_BLOB, MAX_DEPTH, MAX_FILES, MAX_TREE, Result, create_file, mkdir};
use armageddon_proto::{BranchName, CommitSha, text::is_escaped};
use std::collections::BTreeSet;
use std::{fs::Permissions, io::Write, os::unix::fs::PermissionsExt, path::Path, process::Stdio};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

pub(in crate::git) struct Git<'a> {
    pub(in crate::git) program: &'a Path,
    pub(in crate::git) root: &'a Path,
    pub(in crate::git) objects: Option<&'a Path>,
    /// Read-only objects beside `objects`, such as a sealed checkout's.
    pub(in crate::git) alternate: Option<&'a Path>,
}

impl Git<'_> {
    pub(in crate::git) fn command(&self) -> Command {
        let mut git = Command::new(self.program);
        git.current_dir(self.root)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOC_LIMIT", "256m")
            .env("LC_ALL", "C")
            .args([
                "--no-pager",
                "--no-replace-objects",
                "--git-dir=meta",
                "--work-tree=tree",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "submodule.recurse=false",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "core.deltaBaseCacheLimit=32m",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        if let Some(objects) = self.objects {
            git.env("GIT_OBJECT_DIRECTORY", objects);
        }
        if let Some(alternate) = self.alternate {
            git.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternate);
        }
        git
    }

    pub(in crate::git) async fn run(&self, args: &[&str], limit: u64) -> Result<Vec<u8>> {
        let mut child = self.command().args(args).spawn().map_err(|_| Error::Git)?;
        let mut output = Vec::new();
        child
            .stdout
            .take()
            .ok_or(Error::Git)?
            .take(limit + 1)
            .read_to_end(&mut output)
            .await?;
        if output.len() as u64 > limit {
            return Err(Error::Limit);
        }
        if !child.wait().await?.success() {
            return Err(Error::Git);
        }
        Ok(output)
    }

    /// Read raw objects by id. Neither paths nor attributes select a Git operation.
    pub(in crate::git) async fn visit(
        &self,
        oid: &str,
        mut visit: impl FnMut(&str, &str, Option<(bool, &[u8])>) -> Result<()>,
    ) -> Result<()> {
        let listing = self
            .run(&["ls-tree", "-rztl", "--full-tree", oid], 8 << 20)
            .await?;
        let mut child = self
            .command()
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().ok_or(Error::Git)?;
        let mut output = child.stdout.take().ok_or(Error::Git)?;
        let mut left = MAX_TREE;
        let mut files = MAX_FILES;
        let mut dirs = MAX_FILES;
        let listing = std::str::from_utf8(&listing).map_err(|_| Error::Tree)?;
        // ls-tree -t emits the parent first. Exclusive creation catches
        // normalized or case-folded aliases on the destination filesystem.
        for entry in listing.split_terminator('\0') {
            let (info, path) = entry.split_once('\t').ok_or(Error::Tree)?;
            let mut fields = info.split_ascii_whitespace();
            let (Some(mode), Some(kind), Some(id), Some(size), None) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                return Err(Error::Tree);
            };
            if !matches!(id.len(), 40 | 64)
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
                || path.len() > 4096
                || path.chars().any(is_escaped)
                || path.split('/').count() > MAX_DEPTH
                || path
                    .split('/')
                    .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"))
            {
                return Err(Error::Tree);
            }
            match (mode, kind) {
                ("040000", "tree") => {
                    dirs = dirs.checked_sub(1).ok_or(Error::Limit)?;
                    visit(path, id, None)?;
                    continue;
                }
                ("100644" | "100755", "blob") => (),
                _ => return Err(Error::Tree),
            }
            files = files.checked_sub(1).ok_or(Error::Limit)?;
            let size = size.parse::<u64>().map_err(|_| Error::Tree)?;
            if size > MAX_BLOB {
                return Err(Error::Limit);
            }
            left = left.checked_sub(size).ok_or(Error::Limit)?;
            input.write_all(format!("{id}\n").as_bytes()).await?;
            let expected = format!("{id} blob {size}\n");
            let mut header = vec![0; expected.len()];
            output.read_exact(&mut header).await?;
            if header != expected.as_bytes() {
                return Err(Error::Git);
            }
            let mut bytes = vec![0; size as usize];
            output.read_exact(&mut bytes).await?;
            if output.read_u8().await? != b'\n' {
                return Err(Error::Git);
            }
            visit(path, id, Some((mode == "100755", &bytes)))?;
        }
        drop(input);
        if !child.wait().await?.success() {
            return Err(Error::Git);
        }
        Ok(())
    }
}

pub(in crate::git) async fn extract(
    git: &Git<'_>,
    head: &CommitSha,
    branch: Option<&BranchName>,
) -> Result<BTreeSet<String>> {
    if !git.program.is_absolute() {
        return Err(Error::Git);
    }
    let root = git.root;
    let oid = head.as_str().to_ascii_lowercase();
    let config = if oid.len() == 64 {
        "[core]\nrepositoryformatversion = 1\nbare = false\n[extensions]\nobjectFormat = sha256\n"
    } else {
        "[core]\nrepositoryformatversion = 0\nbare = false\n"
    };
    mkdir(&root.join("meta/refs"))?;
    mkdir(&root.join("tree"))?;
    create_file(&root.join("meta/config"))?.write_all(config.as_bytes())?;
    let mut reference = create_file(&root.join("meta/HEAD"))?;
    if let Some(branch) = branch {
        mkdir(&root.join("meta/refs/heads"))?;
        mkdir(&root.join("meta/refs/heads/armageddon"))?;
        writeln!(
            create_file(&root.join("meta/refs/heads").join(branch.as_str()))?,
            "{oid}"
        )?;
        writeln!(reference, "ref: refs/heads/{branch}")?;
    } else {
        writeln!(reference, "{oid}")?;
    }
    if git
        .run(&["cat-file", "-t", &oid], 64)
        .await
        .map_err(|_| Error::Commit)?
        != b"commit\n"
    {
        return Err(Error::Commit);
    }
    // Detect corrupt or substituted objects, including loose objects stored
    // under an unrelated id. All of this happens before publishing a cwd.
    git.run(
        &[
            "fsck",
            "--no-dangling",
            "--no-reflogs",
            "--no-progress",
            &oid,
        ],
        4096,
    )
    .await?;
    let mut ids = BTreeSet::new();
    git.visit(&oid, |path, id, blob| {
        if branch.is_some() {
            ids.insert(id.to_owned());
        }
        let dest = root.join("tree").join(path);
        let Some((executable, bytes)) = blob else {
            return mkdir(&dest).map_err(|_| Error::Tree);
        };
        let mut file = create_file(&dest).map_err(|_| Error::Tree)?;
        file.write_all(bytes)?;
        let mode = if executable { 0o500 } else { 0o400 };
        let write = if branch.is_some() { 0o200 } else { 0 };
        file.set_permissions(Permissions::from_mode(mode | write))?;
        Ok(())
    })
    .await?;
    if branch.is_some() {
        let tree = git.run(&["rev-parse", "HEAD^{tree}"], 128).await?;
        ids.insert(
            std::str::from_utf8(&tree)
                .map_err(|_| Error::Tree)?
                .trim_end()
                .to_owned(),
        );
        ids.insert(oid);
    }
    Ok(ids)
}

pub(in crate::git) async fn index(git: &Git<'_>, head: &CommitSha) -> Result<()> {
    let oid = head.as_str().to_ascii_lowercase();
    git.run(&["read-tree", &oid], 0).await?;
    if git.run(&["rev-parse", "HEAD"], 128).await? != format!("{oid}\n").as_bytes()
        || git.run(&["write-tree"], 128).await?
            != git.run(&["rev-parse", "HEAD^{tree}"], 128).await?
    {
        return Err(Error::Tree);
    }
    Ok(())
}

pub(super) async fn populate(program: &Path, root: &Path, head: &CommitSha) -> Result<()> {
    let git = Git {
        program,
        root,
        objects: None,
        alternate: None,
    };
    extract(&git, head, None).await?;
    index(&git, head).await?;
    // Do not expose any private history, refs or unrelated objects, even to
    // an otherwise legitimate reviewer reading everything under its cwd.
    std::fs::remove_dir_all(root.join("meta"))?;
    Ok(())
}
