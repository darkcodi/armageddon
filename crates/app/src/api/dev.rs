//! Debug builds only: where the app finds the daemon and keeps its cache, and what Start runs,
//! for tests and pictures, so nothing run from a debug build touches the person's own
//! Armageddon. A release build reads none of them.

use std::ffi::OsString;

/// The API socket's path, in place of [`armageddon_proto::local_api::paths::host_socket`].
pub const SOCKET: &str = "ARMAGEDDON_DEV_SOCKET";
/// The cache folder, in place of the platform's.
pub const CACHE: &str = "ARMAGEDDON_DEV_CACHE";
/// The folder of the app's local config files (such as `layout.json`), in place of the one beside `config.toml`.
pub const CONFIG: &str = "ARMAGEDDON_DEV_CONFIG";
/// The program Start runs, in place of `armageddond`. With [`SOCKET`] set and this not, Start
/// runs nothing: a daemon started then would use the person's own socket and data.
pub const DAEMON: &str = "ARMAGEDDON_DEV_DAEMON";

/// `name`'s value in a debug build; nothing in a release build.
pub fn var(name: &str) -> Option<OsString> {
    gated(cfg!(debug_assertions), name, |n| std::env::var_os(n))
}

/// `name`'s value through `env` when `debug`, and only then; an empty value is none.
fn gated(debug: bool, name: &str, env: impl Fn(&str) -> Option<OsString>) -> Option<OsString> {
    if !debug {
        return None;
    }
    env(name).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(_: &str) -> Option<OsString> {
        Some("/tmp/somewhere".into())
    }

    #[test]
    fn a_release_build_reads_none_of_them() {
        for name in [SOCKET, CACHE, DAEMON] {
            assert_eq!(gated(false, name, set), None, "{name}");
            assert_eq!(gated(true, name, set), Some("/tmp/somewhere".into()));
            assert_eq!(gated(true, name, |_| Some("".into())), None);
        }
    }
}
