//! `cargo xtask install [--prefix DIR]` (Linux, plan §3.7): the release binaries side by side
//! in `<prefix>/bin` (the daemon lets only the `armageddon` beside it decide), the `.desktop`
//! file, and the icon in the hicolor theme. The default prefix is `~/.local`.
//!
//! It writes nothing else: not the data folder (plan §3.2), not the config, not the keyring.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crate::icons;

/// The binaries installed, side by side.
pub const BINARIES: [&str; 3] = ["armageddon", "armageddond", "armctl"];
/// The hicolor sizes installed (the theme stops at 512).
pub const HICOLOR: [u32; 7] = [16, 32, 48, 64, 128, 256, 512];

/// Builds the release binaries and installs them, the `.desktop` file and the icons.
pub fn install(root: &Path, args: &[&str]) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("install is for Linux; on macOS, `cargo xtask bundle`".to_owned());
    }
    let prefix = match args {
        [] => PathBuf::from(std::env::var_os("HOME").ok_or("HOME isn't set: give --prefix")?)
            .join(".local"),
        ["--prefix", dir] => PathBuf::from(dir),
        _ => return Err("usage: cargo xtask install [--prefix DIR]".to_owned()),
    };
    let mut build = vec!["build", "--release", "--locked"];
    for bin in BINARIES {
        build.extend(["--bin", bin]);
    }
    crate::cargo(&build)?;
    let bins = crate::target_dir(root).join("release");
    let written = install_into(root, &prefix, &bins)?;
    for path in written {
        eprintln!("xtask: installed {}", path.display());
    }
    Ok(())
}

/// Installs into `prefix` the binaries found in `bins`, the `.desktop` file and the icons, and
/// says what it wrote.
pub fn install_into(root: &Path, prefix: &Path, bins: &Path) -> Result<Vec<PathBuf>, String> {
    let bin = prefix.join("bin");
    let desktop = desktop_entry(&bin)?;
    let mut written = Vec::new();
    for name in BINARIES {
        let from = bins.join(name);
        let bytes = fs::read(&from).map_err(|e| format!("{}: {e}", from.display()))?;
        written.push(put(&bin.join(name), &bytes, 0o755)?);
    }
    let apps = prefix.join("share/applications");
    written.push(put(
        &apps.join(format!("{}.desktop", crate::APP_ID)),
        desktop.as_bytes(),
        0o644,
    )?);
    for size in HICOLOR {
        let from = icons::png(root, size);
        let bytes = fs::read(&from).map_err(|e| format!("{}: {e}", from.display()))?;
        let to = prefix
            .join("share/icons/hicolor")
            .join(format!("{size}x{size}/apps/{}.png", crate::APP_ID));
        written.push(put(&to, &bytes, 0o644)?);
    }
    // M2-service: the systemd user unit goes here.
    Ok(written)
}

/// Writes `bytes` at `path` with `mode`, whole or not at all: a temporary file beside it, then
/// a rename, so a running binary is never written into.
pub fn put(path: &Path, bytes: &[u8], mode: u32) -> Result<PathBuf, String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{}: no folder", path.display()))?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{}: no name", path.display()))?;
    let temp = dir.join(format!(".{name}.xtask-install"));
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    fs::write(&temp, bytes).map_err(fail)?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(mode)).map_err(fail)?;
    fs::rename(&temp, path).map_err(fail)?;
    Ok(path.to_owned())
}

/// The `.desktop` file for the app installed in `bin`.
pub fn desktop_entry(bin: &Path) -> Result<String, String> {
    let program = bin.join("armageddon");
    let program = program
        .to_str()
        .ok_or_else(|| format!("{}: not UTF-8", program.display()))?;
    if let Some(c) = program.chars().find(|c| c.is_control()) {
        return Err(format!(
            "{program:?}: a .desktop file can't run a path holding {c:?}"
        ));
    }
    let id = crate::APP_ID;
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Armageddon\n\
         Exec={exec}\n\
         TryExec={try_exec}\n\
         Icon={id}\n\
         Categories=Development;\n\
         StartupNotify=true\n\
         StartupWMClass={id}\n",
        exec = escape_value(&exec_argument(program)),
        try_exec = escape_value(program),
    ))
}

/// The characters the Desktop Entry spec reserves in an `Exec` argument: one holding any is
/// quoted.
const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";

/// `arg` as one `Exec` argument (Desktop Entry spec, "The Exec key"): quoted when it holds a
/// reserved character, with `"`, `` ` ``, `$` and `\` escaped inside the quotes; `%` doubled,
/// since a lone one starts a field code.
fn exec_argument(arg: &str) -> String {
    let arg = arg.replace('%', "%%");
    if !arg.chars().any(|c| RESERVED.contains(c)) {
        return arg;
    }
    let mut quoted = String::from("\"");
    for c in arg.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

/// A string value as a `.desktop` file writes it: a backslash doubled (the spec's escapes, read
/// before `Exec`'s own quoting is).
fn escape_value(value: &str) -> String {
    value.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::process::Command;

    use super::*;

    /// A `.desktop` file's keys in its one group.
    fn keys(entry: &str) -> BTreeMap<String, String> {
        let mut lines = entry.lines();
        assert_eq!(lines.next(), Some("[Desktop Entry]"));
        lines
            .map(|l| {
                let (k, v) = l.split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect()
    }

    /// Stand-ins for the release binaries.
    fn stand_ins(dir: &Path) -> PathBuf {
        let bins = dir.join("release");
        fs::create_dir_all(&bins).unwrap();
        for name in BINARIES {
            fs::write(bins.join(name), format!("#!/bin/sh\n# {name}\n")).unwrap();
        }
        bins
    }

    /// Every file under `dir`, relative to it.
    fn tree(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_owned()];
        while let Some(at) = stack.pop() {
            for entry in fs::read_dir(&at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path.strip_prefix(dir).unwrap().display().to_string());
                }
            }
        }
        out.sort();
        out
    }

    /// `desktop-file-validate` on `path`, when the host has it: no errors and no hints.
    fn validate(path: &Path) {
        match Command::new("desktop-file-validate").arg(path).output() {
            Ok(out) => {
                let said = String::from_utf8_lossy(&out.stdout).into_owned()
                    + &String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success() && said.trim().is_empty(), "{said}");
            }
            Err(e) => eprintln!("desktop-file-validate isn't here ({e}): not run"),
        }
    }

    #[test]
    fn install_writes_the_binaries_the_desktop_file_and_the_icons_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let bins = stand_ins(dir.path());
        let prefix = dir.path().join("prefix");
        let written = install_into(&crate::root(), &prefix, &bins).unwrap();
        let id = crate::APP_ID;
        let mut want: Vec<String> = BINARIES.iter().map(|b| format!("bin/{b}")).collect();
        want.push(format!("share/applications/{id}.desktop"));
        for size in HICOLOR {
            want.push(format!("share/icons/hicolor/{size}x{size}/apps/{id}.png"));
        }
        want.sort();
        assert_eq!(tree(&prefix), want);
        assert_eq!(written.len(), want.len());
        for name in BINARIES {
            let mode = fs::metadata(prefix.join("bin").join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755, "{name}");
        }
        let icon = prefix.join(format!("share/icons/hicolor/32x32/apps/{id}.png"));
        assert_eq!(
            fs::read(icon).unwrap(),
            fs::read(icons::png(&crate::root(), 32)).unwrap()
        );

        let desktop = prefix.join(format!("share/applications/{id}.desktop"));
        validate(&desktop);
        let keys = keys(&fs::read_to_string(&desktop).unwrap());
        let program = prefix.join("bin/armageddon").display().to_string();
        assert_eq!(keys["Exec"], program);
        assert_eq!(keys["TryExec"], program);
        assert_eq!(keys["Icon"], id);
        assert_eq!(keys["StartupWMClass"], id);
        assert_eq!(keys["Name"], "Armageddon");
        assert_eq!(keys["Type"], "Application");

        // Again over it: the same tree, no temporary files left.
        install_into(&crate::root(), &prefix, &bins).unwrap();
        assert_eq!(tree(&prefix), want);
    }

    /// A prefix holding a space or a reserved character is quoted and escaped as the spec says,
    /// and the result validates.
    #[test]
    fn exec_quotes_a_path_the_spec_reserves() {
        assert_eq!(exec_argument("/opt/a/armageddon"), "/opt/a/armageddon");
        assert_eq!(
            exec_argument("/my apps/armageddon"),
            "\"/my apps/armageddon\""
        );
        assert_eq!(exec_argument("/a$b/armageddon"), "\"/a\\$b/armageddon\"");
        assert_eq!(exec_argument("/100%/armageddon"), "/100%%/armageddon");
        let entry = desktop_entry(Path::new("/my apps/$HOME's \\x/bin")).unwrap();
        let keys = keys(&entry);
        assert_eq!(
            keys["Exec"],
            "\"/my apps/\\\\$HOME's \\\\\\\\x/bin/armageddon\""
        );
        assert_eq!(keys["TryExec"], "/my apps/$HOME's \\\\x/bin/armageddon");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{}.desktop", crate::APP_ID));
        fs::write(&path, entry).unwrap();
        validate(&path);
    }

    #[test]
    fn a_path_a_desktop_file_cant_hold_is_refused_in_words() {
        let refused = desktop_entry(Path::new("/a\nb/bin")).unwrap_err();
        assert!(
            refused.contains("can't run a path holding '\\n'"),
            "{refused}"
        );
    }

    /// Nothing outside the prefix: not the data folder, nor the config.
    #[test]
    fn install_writes_only_under_its_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let bins = stand_ins(dir.path());
        let prefix = dir.path().join("prefix");
        for path in install_into(&crate::root(), &prefix, &bins).unwrap() {
            assert!(path.starts_with(&prefix), "{}", path.display());
        }
        assert_eq!(tree(dir.path()).len(), BINARIES.len() + tree(&prefix).len());
    }
}
