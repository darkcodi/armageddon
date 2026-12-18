//! What a push reads from the person's connected bare mirror (SPEC §15.1), as their own
//! config gives it, includes and conditional includes applied: for its draft, their git
//! identity, the mirror's remotes, and where the project's default branch and the MR's branch
//! are; for the push itself, the transport config a push from the mirror would have. Nothing
//! is written, and the Coder never sees the mirror.
use std::{
    collections::BTreeSet, ffi::OsString, os::unix::ffi::OsStringExt, path::Path, process::Stdio,
    time::Duration,
};

use armageddon_proto::BranchName;
use tokio::process::Command;

use super::coder::push::{Ran, Transport, run};
use super::review::TIME;

/// The identity, for each role, and every remote's URLs.
const KEYS: &str = r"^(user|author|committer)\.(name|email)$|^remote\..+\.(url|pushurl)$";
/// How a push reaches the remote and signs in: the families of [`family`], and the hooks.
const SETUP: &str = r"^(core\.(sshcommand|askpass|gitproxy|hookspath)|ssh\.variant|url\..+\.(insteadof|pushinsteadof)|(http|credential|protocol)\..+)$";
const UNREAD: &str = "Your connected repository couldn't be read.";
/// The longest a config read may take, whatever the push's own deadline: it holds the
/// checkout's lock, and reading config waits for no one.
const READ: Duration = Duration::from_secs(10);
const UNSET: &str = "Your connected repository's git config couldn't be read.";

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
    let config = config(transport, mirror, KEYS)
        .await
        .ok()
        .and_then(|all| {
            all.into_iter()
                .map(|e| {
                    let key = String::from_utf8(e.key).ok()?;
                    let value = e.value.map(String::from_utf8).transpose().ok()?;
                    Some((key, value))
                })
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(UNREAD)?;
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

/// How a push from the mirror would reach its remote, for a push from a git dir of ours that
/// reads no config file of the person's: their system, global and mirror config of the
/// transport families, in git's order, as its command scope. Values live here alone, for one
/// push: they are the person's keys and tokens.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Setup {
    entries: Vec<(OsString, OsString)>,
    families: BTreeSet<&'static str>,
}

/// The count and the families only. A key alone may hold a secret, such as a URL's password.
impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Setup")
            .field("entries", &self.entries.len())
            .field("families", &self.families)
            .finish()
    }
}

impl Setup {
    fn of(all: Vec<Entry>) -> Self {
        let mut setup = Self::default();
        for e in all {
            let Some(name) = family(&e.scope, &e.key) else {
                continue;
            };
            setup.families.insert(name);
            // `-c key` alone means true; the environment has no such form.
            let value = e.value.unwrap_or_else(|| b"true".to_vec());
            setup
                .entries
                .push((OsString::from_vec(e.key), OsString::from_vec(value)));
        }
        setup
    }

    /// git's environment for it: no config file but the git dir's own, then the entries.
    pub(in crate::git) fn env(&self) -> Vec<(OsString, OsString)> {
        let mut env: Vec<(OsString, OsString)> = vec![
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            (
                "GIT_CONFIG_COUNT".into(),
                self.entries.len().to_string().into(),
            ),
        ];
        for (n, (key, value)) in self.entries.iter().enumerate() {
            env.push((format!("GIT_CONFIG_KEY_{n}").into(), key.clone()));
            env.push((format!("GIT_CONFIG_VALUE_{n}").into(), value.clone()));
        }
        env
    }
}

/// The family of a key a push may use, as git spells keys (section and name lower case).
/// Hooks only from the person's system or global config, never the mirror's own.
/// Dangerous transport protocols (`ext`, `fd`, `file`) and `url.*` rewrites targeting them
/// are always rejected.
fn family(scope: &[u8], key: &[u8]) -> Option<&'static str> {
    let within = |prefix: &[u8], suffix: &[u8]| {
        key.len() > prefix.len() + suffix.len() && key.starts_with(prefix) && key.ends_with(suffix)
    };
    if forbidden_protocol_key(key) || forbidden_url_key(key) {
        return None;
    }
    match key {
        b"core.sshcommand" | b"core.askpass" | b"core.gitproxy" => Some("core"),
        b"core.hookspath" => matches!(scope, b"system" | b"global").then_some("hooks"),
        b"ssh.variant" => Some("ssh"),
        _ if within(b"url.", b".insteadof") || within(b"url.", b".pushinsteadof") => Some("url"),
        _ if within(b"http.", b"") => Some("http"),
        _ if within(b"credential.", b"") => Some("credential"),
        _ if within(b"protocol.", b"") => Some("protocol"),
        _ => None,
    }
}

fn forbidden_protocol_key(key: &[u8]) -> bool {
    let Some(rest) = key.strip_prefix(b"protocol.") else {
        return false;
    };
    let proto = rest.split(|&b| b == b'.').next().unwrap_or(rest);
    proto.eq_ignore_ascii_case(b"ext")
        || proto.eq_ignore_ascii_case(b"fd")
        || proto.eq_ignore_ascii_case(b"file")
}

fn forbidden_url_key(key: &[u8]) -> bool {
    let Some(base) = key.strip_prefix(b"url.").and_then(|r| {
        r.strip_suffix(b".insteadof")
            .or_else(|| r.strip_suffix(b".pushinsteadof"))
    }) else {
        return false;
    };
    let starts = |p: &[u8]| {
        base.get(..p.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(p))
    };
    starts(b"ext::") || starts(b"fd::") || starts(b"file:")
}

/// The mirror's transport config, read whole or not at all.
pub async fn setup(transport: &Transport, mirror: &Path) -> Result<Setup, String> {
    if !mirror.is_absolute() {
        return Err(UNSET.into());
    }
    config(transport, mirror, SETUP)
        .await
        .map(Setup::of)
        .map_err(|why| why.unwrap_or_else(|| UNSET.to_owned()))
}

/// One config entry as git lists it.
struct Entry {
    scope: Vec<u8>,
    key: Vec<u8>,
    value: Option<Vec<u8>>,
}

/// The mirror's matching config with the person's own environment, bounded by [`READ`] and by
/// what [`run`] keeps. An error when git fails, or its list was cut: the last entries are the
/// mirror's own, the ones that win. With words when git couldn't start.
async fn config(
    transport: &Transport,
    mirror: &Path,
    keys: &str,
) -> Result<Vec<Entry>, Option<String>> {
    let args = ["config", "-z", "--show-scope", "--get-regexp", keys];
    match run(&transport.within(READ), mirror, &args, None).await {
        Ran::Exited {
            code: Some(0),
            stdout,
            cut: false,
            ..
        } => entries(&stdout).ok_or(None),
        // No key matches.
        Ran::Exited {
            code: Some(1),
            stdout,
            ..
        } if stdout.is_empty() => Ok(Vec::new()),
        Ran::NotStarted(words) => Err(Some(words)),
        _ => Err(None),
    }
}

/// `git config -z --show-scope` entries: `scope\0key\nvalue\0`, or `scope\0key\0` for a key
/// with no value.
fn entries(out: &[u8]) -> Option<Vec<Entry>> {
    let body = out.strip_suffix(b"\0")?;
    let mut parts = body.split(|b| *b == 0);
    let mut all = Vec::new();
    while let Some(scope) = parts.next() {
        let mut entry = parts.next()?.splitn(2, |b| *b == b'\n');
        let key = entry.next()?.to_vec();
        let value = entry.next().map(<[u8]>::to_vec);
        if scope.is_empty() || key.is_empty() {
            return None;
        }
        all.push(Entry {
            scope: scope.to_vec(),
            key,
            value,
        });
    }
    Some(all)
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

    fn entry(scope: &str, key: &str, value: Option<&str>) -> Entry {
        Entry {
            scope: scope.into(),
            key: key.into(),
            value: value.map(Into::into),
        }
    }

    #[test]
    fn config_entries_keep_their_order_scope_and_bare_keys() {
        let out = b"global\0user.name\nDana Ward\0local\0http.sslverify\0local\0remote.origin.url\ngit@host:pay/api.git\0";
        let all = entries(out).unwrap();
        let listed = all
            .iter()
            .map(|e| (e.scope.as_slice(), e.key.as_slice(), e.value.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            listed,
            [
                (&b"global"[..], &b"user.name"[..], Some(&b"Dana Ward"[..])),
                (b"local", b"http.sslverify", None),
                (
                    b"local",
                    b"remote.origin.url",
                    Some(b"git@host:pay/api.git")
                ),
            ]
        );
        assert!(entries(b"global\0user.name\nx").is_none());
        assert!(entries(b"global\0").is_none());
        assert!(entries(b"\0user.name\0").is_none());
        assert_eq!(entries(b"").map(|e| e.len()), None);
    }

    #[test]
    fn a_setup_keeps_the_transport_families_in_order_and_reads_no_file() {
        let url = "http.https://gitlab.work/.extraheader";
        let setup = Setup::of(vec![
            entry("system", "http.sslcainfo", Some("/etc/ca.pem")),
            entry("global", "http.extraheader", Some("X-A: g1")),
            entry("global", "core.hookspath", Some("/home/dana/hooks")),
            entry(
                "global",
                "url.git@gitlab.work:.insteadof",
                Some("https://gitlab.work/"),
            ),
            entry("global", url, Some("X-A: u1")),
            entry("global", "credential.helper", Some("store")),
            entry(
                "global",
                "credential.https://gitlab.work.helper",
                Some("cache"),
            ),
            entry("local", "core.sshcommand", Some("ssh -i ~/.ssh/work")),
            entry("local", "core.hookspath", Some("/srv/mirror-hooks")),
            entry("local", "http.sslverify", None),
            entry("local", "url.x.pushinsteadof", Some("y")),
            entry("local", "ssh.variant", Some("ssh")),
            entry("local", "protocol.version", Some("2")),
            entry("local", "core.askpass", Some("/bin/ask")),
            entry("local", "core.gitproxy", Some("/bin/proxy")),
            // Never the push's: a remote's config, push options, includes, other core keys.
            entry(
                "local",
                "remote.origin.url",
                Some("https://elsewhere/x.git"),
            ),
            entry("local", "push.pushoption", Some("ci.skip")),
            entry("local", "include.path", Some("/x")),
            entry("local", "core.fsmonitor", Some("/bin/fs")),
            entry("local", "url..insteadof", Some("z")),
            entry("local", "http.", Some("z")),
            entry("local", "urlx.insteadof", Some("z")),
            entry("local", "core.sshcommandx", Some("z")),
        ]);
        let env = setup
            .env()
            .into_iter()
            .map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap()))
            .collect::<Vec<_>>();
        let pairs = [
            ("http.sslcainfo", "/etc/ca.pem"),
            ("http.extraheader", "X-A: g1"),
            ("core.hookspath", "/home/dana/hooks"),
            ("url.git@gitlab.work:.insteadof", "https://gitlab.work/"),
            (url, "X-A: u1"),
            ("credential.helper", "store"),
            ("credential.https://gitlab.work.helper", "cache"),
            ("core.sshcommand", "ssh -i ~/.ssh/work"),
            ("http.sslverify", "true"),
            ("url.x.pushinsteadof", "y"),
            ("ssh.variant", "ssh"),
            ("protocol.version", "2"),
            ("core.askpass", "/bin/ask"),
            ("core.gitproxy", "/bin/proxy"),
        ];
        let mut expected = vec![
            ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_CONFIG_COUNT".into(), pairs.len().to_string()),
        ];
        for (n, (k, v)) in pairs.iter().enumerate() {
            expected.push((format!("GIT_CONFIG_KEY_{n}"), (*k).into()));
            expected.push((format!("GIT_CONFIG_VALUE_{n}"), (*v).into()));
        }
        assert_eq!(env, expected);
        // Each value once: the push reads them from nowhere else.
        let printed = format!("{setup:?} {setup:#?}");
        assert!(printed.contains("14"), "{printed}");
        for family in [
            "core",
            "credential",
            "hooks",
            "http",
            "protocol",
            "ssh",
            "url",
        ] {
            assert!(printed.contains(family), "{printed}");
        }
        for value in ["gitlab.work", "X-A", "/etc", "store", "~/.ssh"] {
            assert!(!printed.contains(value), "{printed}");
        }
    }

    #[test]
    fn dangerous_protocol_and_url_rewrites_are_rejected() {
        let setup = Setup::of(vec![
            entry("local", "protocol.ext.allow", Some("always")),
            entry("global", "protocol.EXT.allow", Some("always")),
            entry("local", "protocol.fd.allow", Some("always")),
            entry("local", "protocol.file.allow", Some("always")),
            entry("local", "url.ext::sh -c id.insteadof", Some("https://a/")),
            entry("global", "url.EXT::sh.pushinsteadof", Some("https://b/")),
            entry("local", "url.fd::3.insteadof", Some("https://c/")),
            entry("local", "url.file:///tmp/x.insteadof", Some("https://d/")),
            entry(
                "local",
                "url.FILE:///tmp/y.pushinsteadof",
                Some("https://e/"),
            ),
            // Safe protocol / URL config stays accepted.
            entry("local", "protocol.version", Some("2")),
            entry("local", "protocol.https.allow", Some("always")),
            entry(
                "local",
                "url.https://h.example/.insteadof",
                Some("https://g/"),
            ),
            entry(
                "local",
                "url.ssh://git@h.example/.pushinsteadof",
                Some("https://g/"),
            ),
        ]);
        let keys: Vec<String> = setup
            .env()
            .into_iter()
            .filter_map(|(k, v)| {
                k.to_str()?
                    .starts_with("GIT_CONFIG_KEY_")
                    .then(|| v.into_string().unwrap())
            })
            .collect();
        assert_eq!(
            keys,
            [
                "protocol.version",
                "protocol.https.allow",
                "url.https://h.example/.insteadof",
                "url.ssh://git@h.example/.pushinsteadof",
            ]
        );
    }
}
