//! Only the selected commit and the objects in its tree enter the retained
//! store. Never pass a revision traversal, path, refspec or source config.
use std::{collections::BTreeSet, io::Write, path::Path, process::Stdio};

use armageddon_proto::{BranchName, CommitSha};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::super::review::{
    Error, MAX_FILES, Result as GitResult,
    checkout::{self, Git},
    create_file, mkdir,
};

pub(super) const PACK: u64 = 160 << 20;

pub(super) async fn populate(
    program: &Path,
    root: &Path,
    head: &CommitSha,
    branch: &BranchName,
) -> GitResult<()> {
    let objects = root.join("scratch/objects");
    let from = Git {
        program,
        root,
        objects: Some(&objects),
        alternate: None,
    };
    let ids = checkout::extract(&from, head, Some(branch)).await?;
    let to = Git {
        program,
        root,
        objects: None,
        alternate: None,
    };
    mkdir(&root.join("meta/objects"))?;
    mkdir(&root.join("meta/objects/pack"))?;
    writeln!(create_file(&root.join("meta/shallow"))?, "{head}")?;
    transfer(&from, &to, &ids).await?;

    // Count every retained object, including unreachable ones. In particular
    // a delta must never bring an unrelated base or a parent along.
    let list = to
        .run(
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
            (MAX_FILES as u64 * 2 + 2) * 65,
        )
        .await?;
    let retained = std::str::from_utf8(&list)
        .map_err(|_| Error::Git)?
        .lines()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    if retained != ids {
        return Err(Error::Tree);
    }
    to.run(
        &[
            "fsck",
            "--no-dangling",
            "--no-reflogs",
            "--no-progress",
            head.as_str(),
        ],
        4096,
    )
    .await?;
    checkout::index(&to, head).await?;
    writeln!(
        create_file(&root.join("tree/.git"))?,
        "gitdir: {}",
        root.join("meta").to_str().ok_or(Error::Directory)?
    )?;
    Ok(())
}

async fn transfer(from: &Git<'_>, to: &Git<'_>, ids: &BTreeSet<String>) -> GitResult<()> {
    let mut pack = from
        .command()
        .args([
            "pack-objects",
            "--stdout",
            "--no-reuse-delta",
            "--no-reuse-object",
            "--window=0",
            "--threads=1",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    let mut index = to
        .command()
        .args(["index-pack", "--stdin", "--threads=1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let mut input = pack.stdin.take().ok_or(Error::Git)?;
    let mut stream = pack.stdout.take().ok_or(Error::Git)?.take(PACK);
    let mut sink = index.stdin.take().ok_or(Error::Git)?;
    let feed = async move {
        for id in ids {
            input.write_all(id.as_bytes()).await?;
            input.write_all(b"\n").await?;
        }
        Ok::<_, Error>(())
    };
    let copy = async move {
        tokio::io::copy(&mut stream, &mut sink).await?;
        if stream.limit() == 0 && stream.into_inner().read(&mut [0]).await? != 0 {
            return Err(Error::Limit);
        }
        Ok(())
    };
    tokio::try_join!(feed, copy)?;
    if !pack.wait().await?.success() || !index.wait().await?.success() {
        return Err(Error::Git);
    }
    Ok(())
}
