//! What a push draft reads from the person's connected bare mirror (SPEC §15.1): their git
//! identity and the mirror's remotes as their own config gives them, includes and
//! conditional includes applied, and where the project's default branch and the MR's
//! branch are. Nothing is written, and the Coder never sees the mirror.
use std::{path::Path, process::Stdio};

use armageddon_proto::BranchName;
use tokio::process::Command;

use super::coder::push::{Ran, Transport, run};
use super::review::TIME;

/// The identity, for each role, and every remote's URLs.
const KEYS: &str = r"^(user|author|committer)\.(name|email)$|^remote\..+\.(url|pushurl)$";
const UNREAD: &str = "Your connected repository couldn't be read.";

/// The mirror as a push draft sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// Every matching config entry in the order git lists them, lowest scope first: the key
    /// as git spells it (section and name in lower case), and None for a key with no value.
    pub config: Vec<(String, Option<String>)>,
    /// What the mirror's HEAD names, such as `refs/heads/main`, if it names a branch.
    pub head: Option<String>,
    /// The commit at the mirror's `refs/heads/<source>`, if there is one.
    pub branch: Option<String>,
}

/// One read of `mirror`: its config with the person's own environment (`transport`), its
/// refs with a cleared one.
pub async fn read(
    transport: &Transport,
    git: &Path,
    mirror: &Path,
    source: &BranchName,
) -> Result<Seen, String> {
    if !mirror.is_absolute() {
        return Err(UNREAD.into());
    }
    let config = match run(transport, mirror, &["config", "-z", "--get-regexp", KEYS]).await {
        Ran::Exited {
            code: Some(0),
            stdout,
            ..
        } => entries(&stdout).ok_or_else(|| UNREAD.to_owned())?,
        // No key matches.
        Ran::Exited { code: Some(1), .. } => Vec::new(),
        _ => return Err(UNREAD.into()),
    };
    let head = plain(git, mirror, &["symbolic-ref", "-q", "HEAD"])
        .await?
        .filter(|h| h.starts_with("refs/heads/"));
    let at = format!("refs/heads/{}^{{commit}}", source.as_str());
    let branch = plain(git, mirror, &["rev-parse", "-q", "--verify", &at]).await?;
    Ok(Seen {
        config,
        head,
        branch,
    })
}

/// `git config -z` entries: `key\nvalue\0`, or `key\0` for a key with no value.
fn entries(out: &[u8]) -> Option<Vec<(String, Option<String>)>> {
    let text = std::str::from_utf8(out).ok()?;
    let body = text.strip_suffix('\0')?;
    Some(
        body.split('\0')
            .map(|entry| match entry.split_once('\n') {
                Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
                None => (entry.to_owned(), None),
            })
            .collect(),
    )
}

/// One ref read with the cleared environment every other git of ours gets. Some(line) on
/// exit 0, None on exit 1.
async fn plain(git: &Path, mirror: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let mut named = std::ffi::OsString::from("--git-dir=");
    named.push(mirror);
    let child = Command::new(git)
        .current_dir(mirror)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        .arg(named)
        .args([
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(TIME, child)
        .await
        .map_err(|_| UNREAD.to_owned())?
        .map_err(|_| UNREAD.to_owned())?;
    match out.status.code() {
        Some(0) => {
            let line = String::from_utf8(out.stdout).map_err(|_| UNREAD.to_owned())?;
            Ok(Some(line.trim_end_matches('\n').to_owned()))
        }
        Some(1) => Ok(None),
        _ => Err(UNREAD.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_entries_keep_their_order_and_bare_keys() {
        let out = b"user.name\nDana Ward\0user.email\ndana@example.com\0user.name\0remote.origin.url\ngit@host:pay/api.git\0";
        assert_eq!(
            entries(out).unwrap(),
            [
                ("user.name".into(), Some("Dana Ward".into())),
                ("user.email".into(), Some("dana@example.com".into())),
                ("user.name".into(), None),
                (
                    "remote.origin.url".into(),
                    Some("git@host:pay/api.git".into())
                ),
            ]
        );
        assert_eq!(entries(b"user.name\nx"), None);
    }
}
