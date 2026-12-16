//! The only build scripting (plan §3.1): `cargo xtask <task>`.
//!
//! - `ci`: what CI runs on every OS. Formatting, the schemas' check, clippy with warnings as
//!   errors, the tests, and cargo-deny's checks of the dependency graph (deny.toml).
//! - `schemas`: writes `protocol/v1/schemas/` from the protocol crate's types. With `--check`,
//!   writes nothing and fails when a committed file is missing, stale or not generated.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["ci"] => ci(),
        ["schemas"] => write_schemas(&schemas_dir()),
        ["schemas", "--check"] => check_schemas(&schemas_dir()),
        [other, ..] => Err(format!("unknown task `{}`\n\n{USAGE}", other)),
        [] => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("xtask: {message}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "usage: cargo xtask <task>

tasks:
  ci                 fmt check, schemas check, clippy -D warnings, tests, cargo deny (what CI runs)
  schemas            write protocol/v1/schemas/ from crates/proto
  schemas --check    fail if protocol/v1/schemas/ isn't what `schemas` would write";

fn ci() -> Result<(), String> {
    cargo(&["fmt", "--all", "--check"])?;
    eprintln!("xtask: schemas --check");
    check_schemas(&schemas_dir())?;
    cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])?;
    cargo(&["test", "--workspace", "--locked"])?;
    if !has_cargo_deny() {
        return Err(
            "cargo-deny isn't installed: cargo install cargo-deny --version 0.22.3 --locked"
                .to_owned(),
        );
    }
    cargo(&["deny", "--locked", "check"])
}

/// `protocol/v1/schemas/` in this checkout.
fn schemas_dir() -> PathBuf {
    let xtask = Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask
        .parent()
        .unwrap_or(xtask)
        .join(armageddon_proto::schemas::DIR)
}

/// How the files in a folder differ from what should be there.
#[derive(Debug, Default, PartialEq, Eq)]
struct Drift {
    missing: Vec<String>,
    stale: Vec<String>,
    /// Files there that aren't generated.
    extra: Vec<String>,
}

impl Drift {
    fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.stale.is_empty() && self.extra.is_empty()
    }
}

fn drift(dir: &Path, outputs: &[(String, String)]) -> Result<Drift, String> {
    let mut drift = Drift::default();
    let present = files_under(dir).map_err(|e| format!("couldn't list {}: {e}", dir.display()))?;
    for (path, contents) in outputs {
        match fs::read(dir.join(path)) {
            Ok(bytes) if bytes == contents.as_bytes() => {}
            Ok(_) => drift.stale.push(path.clone()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => drift.missing.push(path.clone()),
            Err(e) => return Err(format!("couldn't read {path}: {e}")),
        }
    }
    let generated: BTreeSet<&str> = outputs.iter().map(|(path, _)| path.as_str()).collect();
    drift.extra = present
        .into_iter()
        .filter(|path| !generated.contains(path.as_str()))
        .collect();
    Ok(drift)
}

fn check_schemas(dir: &Path) -> Result<(), String> {
    let drift = drift(dir, &armageddon_proto::schemas::outputs())?;
    if drift.is_empty() {
        return Ok(());
    }
    let mut message = format!(
        "{} doesn't match the protocol crate's types; run `cargo xtask schemas`",
        dir.display()
    );
    for (what, paths) in [
        ("missing", &drift.missing),
        ("stale", &drift.stale),
        ("not generated", &drift.extra),
    ] {
        for path in paths {
            message.push_str(&format!("\n  {what}: {path}"));
        }
    }
    Err(message)
}

/// Writes every file that differs and removes those that aren't generated.
fn write_schemas(dir: &Path) -> Result<(), String> {
    let outputs = armageddon_proto::schemas::outputs();
    let drift = drift(dir, &outputs)?;
    let changed: BTreeSet<&String> = drift.missing.iter().chain(&drift.stale).collect();
    for (path, contents) in &outputs {
        if !changed.contains(path) {
            continue;
        }
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("couldn't create {}: {e}", parent.display()))?;
        }
        fs::write(&target, contents)
            .map_err(|e| format!("couldn't write {}: {e}", target.display()))?;
        eprintln!("xtask: wrote {path}");
    }
    for path in &drift.extra {
        let target = dir.join(path);
        fs::remove_file(&target)
            .map_err(|e| format!("couldn't remove {}: {e}", target.display()))?;
        eprintln!("xtask: removed {path}");
        // A folder left empty goes too; one that isn't empty stays.
        let mut parent = target.parent();
        while let Some(folder) = parent.filter(|p| *p != dir) {
            if fs::remove_dir(folder).is_err() {
                break;
            }
            parent = folder.parent();
        }
    }
    Ok(())
}

/// Every file under `dir`, as paths relative to it with `/` between folders. A folder that
/// doesn't exist has none.
fn files_under(dir: &Path) -> io::Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    let mut folders = vec![(dir.to_path_buf(), String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound && prefix.is_empty() => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = format!("{prefix}{name}");
            if entry.file_type()?.is_dir() {
                folders.push((entry.path(), format!("{path}/")));
            } else {
                found.insert(path);
            }
        }
    }
    Ok(found)
}

/// Runs `cargo` with `args` and fails unless it succeeds. Uses the `cargo` that runs xtask, so the
/// pinned toolchain is used throughout.
fn cargo(args: &[&str]) -> Result<(), String> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    eprintln!("xtask: cargo {}", args.join(" "));
    let status = Command::new(&cargo)
        .args(args)
        .status()
        .map_err(|e| format!("couldn't run {cargo}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`cargo {}` failed ({status})", args.join(" ")))
    }
}

fn has_cargo_deny() -> bool {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    Command::new(cargo)
        .args(["deny", "--version"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A folder of its own under the system's temporary folder, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = env::temp_dir().join(format!(
                "xtask-schemas-{name}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_empty_folder_misses_every_file_and_writing_fixes_it() {
        let scratch = Scratch::new("empty");
        let dir = scratch.0.join("schemas");
        let outputs = armageddon_proto::schemas::outputs();
        let before = drift(&dir, &outputs).unwrap();
        assert_eq!(before.missing.len(), outputs.len());
        assert!(check_schemas(&dir).is_err());

        write_schemas(&dir).unwrap();
        assert_eq!(drift(&dir, &outputs).unwrap(), Drift::default());
        check_schemas(&dir).unwrap();
    }

    #[test]
    fn the_check_names_stale_missing_and_extra_files() {
        let scratch = Scratch::new("drift");
        let dir = scratch.0.clone();
        write_schemas(&dir).unwrap();
        fs::write(dir.join("hello.json"), "{}\n").unwrap();
        fs::remove_file(dir.join("action-payload/test.echo.json")).unwrap();
        fs::create_dir_all(dir.join("old")).unwrap();
        fs::write(dir.join("old/gone.json"), "{}\n").unwrap();

        let message = check_schemas(&dir).unwrap_err();
        assert!(message.contains("stale: hello.json"), "{message}");
        assert!(
            message.contains("missing: action-payload/test.echo.json"),
            "{message}"
        );
        assert!(
            message.contains("not generated: old/gone.json"),
            "{message}"
        );

        write_schemas(&dir).unwrap();
        check_schemas(&dir).unwrap();
        assert!(!dir.join("old").exists(), "the emptied folder is removed");
    }

    #[test]
    fn a_changed_byte_is_stale() {
        let scratch = Scratch::new("byte");
        let dir = scratch.0.clone();
        write_schemas(&dir).unwrap();
        let readme = dir.join("README.md");
        let mut text = fs::read_to_string(&readme).unwrap();
        text.push('\n');
        fs::write(&readme, text).unwrap();
        let drift = drift(&dir, &armageddon_proto::schemas::outputs()).unwrap();
        assert_eq!(drift.stale, ["README.md"]);
    }
}
