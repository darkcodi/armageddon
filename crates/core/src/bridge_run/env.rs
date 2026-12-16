//! The environment a command-mode bridge starts with (SPEC §7.2).
//!
//! A bridge starts from an empty environment. It gets, in this order: the variables
//! below from the daemon's own environment, the extra variables its registration
//! names, and SPEC's five `ARMAGEDDON_*` variables, last, so nothing overrides them.
//!
//! An allow-list, not the daemon's whole environment: that holds what no bridge
//! should see, such as credentials (`ANTHROPIC_API_KEY` and the like, which plan §3.5
//! strips for agents too) and systemd's `NOTIFY_SOCKET`, `LISTEN_FDS` and
//! `INVOCATION_ID`, with which a child could speak to systemd as the daemon.
//! Anything else a bridge needs goes in its registration.

/// Variables passed through by exact name.
const PASSED: &[&str] = &[
    // Finding programs and the home folder.
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    // Text encoding and local time in the bridge's own output.
    "LANG",
    "LANGUAGE",
    "TZ",
    "TMPDIR",
    // Standard locations.
    "XDG_RUNTIME_DIR",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    // The keyring, where SPEC §19 tells bridges to keep their secrets.
    "DBUS_SESSION_BUS_ADDRESS",
    // A corporate CA and proxy, for bridges to work systems.
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
];

/// Whether the daemon passes its own value of `name` to a bridge.
pub fn is_passed(name: &str) -> bool {
    PASSED.contains(&name) || name.starts_with("LC_")
}

/// Names a registration may not set: SPEC §7.2's, which the daemon sets itself.
pub fn is_reserved(name: &str) -> bool {
    name.starts_with("ARMAGEDDON_")
}

/// The part of `vars` (the daemon's environment) a bridge inherits, sorted by name.
pub fn inherited(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vars.into_iter().filter(|(k, _)| is_passed(k)).collect();
    out.sort();
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn only_the_allow_list_passes() {
        let daemon = kv(&[
            ("PATH", "/usr/bin"),
            ("HOME", "/home/me"),
            ("LC_TIME", "en_GB.UTF-8"),
            ("https_proxy", "http://proxy:3128"),
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("GITLAB_TOKEN", "glpat-secret"),
            ("NOTIFY_SOCKET", "/run/user/1000/systemd/notify"),
            ("LISTEN_FDS", "1"),
            ("INVOCATION_ID", "abc"),
            ("ARMAGEDDON_TOKEN", "armb_daemon_own"),
            ("LD_PRELOAD", "/tmp/evil.so"),
        ]);
        assert_eq!(
            inherited(daemon),
            kv(&[
                ("HOME", "/home/me"),
                ("LC_TIME", "en_GB.UTF-8"),
                ("PATH", "/usr/bin"),
                ("https_proxy", "http://proxy:3128"),
            ])
        );
    }

    #[test]
    fn armageddon_names_are_reserved() {
        assert!(is_reserved("ARMAGEDDON_TOKEN"));
        assert!(is_reserved("ARMAGEDDON_ANYTHING"));
        assert!(!is_reserved("SLACK_TOKEN"));
    }
}
