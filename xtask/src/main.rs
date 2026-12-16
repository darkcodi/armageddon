//! The only build scripting (plan §3.1): `cargo xtask <task>`.
//!
//! - `ci`: what CI runs on every OS. Formatting, the schemas' check, clippy with warnings as
//!   errors, the tests, and cargo-deny's checks of the dependency graph (deny.toml). On a host
//!   that isn't macOS, also clippy for macOS (aarch64-apple-darwin) over every crate but the
//!   app, in `<target>/mac`, with zig compiling SQLite's C: xtask itself is the C compiler
//!   and archiver there (see [`tool`]). The app is left out: GPUI's macOS build script runs
//!   only on a Mac.
//! - `mac-check`: only that macOS step.
//! - `schemas`: writes `protocol/v1/schemas/` from the protocol crate's types. With `--check`,
//!   writes nothing and fails when a committed file is missing, stale or not generated.
//! - `icons`: writes the app icon's PNGs from `docs/design/icon/` ([`icons`]); with `--check`,
//!   fails when they aren't what it would write.
//! - `install` (Linux) and `bundle` (macOS): the app put where a desktop finds it ([`install`],
//!   [`bundle`]).

mod bundle;
mod icons;
mod install;
mod plist;

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// The app's id, from the one file the app reads it from too: the Wayland app_id and X11
/// WM_CLASS, the `.desktop` file's name and its Icon, the icons' names, the bundle id.
pub const APP_ID: &str = include_str!("../../crates/app/assets/app-id").trim_ascii();

/// Set by the macOS step: xtask, started under the name of a [`Tool`], acts as that tool.
const TOOL_ENV: &str = "ARMAGEDDON_XTASK_ZIG";
/// The target the macOS step checks.
const MAC: &str = "aarch64-apple-darwin";
/// The workspace's app, which can't be checked for macOS off a Mac.
const APP: &str = "armageddon";
/// Turns the macOS step off where macOS is checked on a Mac (GitHub's Linux job): `off`.
const MAC_CHECK_ENV: &str = "ARMAGEDDON_MAC_CHECK";

/// Whether the macOS step runs, by [`MAC_CHECK_ENV`]: unset, it does; `off`, it doesn't; any
/// other value is an error, never a silent skip.
fn mac_check_on(v: Option<OsString>) -> Result<bool, String> {
    match v {
        None => Ok(true),
        Some(v) if v == "off" => Ok(false),
        Some(v) => Err(format!(
            "{MAC_CHECK_ENV} is {v:?}: the only value it takes is off"
        )),
    }
}

fn main() -> ExitCode {
    if env::var_os(TOOL_ENV).is_some() {
        return tool();
    }
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["ci"] => ci(),
        ["mac-check"] => mac_check(),
        ["schemas"] => write_schemas(&schemas_dir()),
        ["schemas", "--check"] => check_schemas(&schemas_dir()),
        ["icons"] => icons::write(&root()),
        ["icons", "--check"] => icons::check(&root()),
        ["install", rest @ ..] => install::install(&root(), rest),
        ["bundle", rest @ ..] => bundle::bundle(&root(), rest),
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
  ci                 fmt check, schemas check, clippy -D warnings, tests, cargo deny, and off
                     macOS, clippy for aarch64-apple-darwin (every crate but the app)
  mac-check          only that macOS clippy step
  schemas            write protocol/v1/schemas/ from crates/proto
  schemas --check    fail if protocol/v1/schemas/ isn't what `schemas` would write
  icons              write crates/app/assets/icon/ from docs/design/icon/
  icons --check      fail if those PNGs aren't what `icons` would write
  install [--prefix DIR]
                     Linux: build release; put the binaries, the .desktop file and the icons
                     under DIR (default ~/.local)
  bundle [--release] macOS: build; make target/<profile>/Armageddon.app";

fn ci() -> Result<(), String> {
    cargo(&["fmt", "--all", "--check"])?;
    eprintln!("xtask: schemas --check");
    check_schemas(&schemas_dir())?;
    eprintln!("xtask: icons --check");
    icons::check(&root())?;
    cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])?;
    mac_check()?;
    cargo(&["test", "--workspace", "--locked"])?;
    if !has_cargo_deny() {
        return Err(
            "cargo-deny isn't installed: cargo install cargo-deny --version 0.22.3 --locked"
                .to_owned(),
        );
    }
    cargo(&["deny", "--locked", "check"])
}

/// What xtask stands in for in the macOS step, chosen by the name it was started under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    /// The C compiler: `zig cc` for macOS.
    Cc,
    /// The archiver: `zig ar`.
    Ar,
}

impl Tool {
    const ALL: [Tool; 2] = [Tool::Cc, Tool::Ar];

    fn name(self) -> &'static str {
        match self {
            Tool::Cc => "zig-cc",
            Tool::Ar => "zig-ar",
        }
    }

    fn from_argv0(argv0: &Path) -> Option<Tool> {
        let name = argv0.file_name()?.to_str()?;
        Tool::ALL.into_iter().find(|t| t.name() == name)
    }
}

/// The C compiler's arguments for zig: cc passes `--target=arm64-apple-macosx`, which zig
/// doesn't know, and zig is given its own `-target`. Everything else passes, in order.
fn cc_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter()
        .filter(|a| !a.as_encoded_bytes().starts_with(b"--target="))
        .collect()
}

/// xtask as the macOS step's C compiler or archiver: runs zig, and exits as it did.
fn tool() -> ExitCode {
    let mut args = env::args_os();
    let argv0 = PathBuf::from(args.next().unwrap_or_default());
    let Some(tool) = Tool::from_argv0(&argv0) else {
        eprintln!(
            "xtask: {TOOL_ENV} is set, but xtask was started as {}, which names no tool (zig-cc \
             or zig-ar)",
            argv0.display()
        );
        return ExitCode::FAILURE;
    };
    let mut zig = Command::new("zig");
    match tool {
        Tool::Cc => {
            zig.args(["cc", "-target", "aarch64-macos"])
                .args(cc_args(args));
        }
        Tool::Ar => {
            zig.arg("ar").args(args);
        }
    }
    match zig.status() {
        Ok(s) => s
            .code()
            .and_then(|c| u8::try_from(c).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from),
        Err(e) => {
            eprintln!("xtask: couldn't run zig for {}: {e}", tool.name());
            ExitCode::FAILURE
        }
    }
}

/// The workspace's root.
fn root() -> PathBuf {
    let xtask = Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask.parent().unwrap_or(xtask).to_owned()
}

/// Where cargo puts what it builds.
fn target_dir(root: &Path) -> PathBuf {
    env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"))
}

/// Clippy for macOS over every crate but the app, in a target folder of its own.
fn mac_check() -> Result<(), String> {
    if !mac_check_on(env::var_os(MAC_CHECK_ENV))? {
        eprintln!("xtask: {MAC_CHECK_ENV}=off: macOS is checked on a Mac; no cross-check here");
        return Ok(());
    }
    if cfg!(target_os = "macos") {
        eprintln!("xtask: macOS is this host; no cross-check");
        return Ok(());
    }
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let libdir = Command::new(&rustc)
        .args(["--print", "target-libdir", "--target", MAC])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    if !libdir.is_some_and(|d| d.is_dir()) {
        return Err(format!(
            "the {MAC} target isn't installed: rustup target add {MAC}"
        ));
    }
    let zig = Command::new("zig").arg("version").output();
    if !zig.is_ok_and(|o| o.status.success()) {
        return Err(
            "zig isn't on PATH: install it from your system's packages (it compiles SQLite's C \
             for macOS)"
                .to_owned(),
        );
    }
    let target = target_dir(&root()).join("mac");
    let tools = target.join("tools");
    let exe = env::current_exe().map_err(|e| format!("xtask's own path: {e}"))?;
    fs::create_dir_all(&tools).map_err(|e| format!("{}: {e}", tools.display()))?;
    for t in Tool::ALL {
        // Made under a name of its own, then renamed over the old link in one step: another
        // `cargo xtask ci` on this target folder may be running its cc through it.
        let link = tools.join(t.name());
        let fresh = tools.join(format!(".{}.{}", t.name(), std::process::id()));
        let _ = fs::remove_file(&fresh);
        std::os::unix::fs::symlink(&exe, &fresh)
            .and_then(|()| fs::rename(&fresh, &link))
            .map_err(|e| format!("{}: {e}", link.display()))?;
    }
    eprintln!(
        "xtask: the app ({APP}) is left out of the macOS check: GPUI's macOS build script runs \
         only on a Mac"
    );
    let cc_env = format!("CC_{}", MAC.replace('-', "_"));
    let ar_env = format!("AR_{}", MAC.replace('-', "_"));
    let args = [
        "clippy",
        "--workspace",
        "--exclude",
        APP,
        "--target",
        MAC,
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ];
    let envs: Vec<(String, OsString)> = vec![
        ("CARGO_TARGET_DIR".into(), target.into_os_string()),
        (cc_env, tools.join(Tool::Cc.name()).into_os_string()),
        (ar_env, tools.join(Tool::Ar.name()).into_os_string()),
        (TOOL_ENV.into(), "1".into()),
    ];
    cargo_with(&args, &envs)
}

/// `protocol/v1/schemas/` in this checkout.
fn schemas_dir() -> PathBuf {
    root().join(armageddon_proto::schemas::DIR)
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
    cargo_with(args, &[])
}

/// [`cargo`], with more in its environment.
fn cargo_with(args: &[&str], envs: &[(String, OsString)]) -> Result<(), String> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    eprintln!("xtask: cargo {}", args.join(" "));
    let status = Command::new(&cargo)
        .args(args)
        .envs(envs.iter().map(|(k, v)| (k, v)))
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

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_compilers_arguments_lose_only_ccs_target() {
        let given = os(&[
            "-O2",
            "--target=arm64-apple-macosx",
            "-ffunction-sections",
            "-target-feature",
            "-I",
            "/src/sqlite3",
            "-DSQLITE_CORE",
            "--target=arm64-apple-macosx11.0",
            "-o",
            "/out/sqlite3.o",
            "-c",
            "sqlite3/sqlite3.c",
        ]);
        let want = os(&[
            "-O2",
            "-ffunction-sections",
            "-target-feature",
            "-I",
            "/src/sqlite3",
            "-DSQLITE_CORE",
            "-o",
            "/out/sqlite3.o",
            "-c",
            "sqlite3/sqlite3.c",
        ]);
        assert_eq!(cc_args(given), want);
        assert!(cc_args(Vec::new()).is_empty());
    }

    #[test]
    fn the_macos_step_is_off_only_when_asked_by_name() {
        assert_eq!(mac_check_on(None), Ok(true));
        assert_eq!(mac_check_on(Some("off".into())), Ok(false));
        for v in ["", "OFF", "on", "0", "false", "off "] {
            let e = mac_check_on(Some(v.into())).unwrap_err();
            assert!(e.contains("the only value it takes is off"), "{v:?}: {e}");
            assert!(e.starts_with(MAC_CHECK_ENV), "{e}");
        }
    }

    #[test]
    fn the_tool_is_the_name_it_was_started_under() {
        assert_eq!(
            Tool::from_argv0(Path::new("/t/mac/tools/zig-cc")),
            Some(Tool::Cc)
        );
        assert_eq!(Tool::from_argv0(Path::new("zig-ar")), Some(Tool::Ar));
        for other in ["/t/debug/xtask", "zig-cc2", "zig", "", "/"] {
            assert_eq!(Tool::from_argv0(Path::new(other)), None, "{other}");
        }
    }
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
