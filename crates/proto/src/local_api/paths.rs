//! Where the local API listens (plan §3.2), worked out one way for the daemon, the app and
//! `armctl`: `$XDG_RUNTIME_DIR/armageddon/api.sock` on Linux, and
//! `~/Library/Application Support/Armageddon/api.sock` on macOS.
//!
//! Pure: the environment comes in as a function, so each platform's path is tested on any host.
//! With no runtime folder there is no socket path: nothing is guessed in its place, as another
//! folder could be readable by other accounts.

use std::ffi::OsString;
use std::path::PathBuf;

/// The socket's file name, in its folder.
pub const SOCKET: &str = "api.sock";

/// The platform whose rules apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
}

impl Os {
    /// The platform this was built for.
    pub const HOST: Os = if cfg!(target_os = "macos") {
        Os::MacOs
    } else {
        Os::Linux
    };
}

/// Why there is no path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// Unset, empty, or not absolute, which the XDG spec says to ignore.
    #[error("XDG_RUNTIME_DIR isn't set to an absolute path")]
    NoRuntimeDir,
    #[error("HOME isn't set to an absolute path")]
    NoHome,
}

/// The API socket's path on `os`, reading the environment through `var`.
pub fn socket(os: Os, var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, PathError> {
    let absolute = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let folder = match os {
        Os::Linux => absolute("XDG_RUNTIME_DIR")
            .ok_or(PathError::NoRuntimeDir)?
            .join("armageddon"),
        Os::MacOs => absolute("HOME")
            .ok_or(PathError::NoHome)?
            .join("Library/Application Support/Armageddon"),
    };
    Ok(folder.join(SOCKET))
}

/// [`socket`] for this host and this process's environment.
pub fn host_socket() -> Result<PathBuf, PathError> {
    socket(Os::HOST, |name| std::env::var_os(name))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.into())
    }

    #[test]
    fn linux_puts_it_in_the_runtime_folder() {
        let path = socket(
            Os::Linux,
            env(&[("XDG_RUNTIME_DIR", "/run/user/1000"), ("HOME", "/home/z")]),
        );
        assert_eq!(
            path.unwrap(),
            Path::new("/run/user/1000/armageddon/api.sock")
        );
    }

    #[test]
    fn linux_guesses_nothing_without_a_runtime_folder() {
        for runtime in [None, Some(""), Some("run/user/1000")] {
            let mut pairs = vec![("HOME", "/home/z")];
            pairs.extend(runtime.map(|r| ("XDG_RUNTIME_DIR", r)));
            assert_eq!(
                socket(Os::Linux, env(&pairs)),
                Err(PathError::NoRuntimeDir),
                "{runtime:?}"
            );
        }
    }

    #[test]
    fn macos_puts_it_in_application_support() {
        let path = socket(
            Os::MacOs,
            env(&[("HOME", "/Users/z"), ("XDG_RUNTIME_DIR", "/run/user/1000")]),
        );
        assert_eq!(
            path.unwrap(),
            Path::new("/Users/z/Library/Application Support/Armageddon/api.sock")
        );
        assert_eq!(socket(Os::MacOs, env(&[])), Err(PathError::NoHome));
    }
}
