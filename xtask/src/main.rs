mod bundle;
mod install;

use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const APP_ID: &str = include_str!("../../assets/app-id").trim_ascii();
const USAGE: &str = "cargo xtask install [--prefix DIR]   Linux, defaults to ~/.local
cargo xtask bundle [--release]      macOS, defaults to a debug build";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--help" || arg == "-h" => println!("{USAGE}"),
        [task, rest @ ..] if task == "install" => {
            let prefix = match rest {
                [] => PathBuf::from(
                    env::var_os("HOME")
                        .filter(|p| !p.is_empty())
                        .ok_or("Set HOME or supply --prefix DIR")?,
                )
                .join(".local"),
                [flag, dir] if flag == "--prefix" && !dir.is_empty() => PathBuf::from(dir),
                _ => return Err(USAGE.into()),
            };
            if !cfg!(target_os = "linux") {
                return Err("install requires Linux. On macOS use cargo xtask bundle.".into());
            }
            let prefix = std::path::absolute(prefix)?;
            install::install(&build(true)?, &prefix)?;
            println!("Installed Armageddon under {}", prefix.display());
        }
        [task, rest @ ..] if task == "bundle" => {
            let release = match rest {
                [] => false,
                [flag] if flag == "--release" => true,
                _ => return Err(USAGE.into()),
            };
            if !cfg!(target_os = "macos") {
                return Err("bundle requires macOS. On Linux use cargo xtask install.".into());
            }
            let app = bundle::bundle(&build(release)?)?;
            println!("Built {}", app.display());
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

// Let Cargo locate the executable, including custom target directories.
fn build(release: bool) -> Result<PathBuf> {
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.args([
        "build",
        "--locked",
        "--package",
        "armageddon",
        "--bin",
        "armageddon",
        "--message-format=json-render-diagnostics",
    ]);
    if release {
        cargo.arg("--release");
    }
    let output = cargo.stderr(Stdio::inherit()).output()?;
    if !output.status.success() {
        return Err(format!("cargo build failed ({})", output.status).into());
    }
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let message: serde_json::Value = serde_json::from_str(line)?;
        if message["reason"] == "compiler-artifact"
            && message["target"]["name"] == "armageddon"
            && let Some(path) = message["executable"].as_str()
        {
            return Ok(PathBuf::from(path));
        }
    }
    Err("Cargo did not report the Armageddon executable".into())
}

fn assets() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets")
}

// Replace each file by rename, including when the installed app is running.
fn put(path: &Path, mut data: impl io::Read, mode: u32) -> Result<()> {
    let dir = path.parent().ok_or("Missing destination directory")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    io::copy(&mut data, tmp.as_file_mut())?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    tmp.persist(path)?;
    Ok(())
}
