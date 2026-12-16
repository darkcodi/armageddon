//! Where the local API listens (plan §3.2), worked out one way for the daemon, the app and
//! `armctl`: `$XDG_RUNTIME_DIR/armageddon/api.sock` on Linux, and
//! `~/Library/Application Support/Armageddon/api.sock` on macOS.
//!
//! The daemon's service has its names here too, and where its file goes, for `armctl service`
//! and the app's Start alike: the systemd user unit [`UNIT`] in
//! `$XDG_CONFIG_HOME/systemd/user/` on Linux, and the launchd agent [`LABEL`] in
//! `~/Library/LaunchAgents/` on macOS.
//!
//! Pure: the environment comes in as a function, so each platform's path is tested on any host.
//! With no runtime folder there is no socket path: nothing is guessed in its place, as another
//! folder could be readable by other accounts.

use std::ffi::OsString;
use std::path::PathBuf;

/// The socket's file name, in its folder.
pub const SOCKET: &str = "api.sock";

/// The systemd user unit that runs the daemon on Linux.
pub const UNIT: &str = "armageddond.service";

/// The launchd agent's label on macOS. Its file is `<LABEL>.plist`.
pub const LABEL: &str = "armageddon.daemon";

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

/// Where the daemon's service file is on `os`, reading the environment through `var`:
/// `$XDG_CONFIG_HOME/systemd/user/armageddond.service` (or `~/.config/systemd/user/…` when that
/// isn't set to an absolute path) on Linux, `~/Library/LaunchAgents/armageddon.daemon.plist` on
/// macOS.
pub fn service_file(os: Os, var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, PathError> {
    let absolute = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let home = || absolute("HOME").ok_or(PathError::NoHome);
    Ok(match os {
        Os::Linux => absolute("XDG_CONFIG_HOME")
            .map_or_else(|| home().map(|h| h.join(".config")), Ok)?
            .join("systemd/user")
            .join(UNIT),
        Os::MacOs => home()?
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist")),
    })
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

    #[test]
    fn linux_s_unit_is_in_the_config_folder() {
        let path = |pairs: &[(&str, &str)]| service_file(Os::Linux, env(pairs));
        assert_eq!(
            path(&[("XDG_CONFIG_HOME", "/home/z/conf"), ("HOME", "/home/z")]).unwrap(),
            Path::new("/home/z/conf/systemd/user/armageddond.service")
        );
        for config in [None, Some(""), Some("conf")] {
            let mut pairs = vec![("HOME", "/home/z")];
            pairs.extend(config.map(|c| ("XDG_CONFIG_HOME", c)));
            assert_eq!(
                path(&pairs).unwrap(),
                Path::new("/home/z/.config/systemd/user/armageddond.service"),
                "{config:?}"
            );
        }
        assert_eq!(path(&[]), Err(PathError::NoHome));
    }

    #[test]
    fn macos_s_agent_is_in_launch_agents() {
        let path = service_file(
            Os::MacOs,
            env(&[("HOME", "/Users/z"), ("XDG_CONFIG_HOME", "/Users/z/conf")]),
        );
        assert_eq!(
            path.unwrap(),
            Path::new("/Users/z/Library/LaunchAgents/armageddon.daemon.plist")
        );
        assert_eq!(service_file(Os::MacOs, env(&[])), Err(PathError::NoHome));
    }
}
