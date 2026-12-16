//! The offline pill's Start: starts the daemon.
//!
//! Until M2-service installs a service, Start runs `armageddond` from beside the app's own
//! binary, detached: its own process group, no terminal, nothing inherited on stdin, stdout or
//! stderr. It outlives the app. The app reaps it if it ends first, so no zombie is left.
//!
//! TODO(M2-service): once the service is installed, Start asks the service manager, and runs the
//! binary only when no service is installed:
//! - Linux: `systemctl --user start <unit>`, when `~/.config/systemd/user/<unit>` exists;
//! - macOS: `launchctl kickstart gui/<uid>/<label>`, when `~/Library/LaunchAgents/<label>.plist`
//!   exists.
//!
//! The unit's name and the agent's label join `armageddon_proto::local_api::paths` then, so the
//! daemon's installer and the app read the same names.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The daemon's binary.
pub const DAEMON: &str = "armageddond";

/// Starts the daemon for this run: [`super::dev::DAEMON`] in a debug build that sets it, else
/// `armageddond` beside the app. A debug build pointed at a socket of its own
/// ([`super::dev::SOCKET`]) starts nothing else, so as not to start the person's daemon.
pub fn start_daemon() -> io::Result<u32> {
    let program = match super::dev::var(super::dev::DAEMON) {
        Some(program) => PathBuf::from(program),
        None if super::dev::var(super::dev::SOCKET).is_some() => {
            return Err(io::Error::other(format!(
                "{} is set and {} isn't: not starting the real daemon",
                super::dev::SOCKET,
                super::dev::DAEMON
            )));
        }
        None => beside_app()?,
    };
    spawn_detached(&program, &[])
}

/// `armageddond` in the app's own folder.
pub fn beside_app() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let folder = exe
        .parent()
        .ok_or_else(|| io::Error::other("the app's binary has no folder"))?;
    Ok(folder.join(DAEMON))
}

/// Runs `program` with `args`, detached, and returns its pid. A thread waits on it, so it is
/// reaped when it ends while the app runs; it isn't killed when the app ends.
pub fn spawn_detached(program: &Path, args: &[OsString]) -> io::Result<u32> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let pid = child.id();
    std::thread::Builder::new()
        .name("daemon-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// The process's state letter from `/proc`, or `None` once it is gone.
    #[cfg(target_os = "linux")]
    fn state(pid: u32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // `pid (comm) S …`: the state follows the last `)`.
        stat.rsplit_once(')')?.1.trim_start().chars().next()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_daemon_that_ends_is_reaped_not_left_a_zombie() {
        let pid = spawn_detached(Path::new("/bin/sh"), &["-c".into(), "exit 0".into()]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match state(pid) {
                None => break,
                Some('Z') if Instant::now() > deadline => panic!("{pid} is a zombie"),
                _ if Instant::now() > deadline => panic!("{pid} didn't end"),
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    #[test]
    fn it_runs_in_a_process_group_of_its_own() {
        let pid = spawn_detached(Path::new("/bin/sleep"), &["5".into()]).unwrap();
        let group = Command::new("ps")
            .args(["-o", "pgid=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let group = String::from_utf8_lossy(&group.stdout).trim().to_owned();
        // Ours, started by this test: ended by its pid.
        let _ = Command::new("kill").arg(pid.to_string()).status();
        assert_eq!(
            group,
            pid.to_string(),
            "its own group, so the terminal's ^C misses it"
        );
    }

    /// Set in the "app" the next test runs: this test binary again, running only this test.
    const AS_APP: &str = "ARMAGEDDON_TEST_START_AS_APP";

    #[test]
    fn as_the_app_start_a_daemon_and_end() {
        if std::env::var_os(AS_APP).is_none() {
            return;
        }
        let pid = spawn_detached(Path::new("/bin/sleep"), &["30".into()]).unwrap();
        println!("daemon {pid}");
    }

    #[test]
    fn the_daemon_outlives_the_app_that_started_it() {
        let app = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "api::start::tests::as_the_app_start_a_daemon_and_end",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(AS_APP, "1")
            .output()
            .unwrap();
        assert!(app.status.success(), "{app:?}");
        let out = String::from_utf8_lossy(&app.stdout);
        let pid: u32 = out
            .lines()
            .find_map(|l| l.split_once("daemon ").map(|(_, pid)| pid))
            .and_then(|p| p.split_whitespace().next()?.parse().ok())
            .unwrap_or_else(|| panic!("no pid in {out}"));
        // The app has ended; its daemon runs on.
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap();
        // Ours, started by this test's app: ended by its pid.
        let _ = Command::new("kill").arg(pid.to_string()).status();
        assert!(alive.success(), "the daemon {pid} ended with the app");
    }

    #[test]
    fn a_program_that_isnt_there_is_an_error() {
        assert!(spawn_detached(Path::new("/nonexistent/armageddond"), &[]).is_err());
    }
}
