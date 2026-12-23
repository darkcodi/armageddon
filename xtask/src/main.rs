mod bundle;
mod install;

use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const APP_ID: &str = include_str!("../../assets/app-id").trim_ascii();
const SIGN_ENV: &str = "ARMAGEDDON_CODESIGN_IDENTITY";
const USAGE: &str =
    "cargo xtask install [--prefix DIR]                     Linux, defaults to ~/.local
cargo xtask bundle [--release] [--sign IDENTITY]       macOS, defaults to a debug build
cargo xtask run [--release] [--sign IDENTITY] [-- ...] macOS, build, sign, and run";

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct MacOptions {
    release: bool,
    sign: Option<String>,
    passthrough: Vec<OsString>,
}

fn parse_mac_options(args: &[OsString], allow_passthrough: bool) -> Result<MacOptions> {
    let mut release = false;
    let mut sign = None;
    let mut passthrough = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if allow_passthrough && arg == "--" {
            passthrough.extend_from_slice(&args[i + 1..]);
            break;
        } else if arg == "--release" && !release {
            release = true;
            i += 1;
        } else if arg == "--sign" && sign.is_none() {
            let value = args
                .get(i + 1)
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .ok_or(USAGE)?;
            sign = Some(value.to_owned());
            i += 2;
        } else {
            return Err(USAGE.into());
        }
    }
    Ok(MacOptions {
        release,
        sign,
        passthrough,
    })
}

fn resolve_signing_identity(flag: Option<String>, env_val: Option<OsString>) -> String {
    if let Some(id) = flag.filter(|s| !s.is_empty()) {
        return id;
    }
    if let Some(id) = env_val
        .and_then(|s| s.into_string().ok())
        .filter(|s| !s.is_empty())
    {
        return id;
    }
    "-".into()
}

fn run() -> Result<ExitCode> {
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
            let opts = parse_mac_options(rest, false)?;
            if !cfg!(target_os = "macos") {
                return Err("bundle requires macOS. On Linux use cargo xtask install.".into());
            }
            let identity = resolve_signing_identity(opts.sign, env::var_os(SIGN_ENV));
            let app = bundle::bundle(&build(opts.release)?, &identity)?;
            if identity == "-" {
                println!("Built {}", app.display());
            } else {
                println!("Built {} (signed with {identity})", app.display());
            }
        }
        [task, rest @ ..] if task == "run" => {
            let opts = parse_mac_options(rest, true)?;
            if !cfg!(target_os = "macos") {
                return Err("run requires macOS. On Linux use cargo run.".into());
            }
            let identity = resolve_signing_identity(opts.sign, env::var_os(SIGN_ENV));
            let binary = build(opts.release)?;
            bundle::sign_binary(&binary, &identity)?;
            let status = Command::new(&binary).args(&opts.passthrough).status()?;
            return Ok(status
                .code()
                .and_then(|c| u8::try_from(c).ok())
                .map_or(ExitCode::FAILURE, ExitCode::from));
        }
        _ => return Err(USAGE.into()),
    }
    Ok(ExitCode::SUCCESS)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_bundle_and_run_options() {
        assert_eq!(
            parse_mac_options(&os(&[]), false).unwrap(),
            MacOptions {
                release: false,
                sign: None,
                passthrough: vec![],
            }
        );
        assert_eq!(
            parse_mac_options(&os(&["--release", "--sign", "Armageddon Dev"]), false).unwrap(),
            MacOptions {
                release: true,
                sign: Some("Armageddon Dev".into()),
                passthrough: vec![],
            }
        );
        assert_eq!(
            parse_mac_options(&os(&["--sign", "Armageddon Dev", "--", "--demo"]), true).unwrap(),
            MacOptions {
                release: false,
                sign: Some("Armageddon Dev".into()),
                passthrough: os(&["--demo"]),
            }
        );
        assert!(parse_mac_options(&os(&["--", "--demo"]), false).is_err());
        assert!(parse_mac_options(&os(&["--sign"]), false).is_err());
        assert!(parse_mac_options(&os(&["--sign", ""]), false).is_err());
    }

    #[test]
    fn signing_identity_prefers_flag_then_env_then_adhoc() {
        assert_eq!(
            resolve_signing_identity(Some("Flag Cert".into()), Some(OsString::from("Env Cert")),),
            "Flag Cert"
        );
        assert_eq!(
            resolve_signing_identity(None, Some(OsString::from("Env Cert"))),
            "Env Cert"
        );
        assert_eq!(
            resolve_signing_identity(None, Some(OsString::from(""))),
            "-"
        );
        assert_eq!(resolve_signing_identity(None, None), "-");
    }
}
