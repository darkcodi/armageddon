//! A single reviewed command, without access to the working tree, user
//! environment, inherited network, or system configuration. No host fallback.
use super::*;
const UNAVAILABLE: &str =
    "Bash requires Linux with bubblewrap, prlimit and unprivileged user namespaces.";
pub(super) fn validate(script: &str) -> Result<(), String> {
    if !cfg!(target_os = "linux") || !std::path::Path::new("/usr/bin/bwrap").is_file() {
        return Err(UNAVAILABLE.into());
    }
    if script.len() > 4096
        || script.trim().is_empty()
        || !script.bytes().all(|b| matches!(b, b' '..=b'~' | b'\n'))
    {
        return Err("The proposed command must be printable ASCII with at most 4096 bytes".into());
    }
    Ok(())
}
pub(super) fn run(w: &Workspace, script: &str, cancel: &AtomicBool) -> Result<String, String> {
    validate(script)?;
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    if !w.files.is_empty() {
        let (files, _) = code::prepare(w, cancel)?;
        for (path, body) in files {
            let file = dir.path().join(path);
            std::fs::create_dir_all(file.parent().ok_or("Missing parent for selected file")?)
                .map_err(|e| e.to_string())?;
            std::fs::write(file, body).map_err(|e| e.to_string())?;
        }
    }
    let mut cmd = std::process::Command::new("/usr/bin/prlimit");
    cmd.env_clear()
        .current_dir(dir.path())
        .args([
            "--cpu=12",
            "--as=1073741824",
            "--fsize=16777216",
            "--nofile=128",
            "--core=0",
            "--",
        ])
        .arg("/usr/bin/bwrap")
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--die-with-parent",
            "--new-session",
        ])
        .args(["--cap-drop", "ALL", "--clearenv"])
        .args(["--setenv", "PATH", "/usr/bin", "--setenv", "HOME", "/tmp"])
        .args(["--ro-bind", "/usr/bin", "/usr/bin"])
        .args(["--ro-bind", "/usr/lib", "/usr/lib"])
        .args(["--ro-bind-try", "/usr/lib64", "/usr/lib64"])
        .args(["--symlink", "usr/bin", "/bin"])
        .args(["--symlink", "usr/lib", "/lib"])
        .args(["--symlink", "usr/lib64", "/lib64"])
        .args(["--dev", "/dev", "--proc", "/proc"])
        .args(["--size", "16777216", "--tmpfs", "/tmp"])
        .arg("--ro-bind")
        .arg(dir.path())
        .args(["/work", "--chdir", "/work", "--"])
        .args(["/usr/bin/prlimit", "--nproc=64", "--"])
        .args(["/usr/bin/bash", "--noprofile", "--norc", "-c"])
        .arg(
            r#"exec 2>&1
/usr/bin/bash --noprofile --norc -c "$1"
printf '\nExit code %d\n' "$?""#,
        )
        .args(["reviewed-command", script]);
    let mut output = Vec::new();
    crate::runtime::pump(
        &mut cmd,
        &[],
        cancel,
        Duration::from_secs(20),
        16 * 1024,
        |chunk| {
            output.extend_from_slice(chunk);
            Ok(())
        },
    )
    .map_err(|_| {
        format!("Command failed to run, was stopped or exceeded its limits. {UNAVAILABLE}")
    })?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_never_accepts_hidden_controls() {
        assert!(validate("echo a\rmalicious").is_err());
        assert!(validate("echo \u{202e}txt").is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Linux user namespaces and bubblewrap"]
    fn isolated_command_has_no_host_home_or_git_checkout() {
        let result=run(&Workspace::default(),"pwd; test ! -d /home && test ! -d .git && test -z \"$SSH_AUTH_SOCK\" && printf 'isolated'",&AtomicBool::new(false)).unwrap();
        assert_eq!(result, "/work\nisolated\nExit code 0\n");
    }
}
