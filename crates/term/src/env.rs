//! The environment the terminal's program gets (plan §4, S2's answer).
//!
//! Alacritty's PTY hands the child its own process's whole environment and adds to it, so the
//! program runs through `/usr/bin/env -i` with exactly this list: a short set kept from the
//! app's environment, [`SET`], then the caller's own. Nothing of the app's run (`CLAUDE*`,
//! `ARMAGEDDON_*`, `ANTHROPIC_*`, `OLO_ARMADA_*`) reaches the session. `XDG_RUNTIME_DIR`
//! isn't set, so a program that finds the daemon's socket by it won't find it. The folder
//! itself isn't secret: an absolute `WAYLAND_DISPLAY`, or an `XAUTHORITY` that lives there,
//! names it. What guards the socket is the daemon's `decide` and the fence (the plan's risks
//! table), not this list.

use std::ffi::{OsStr, OsString};
use std::path::Path;

/// Kept from the parent by name, on every system.
const KEPT: [&str; 9] = [
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "TMPDIR",
    // Where Claude Code's sign-in lives.
    "CLAUDE_CONFIG_DIR",
    // Claude Code's Bash tool starts the person's shell from it, as the daemon's own runs do.
    "SHELL",
    // Claude Code's Ctrl-G opens the prompt in $EDITOR: someone driving expects their own.
    "EDITOR",
    "VISUAL",
];

/// Kept on Linux, for the clipboard (`wl-paste`, `xclip`: Claude Code's image paste) and
/// `xdg-open`. `WAYLAND_DISPLAY` is kept too, made absolute ([`child_env`]).
const DISPLAY: [&str; 2] = ["DISPLAY", "XAUTHORITY"];

const WAYLAND_DISPLAY: &str = "WAYLAND_DISPLAY";
const XDG_RUNTIME_DIR: &str = "XDG_RUNTIME_DIR";

/// Set on every program.
pub const SET: [(&str, &str); 2] = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];

/// Whether a parent's variable is kept, on Linux or not.
fn kept(name: &OsStr, linux: bool) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    KEPT.contains(&name)
        || name.starts_with("LC_")
        || (linux && (DISPLAY.contains(&name) || name == WAYLAND_DISPLAY))
}

/// The program's whole environment: the kept variables of `parent`, [`SET`], then `added`.
/// A later name replaces an earlier one, so the caller's own win.
///
/// `WAYLAND_DISPLAY` is made absolute against the parent's `XDG_RUNTIME_DIR` (libwayland
/// takes an absolute one as the socket's path), so `XDG_RUNTIME_DIR` itself needn't be set.
/// A relative one with no `XDG_RUNTIME_DIR` to resolve it is dropped.
pub fn child_env<I>(parent: I, added: &[(OsString, OsString)]) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    filter(parent, added, cfg!(target_os = "linux"))
}

fn filter<I>(parent: I, added: &[(OsString, OsString)], linux: bool) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let parent: Vec<(OsString, OsString)> = parent.into_iter().collect();
    let runtime = parent
        .iter()
        .find(|(k, _)| k == XDG_RUNTIME_DIR)
        .map(|(_, v)| v.clone());
    let mut out: Vec<(OsString, OsString)> = Vec::new();
    for (k, v) in parent {
        if !kept(&k, linux) {
            continue;
        }
        if k == WAYLAND_DISPLAY && !Path::new(&v).is_absolute() {
            match &runtime {
                Some(dir) if !v.is_empty() => {
                    out.push((k, Path::new(dir).join(&v).into_os_string()));
                }
                _ => {}
            }
            continue;
        }
        out.push((k, v));
    }
    let set = SET
        .iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    for (k, v) in set.chain(added.iter().cloned()) {
        out.retain(|(name, _)| *name != k);
        out.push((k, v));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    fn get<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a str> {
        env.iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.to_str())
    }

    const PARENT: [(&str, &str); 26] = [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/u"),
        ("USER", "u"),
        ("LANG", "en_GB.UTF-8"),
        ("LC_ALL", "en_GB.UTF-8"),
        ("LC_TIME", "C"),
        ("TMPDIR", "/home/u/tmp"),
        ("CLAUDE_CONFIG_DIR", "/home/u/.claude-work"),
        ("SHELL", "/bin/zsh"),
        ("EDITOR", "nvim"),
        ("VISUAL", "code -w"),
        ("DISPLAY", ":0"),
        ("XAUTHORITY", "/run/user/1000/.Xauth"),
        ("WAYLAND_DISPLAY", "wayland-0"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
        ("SSH_AUTH_SOCK", "/run/user/1000/ssh"),
        ("CLAUDE_X", "1"),
        ("CLAUDECODE", "1"),
        ("ARMAGEDDON_X", "1"),
        ("ANTHROPIC_X", "1"),
        ("OLO_ARMADA_X", "1"),
        ("TERM", "dumb"),
        ("COLORTERM", "no"),
        ("LCX", "1"),
        ("XDG_SESSION_TYPE", "wayland"),
    ];

    #[test]
    fn only_the_kept_list_set_and_added_arrive() {
        let env = filter(os(&PARENT), &os(&[("CLAUDE_CODE_X", "1")]), true);
        let mut names: Vec<&str> = env.iter().filter_map(|(k, _)| k.to_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "CLAUDE_CODE_X",
                "CLAUDE_CONFIG_DIR",
                "COLORTERM",
                "DISPLAY",
                "EDITOR",
                "HOME",
                "LANG",
                "LC_ALL",
                "LC_TIME",
                "PATH",
                "SHELL",
                "TERM",
                "TMPDIR",
                "USER",
                "VISUAL",
                "WAYLAND_DISPLAY",
                "XAUTHORITY",
            ]
        );
        assert_eq!(get(&env, "TERM"), Some("xterm-256color"));
        assert_eq!(get(&env, "COLORTERM"), Some("truecolor"));
        assert_eq!(get(&env, "PATH"), Some("/usr/bin:/bin"));
        assert_eq!(get(&env, "VISUAL"), Some("code -w"));
    }

    #[test]
    fn off_linux_the_displays_go() {
        let env = filter(os(&PARENT), &[], false);
        for name in ["DISPLAY", "XAUTHORITY", "WAYLAND_DISPLAY"] {
            assert_eq!(get(&env, name), None, "{name}");
        }
        assert_eq!(get(&env, "HOME"), Some("/home/u"));
    }

    #[test]
    fn wayland_display_is_made_absolute_and_xdg_runtime_dir_isnt_set() {
        let env = filter(os(&PARENT), &[], true);
        assert_eq!(
            get(&env, "WAYLAND_DISPLAY"),
            Some("/run/user/1000/wayland-0")
        );
        assert_eq!(get(&env, "XDG_RUNTIME_DIR"), None);
        // Already absolute: kept as it is.
        let env = filter(
            os(&[
                ("WAYLAND_DISPLAY", "/tmp/w-1"),
                ("XDG_RUNTIME_DIR", "/run/x"),
            ]),
            &[],
            true,
        );
        assert_eq!(get(&env, "WAYLAND_DISPLAY"), Some("/tmp/w-1"));
        // Relative, and nothing to resolve it against: dropped.
        let env = filter(os(&[("WAYLAND_DISPLAY", "wayland-0")]), &[], true);
        assert_eq!(get(&env, "WAYLAND_DISPLAY"), None);
        // Empty: dropped.
        let env = filter(
            os(&[("WAYLAND_DISPLAY", ""), ("XDG_RUNTIME_DIR", "/run/x")]),
            &[],
            true,
        );
        assert_eq!(get(&env, "WAYLAND_DISPLAY"), None);
    }

    #[test]
    fn the_callers_own_win_over_kept_and_set() {
        let env = filter(
            os(&PARENT),
            &os(&[("TERM", "xterm"), ("PATH", "/opt/bin"), ("PATH", "/last")]),
            true,
        );
        assert_eq!(get(&env, "TERM"), Some("xterm"));
        assert_eq!(get(&env, "PATH"), Some("/last"));
        assert_eq!(env.iter().filter(|(k, _)| k == "PATH").count(), 1);
        assert_eq!(env.iter().filter(|(k, _)| k == "TERM").count(), 1);
    }

    #[test]
    fn a_name_that_isnt_utf8_is_dropped() {
        use std::os::unix::ffi::OsStringExt as _;
        let parent = vec![
            (
                OsString::from_vec(b"PATH\xff".to_vec()),
                OsString::from("x"),
            ),
            (OsString::from("PATH"), OsString::from("/bin")),
        ];
        let env = filter(parent, &[], true);
        assert_eq!(env.len(), 3, "{env:?}");
        assert_eq!(get(&env, "PATH"), Some("/bin"));
    }
}
