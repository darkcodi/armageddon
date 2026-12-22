//! Claude Code runs from app-owned directories. Resolve the login profile
//! independently of the working directory and never forward bearer tokens.
use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) fn home() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| "Claude Code needs an absolute HOME directory.".into())
}

pub(crate) fn profile() -> Result<Option<PathBuf>, String> {
    let dir = env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from);
    if dir.as_ref().is_some_and(|p| !p.is_absolute()) {
        return Err("Set CLAUDE_CONFIG_DIR to an absolute path and restart Armageddon.".into());
    }
    Ok(dir)
}

pub(crate) fn config_file() -> Result<PathBuf, String> {
    let directory = match profile()? {
        Some(directory) => directory,
        None => home()?,
    };
    Ok(directory.join(".claude.json"))
}

pub(crate) fn login_error() -> &'static str {
    if matches!(profile(), Ok(Some(_))) {
        "Claude Code found no login for Armageddon’s CLAUDE_CONFIG_DIR. Check claude auth status with that profile."
    } else {
        "Claude Code found no login for the default profile. If you use CLAUDE_CONFIG_DIR, start Armageddon with the same setting."
    }
}

// A desktop launch often omits the per-user install and Homebrew from PATH.
pub(crate) fn command(program: &OsStr) -> Result<Command, String> {
    let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    paths.push(home()?.join(".local/bin"));
    paths.extend([
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
        "/usr/bin".into(),
        "/bin".into(),
    ]);
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", env::join_paths(paths).map_err(|_| "Invalid PATH.")?)
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    Ok(cmd)
}

pub(crate) fn signed_in(program: &OsStr, scratch: &Path) -> Result<Command, String> {
    let mut cmd = command(program)?;
    cmd.env("HOME", home()?).env("TMPDIR", scratch).env(
        "LANG",
        env::var_os("LANG").unwrap_or_else(|| "en_US.UTF-8".into()),
    );
    if let Some(dir) = profile()? {
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
    for key in ["USER", "LOGNAME"] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    Ok(cmd)
}
