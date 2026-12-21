//! Hard credential denylist and filesystem allow-write helpers for agent sandboxing.

use std::path::{Path, PathBuf};

/// Relative paths under `$HOME` that no agent may ever read via built-in tools or Bash.
pub const CREDENTIAL_DIRS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".claude",
    ".config/gh",
    ".config/gcloud",
    ".kube",
    ".netrc",
    ".git-credentials",
];

/// Returns the hard credential denylist for an agent run.
///
/// Includes the user's sensitive credential files/directories under `home` plus Armageddon's
/// `data_dir` and `runtime_dir`. Paths are returned deduplicated in a deterministic order;
/// both existing and not-yet-existing paths are kept so a hook denies creating or probing them.
pub fn default_deny_read(
    home: Option<&Path>,
    data_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
) -> Vec<PathBuf> {
    default_deny_read_with_socket(home, data_dir, runtime_dir, None)
}

/// Like [`default_deny_read`], also adding the parent directory of `api_socket` when provided.
pub fn default_deny_read_with_socket(
    home: Option<&Path>,
    data_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
    api_socket: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        for rel in CREDENTIAL_DIRS {
            push(home.join(rel));
        }
    }
    if let Some(data) = data_dir.filter(|d| d.is_absolute()) {
        push(data.to_path_buf());
    }
    if let Some(rt) = runtime_dir.filter(|d| d.is_absolute()) {
        push(rt.to_path_buf());
    }
    if let Some(sock) = api_socket.filter(|s| s.is_absolute())
        && let Some(parent) = sock
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
    {
        push(parent.to_path_buf());
    }
    out
}

/// Canonicalizes only the paths that currently exist on disk, deduplicated in order.
/// Used for `sandbox.filesystem.allowWrite` because `bwrap` refuses non-existent bind mounts.
pub fn canonical_existing(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if let Ok(canon) = std::fs::canonicalize(p)
            && !out.contains(&canon)
        {
            out.push(canon);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_deny_read_contains_credentials_and_armageddon_dirs() {
        let home = Path::new("/home/alice");
        let data = Path::new("/home/alice/.local/share/armageddon");
        let rt = Path::new("/run/user/1000/armageddon");
        let sock = Path::new("/tmp/arm-sock/api.sock");

        let deny = default_deny_read_with_socket(Some(home), Some(data), Some(rt), Some(sock));
        for rel in CREDENTIAL_DIRS {
            assert!(deny.contains(&home.join(rel)), "missing {rel}");
        }
        assert!(deny.contains(&data.to_path_buf()));
        assert!(deny.contains(&rt.to_path_buf()));
        assert!(deny.contains(&PathBuf::from("/tmp/arm-sock")));
    }

    #[test]
    fn default_deny_read_deduplicates_and_ignores_relative_paths() {
        let rt = Path::new("/run/user/1000/armageddon");
        let sock = Path::new("/run/user/1000/armageddon/api.sock");
        let deny = default_deny_read_with_socket(
            Some(Path::new("relative/home")),
            None,
            Some(rt),
            Some(sock),
        );
        assert_eq!(deny, vec![rt.to_path_buf()]);
    }

    #[test]
    fn canonical_existing_filters_missing_and_deduplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let missing = tmp.path().join("nope");

        let got = canonical_existing(&[real.clone(), link, missing]);
        assert_eq!(got, vec![std::fs::canonicalize(&real).unwrap()]);
    }
}
