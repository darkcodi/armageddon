//! Minimum Git version check for Armageddon's Coder and push execution.
//!
//! The floor is Git 2.32.0, anchored by `GIT_CONFIG_GLOBAL=/dev/null` (2.32.0, without which
//! `push` and `ls-remote` silently read `~/.gitconfig`), `GIT_CONFIG_COUNT` (2.31.0, without
//! which `mirror::Setup::env` is silently ignored), `extensions.objectFormat = sha256` (2.29.0),
//! and `git config -z --show-scope` (2.26.0). It accepts macOS Xcode 15/16 CLT (2.39.x) and
//! Ubuntu 22.04 LTS+ (2.34.1+) while refusing older installations before anything fails mid-fix.

use std::fmt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use armageddon_proto::text::cleaned;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;

/// Minimum Git version required by Armageddon's Coder: `(major, minor, patch)`.
pub const MIN_VERSION: (u32, u32, u32) = (2, 32, 0);
/// Human-readable minimum Git version.
pub const MIN_VERSION_STR: &str = "2.32.0";

/// Bound on `git --version` stdout: a single short line.
const MAX_OUTPUT: u64 = 256;
/// Bound on how long `git --version` may take.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Bound on echoed version text in error messages.
const MAX_RAW_CHARS: usize = 80;

/// Parsed version reported by `git --version`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub prerelease: bool,
    /// The cleaned text after `git version `, e.g. `2.39.5 (Apple Git-154)`.
    pub raw: String,
}

impl GitVersion {
    /// Whether this version meets [`MIN_VERSION`]. A pre-release of the exact floor
    /// (such as `2.32.0-rc0` or `2.32.0.rc1`) is strictly older than `2.32.0`.
    pub fn meets_floor(&self) -> bool {
        (self.major, self.minor, self.patch, !self.prerelease)
            >= (MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2, true)
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Why a Git binary cannot be used by Armageddon's Coder.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VersionError {
    #[error("git isn't named by its full path")]
    NotAbsolute,
    #[error("git could not start: {0} (Armageddon's Coder needs git {MIN_VERSION_STR} or newer)")]
    NotStarted(String),
    #[error(
        "Git didn't report its version. Armageddon's Coder needs git {MIN_VERSION_STR} or newer."
    )]
    Failed,
    #[error("{}", unparseable_message(.0))]
    Unparseable(String),
    #[error("Git {0} is too old for Armageddon's Coder (needs {MIN_VERSION_STR} or newer).")]
    TooOld(GitVersion),
}

fn unparseable_message(found: &str) -> String {
    if found.is_empty() {
        format!(
            "Couldn't read git's version. Armageddon's Coder needs git {MIN_VERSION_STR} or newer."
        )
    } else {
        format!(
            "Couldn't read git's version ({found}). Armageddon's Coder needs git {MIN_VERSION_STR} or newer."
        )
    }
}

/// Parses the output of `git --version`.
pub fn parse(stdout: &str) -> Option<GitVersion> {
    let line = stdout.lines().next()?.trim();
    let rest = line.strip_prefix("git version ")?.trim_start();
    let token = rest.split_ascii_whitespace().next()?;
    let (major, minor, patch, prerelease) = parse_token(token)?;
    let raw = cleaned(rest, MAX_RAW_CHARS);
    if raw.is_empty() {
        return None;
    }
    Some(GitVersion {
        major,
        minor,
        patch,
        prerelease,
        raw,
    })
}

fn parse_token(token: &str) -> Option<(u32, u32, u32, bool)> {
    let mut parts = token.split('.');
    if token.split('.').any(str::is_empty) {
        return None;
    }
    let major = parse_u32(parts.next()?)?;
    let (minor, minor_tail) = split_num_tail(parts.next()?)?;
    if let Some(tail) = minor_tail {
        return Some((major, minor, 0, is_prerelease_tag(tail)));
    }
    match parts.next() {
        None => Some((major, minor, 0, false)),
        Some(p2) => {
            if let Some((patch, tail)) = split_num_tail(p2) {
                let prerelease = match tail {
                    Some(t) => is_prerelease_tag(t),
                    None => parts.next().is_some_and(is_prerelease_tag),
                };
                Some((major, minor, patch, prerelease))
            } else if is_prerelease_tag(p2) {
                Some((major, minor, 0, true))
            } else {
                None
            }
        }
    }
}

fn parse_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn split_num_tail(s: &str) -> Option<(u32, Option<&str>)> {
    match s.split_once('-') {
        Some((num, tail)) if !tail.is_empty() => Some((parse_u32(num)?, Some(tail))),
        Some(_) => None,
        None => Some((parse_u32(s)?, None)),
    }
}

fn is_prerelease_tag(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    lower.starts_with("rc")
        || lower.starts_with("alpha")
        || lower.starts_with("beta")
        || lower.starts_with("pre")
}

/// Runs `git --version` with a cleared environment, bounded output, and a short timeout,
/// refusing any Git below [`MIN_VERSION`] or any unreadable/unparseable answer.
pub async fn check(git: &Path) -> Result<GitVersion, VersionError> {
    if !git.is_absolute() {
        return Err(VersionError::NotAbsolute);
    }
    let mut child = Command::new(git)
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| VersionError::NotStarted(cleaned(&e.to_string(), 160)))?;

    let mut stdout = child.stdout.take().ok_or(VersionError::Failed)?;
    let work = async {
        let mut out = Vec::new();
        (&mut stdout)
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut out)
            .await
            .map_err(|_| VersionError::Failed)?;
        if out.len() as u64 > MAX_OUTPUT {
            let _ = child.kill().await;
            return Err(VersionError::Failed);
        }
        let status = child.wait().await.map_err(|_| VersionError::Failed)?;
        if status.code() != Some(0) {
            return Err(VersionError::Failed);
        }
        Ok(out)
    };
    let out = tokio::time::timeout(TIMEOUT, work)
        .await
        .map_err(|_| VersionError::Failed)??;
    let text = String::from_utf8_lossy(&out);
    let version = parse(&text).ok_or_else(|| {
        let first = text.lines().next().unwrap_or_default().trim();
        VersionError::Unparseable(cleaned(first, MAX_RAW_CHARS))
    })?;
    if !version.meets_floor() {
        return Err(VersionError::TooOld(version));
    }
    Ok(version)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A program that a test can start at once. Only `cp` ever has it open for writing. This
    /// process would share its own handle with whatever another test starts at that moment, and
    /// the system doesn't run a program that is still open.
    pub(crate) fn script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let (draft, path) = (dir.join("draft"), dir.join(name));
        std::fs::write(&draft, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&draft, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut copy = std::process::Command::new("/bin/cp");
        assert!(
            copy.arg("-p")
                .arg(&draft)
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        path
    }

    #[test]
    fn parse_handles_distro_apple_rc_and_dev_versions() {
        for (input, major, minor, patch, pre, ok) in [
            ("git version 2.32.0\n", 2, 32, 0, false, true),
            ("git version 2.34.1\n", 2, 34, 1, false, true),
            ("git version 2.43.0\n", 2, 43, 0, false, true),
            ("git version 2.56.1\r\n", 2, 56, 1, false, true),
            (
                "git version 2.39.5 (Apple Git-154)\n",
                2,
                39,
                5,
                false,
                true,
            ),
            (
                "git version 2.31.1 (Apple Git-130)\n",
                2,
                31,
                1,
                false,
                false,
            ),
            ("git version 2.32\n", 2, 32, 0, false, true),
            ("git version 2.31\n", 2, 31, 0, false, false),
            ("git version 2.32.0-rc0\n", 2, 32, 0, true, false),
            ("git version 2.32.0.rc1\n", 2, 32, 0, true, false),
            ("git version 2.32-rc0\n", 2, 32, 0, true, false),
            ("git version 2.32.rc0\n", 2, 32, 0, true, false),
            ("git version 2.46.0.rc0\n", 2, 46, 0, true, true),
            ("git version 2.46.0-rc1\n", 2, 46, 0, true, true),
            ("git version 2.32.0.123.gabcdef\n", 2, 32, 0, false, true),
            ("git version 2.34.1.vfs.0.0\n", 2, 34, 1, false, true),
            ("git version 2.39.0.windows.1\n", 2, 39, 0, false, true),
            ("git version 2.31.9\n", 2, 31, 9, false, false),
            ("git version 2.30.2\n", 2, 30, 2, false, false),
            ("git version 1.9.5\n", 1, 9, 5, false, false),
            ("git version 3.0.0\n", 3, 0, 0, false, true),
        ] {
            let v = parse(input).unwrap_or_else(|| panic!("expected parse for {input:?}"));
            assert_eq!(
                (v.major, v.minor, v.patch, v.prerelease),
                (major, minor, patch, pre),
                "{input:?}"
            );
            assert_eq!(v.meets_floor(), ok, "{input:?}");
        }
    }

    #[test]
    fn parse_rejects_malformed_and_sanitizes_raw() {
        for bad in [
            "",
            "\n",
            "not git\n",
            "git version \n",
            "git version foo\n",
            "git version 2\n",
            "git version 2.x\n",
            "git version 2..0\n",
            "git version 2.32.\n",
            "git version +2.32.0\n",
            "git version 2.32-\n",
            "git version 2.32.bogus\n",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        let v = parse("git version 2.39.5 (\u{202e}Apple Git-154)\n").unwrap();
        assert!(!v.raw.contains('\u{202e}'), "{:?}", v.raw);
    }

    #[tokio::test]
    async fn check_accepts_floor_and_refuses_old_unparseable_and_broken_wrappers() {
        let dir = tempfile::tempdir().unwrap();

        let exact = script(dir.path(), "git-232", "echo 'git version 2.32.0'");
        let v = check(&exact).await.unwrap();
        assert_eq!(v.raw, "2.32.0");

        let apple_ok = script(
            dir.path(),
            "git-apple-ok",
            "echo 'git version 2.39.5 (Apple Git-154)'",
        );
        let v = check(&apple_ok).await.unwrap();
        assert_eq!(v.raw, "2.39.5 (Apple Git-154)");

        let old = script(dir.path(), "git-230", "echo 'git version 2.30.2'");
        let err = check(&old).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Git 2.30.2 is too old for Armageddon's Coder (needs 2.32.0 or newer)."
        );

        let apple_old = script(
            dir.path(),
            "git-apple-old",
            "echo 'git version 2.31.1 (Apple Git-130)'",
        );
        let err = check(&apple_old).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Git 2.31.1 (Apple Git-130) is too old for Armageddon's Coder (needs 2.32.0 or newer)."
        );

        let rc_old = script(dir.path(), "git-232-rc", "echo 'git version 2.32.0-rc0'");
        let err = check(&rc_old).await.unwrap_err();
        assert!(matches!(err, VersionError::TooOld(_)), "{err:?}");

        let garbage = script(dir.path(), "git-bad", "echo 'not git at all'");
        let err = check(&garbage).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Couldn't read git's version (not git at all). Armageddon's Coder needs git 2.32.0 or newer."
        );

        let empty = script(dir.path(), "git-empty", "exit 0");
        let err = check(&empty).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Couldn't read git's version. Armageddon's Coder needs git 2.32.0 or newer."
        );

        let clt_stub = script(dir.path(), "git-stub", "exit 1");
        let err = check(&clt_stub).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Git didn't report its version. Armageddon's Coder needs git 2.32.0 or newer."
        );

        let missing = dir.path().join("no-such-git");
        let err = check(&missing).await.unwrap_err();
        assert!(matches!(err, VersionError::NotStarted(_)), "{err:?}");
        assert!(err.to_string().contains("git could not start"), "{err}");
        assert!(err.to_string().contains("2.32.0"), "{err}");

        let err = check(Path::new("git")).await.unwrap_err();
        assert_eq!(err, VersionError::NotAbsolute);
    }
}
