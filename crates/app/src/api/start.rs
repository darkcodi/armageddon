//! The app delegates service operations to the armctl beside it. A development
//! socket never falls through to the host service. Only an explicitly selected
//! development program can run detached.
use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::dev;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Start,
    Install,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Waiting,
    Setup,
    Failed,
}

/// Dropping the last sender cancels the operation, including when the Store
/// goes away. The worker retains ownership of the child through reap.
pub(crate) type Service = Arc<dyn Fn(Operation, flume::Receiver<()>) -> Outcome + Send + Sync>;

pub(crate) fn host_service() -> Option<Service> {
    if cfg!(test)
        || [dev::SOCKET, dev::CACHE, dev::CONFIG, dev::DAEMON]
            .into_iter()
            .any(|k| dev::var(k).is_some())
    {
        return None;
    }
    Some(Arc::new(|operation, cancel| {
        let Ok(app) = std::env::current_exe() else {
            return Outcome::Failed;
        };
        run(
            &app.with_file_name("armctl"),
            operation,
            cancel,
            Duration::from_secs(8),
        )
    }))
}

fn run(
    program: &Path,
    operation: Operation,
    cancel: flume::Receiver<()>,
    limit: Duration,
) -> Outcome {
    if !program.is_absolute() || cancel.is_disconnected() {
        return Outcome::Failed;
    }
    let mut command = Command::new(program);
    command.arg("service");
    match operation {
        Operation::Start => command.arg("start"),
        Operation::Install => command.args(["install", "--if-missing"]),
    };
    let Ok(mut child) = command
        .arg("--from-app")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Outcome::Failed;
    };
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return match status.code() {
                    Some(0) => Outcome::Waiting,
                    Some(3) if operation == Operation::Start => Outcome::Setup,
                    _ => Outcome::Failed,
                };
            }
            Err(_) => break,
            Ok(None) => {}
        }
        if Instant::now() >= until
            || cancel.recv_timeout(Duration::from_millis(20))
                != Err(flume::RecvTimeoutError::Timeout)
        {
            break;
        }
    }
    // Closing stdin lets armctl stop and reap its manager. Bound even an
    // unresponsive or older helper that doesn't implement cancellation.
    drop(child.stdin.take());
    let grace = Instant::now() + Duration::from_millis(250);
    while Instant::now() < grace {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return Outcome::Failed;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    Outcome::Failed
}

pub(super) fn start_development_daemon() -> io::Result<u32> {
    let program = dev::var(dev::DAEMON)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("no development daemon configured"))?;
    spawn_detached(&program, &[])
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

#[cfg(test)]
mod service_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn helper(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("armctl with spaces");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[test]
    fn service_commands_are_fixed_and_setup_is_only_an_offer() {
        assert!(host_service().is_none());
        let dir = tempfile::tempdir().unwrap();
        let path = helper(
            dir.path(),
            r#"case "$*" in
            'service start --from-app') exit 3 ;;
            'service install --if-missing --from-app') exit 0 ;;
            *) exit 1 ;;
        esac"#,
        );
        let (stop, cancel) = flume::bounded(1);
        let invoke = |operation| run(&path, operation, cancel.clone(), Duration::from_secs(2));
        assert_eq!(invoke(Operation::Start), Outcome::Setup);
        assert_eq!(invoke(Operation::Install), Outcome::Waiting);
        drop(stop);
        assert_eq!(invoke(Operation::Install), Outcome::Failed);
    }

    #[test]
    fn service_a_stuck_helper_is_ended_and_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("pid");
        let path = helper(dir.path(), r#"echo $$ > "${0%/*}/pid"; exec /bin/sleep 30"#);
        let (_stop, cancel) = flume::bounded(1);
        let since = Instant::now();
        assert_eq!(
            run(&path, Operation::Start, cancel, Duration::from_secs(1)),
            Outcome::Failed
        );
        assert!(since.elapsed() < Duration::from_secs(4));
        let pid = std::fs::read_to_string(pid).unwrap();
        #[cfg(target_os = "linux")]
        assert!(!Path::new("/proc").join(pid.trim()).exists());
        #[cfg(not(target_os = "linux"))]
        assert!(!pid.trim().is_empty());
    }
}
