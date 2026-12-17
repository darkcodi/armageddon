//! The app's two operations. Start cannot write or enable anything. A confirmed
//! install can also finish a partial install, but can never replace a file.
//! A successful connection, even to a daemon speaking an older API, wins.
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use super::{NOT_LOADED, Os, Place, Service, daemon_path, paths, plist, unit};

#[derive(Debug)]
enum Problem {
    Setup,
    Unknown,
    Answering,
}

impl From<io::Error> for Problem {
    fn from(_: io::Error) -> Self {
        Self::Unknown
    }
}

type Result<T> = std::result::Result<T, Problem>;

pub(super) fn run(place: &Place, socket: Option<PathBuf>, install: bool) -> ExitCode {
    match launch(place, socket, install) {
        Ok(()) | Err(Problem::Answering) => ExitCode::SUCCESS,
        // Private result to show the setup offer. No diagnostic text crosses into the UI.
        Err(Problem::Setup) if place.from_app => ExitCode::from(3),
        Err(Problem::Setup) => {
            eprintln!("No enabled service. Use armctl service install --if-missing to set it up.");
            ExitCode::FAILURE
        }
        Err(Problem::Unknown) => {
            eprintln!("Couldn't safely start this service. Check armctl service status.");
            ExitCode::FAILURE
        }
    }
}

struct Guard {
    service: Service,
    socket: PathBuf,
    from_app: bool,
    deadline: Instant,
}

fn launch(place: &Place, socket: Option<PathBuf>, install: bool) -> Result<()> {
    let mut service = Service::new(place).map_err(|_| Problem::Unknown)?;
    if place.manager.is_none() {
        service.manager = match service.os {
            Os::Linux => "/usr/bin/systemctl",
            Os::MacOs => "/bin/launchctl",
        }
        .into();
    }
    let guard = Guard {
        socket: match socket {
            Some(path)
                if place.manager.is_some()
                    && place.service_dir.is_some()
                    && place.daemon.is_some() =>
            {
                path
            }
            Some(_) => return Err(Problem::Unknown),
            None => {
                paths::socket(service.os, |n| std::env::var_os(n)).map_err(|_| Problem::Unknown)?
            }
        },
        service,
        from_app: place.from_app,
        deadline: Instant::now() + Duration::from_secs(7),
    };
    guard.offline()?;
    let daemon = daemon_path(place.daemon.clone()).map_err(|_| Problem::Unknown)?;
    if daemon.metadata()?.permissions().mode() & 0o111 == 0 {
        return Err(Problem::Unknown);
    }
    let svc = &guard.service;
    let expected = match svc.os {
        Os::Linux => unit(&daemon).map_err(|_| Problem::Unknown)?,
        Os::MacOs => plist(&daemon, &svc.agent_log().map_err(|_| Problem::Unknown)?),
    };
    let missing = !matches_file(&svc.file, &expected)?;
    if missing && !install {
        return Err(Problem::Setup);
    }
    let state = guard.state(&daemon)?;
    if missing && state != State::Absent {
        return Err(Problem::Unknown);
    }
    if !install && matches!(state, State::Absent | State::Disabled) {
        return Err(Problem::Setup);
    }
    if missing {
        guard.offline()?;
        publish(&svc.file, &expected)?;
    }
    let name = svc.name();
    let check = || {
        guard.offline()?;
        if !matches_file(&svc.file, &expected)? {
            return Err(Problem::Unknown);
        }
        Ok(())
    };
    match svc.os {
        Os::Linux => {
            let mut state = state;
            if state == State::Absent {
                check()?;
                guard.call(&["--user", "daemon-reload"])?;
                state = guard.state(&daemon)?;
            }
            if state == State::Disabled && install {
                check()?;
                guard.call(&["--user", "enable", name])?;
                state = guard.state(&daemon)?;
            }
            match state {
                State::Running => return Ok(()),
                State::Stopped => {
                    check()?;
                    guard.call(&["--user", "start", name])?;
                }
                _ => return Err(Problem::Unknown),
            }
        }
        Os::MacOs => match state {
            State::Running => return Ok(()),
            State::Absent if install => {
                let log = svc.agent_log().map_err(|_| Problem::Unknown)?;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(log.parent().ok_or(Problem::Unknown)?)?;
                check()?;
                // RunAtLoad starts it. Never kick a second time after bootstrap.
                guard.call(&["bootstrap", &svc.domain(), utf8(&svc.file)?])?;
            }
            State::Stopped => {
                check()?;
                guard.call(&["kickstart", &svc.target()])?;
            }
            _ => return Err(Problem::Unknown),
        },
    }
    Ok(())
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str().ok_or(Problem::Unknown)
}

fn matches_file(file: &Path, expected: &str) -> Result<bool> {
    let input = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    if !input.metadata()?.is_file() {
        return Err(Problem::Unknown);
    }
    let mut contents = Vec::new();
    input
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut contents)?;
    if contents != expected.as_bytes() {
        return Err(Problem::Unknown);
    }
    Ok(true)
}

/// A file appearing even after the check wins. A cancelled write never
/// exposes a partial unit to the manager.
fn publish(file: &Path, text: &str) -> Result<()> {
    let dir = file.parent().ok_or(Problem::Unknown)?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".armctl-{}", std::process::id()));
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)?;
    let written = output
        .write_all(text.as_bytes())
        .and_then(|()| fs::hard_link(&tmp, file));
    let _ = fs::remove_file(tmp);
    written?;
    Ok(())
}

#[derive(PartialEq)]
enum State {
    Absent,
    Disabled,
    Running,
    Stopped,
}

impl Guard {
    fn offline(&self) -> Result<()> {
        self.check()?;
        match UnixStream::connect(&self.socket) {
            Ok(_) => Err(Problem::Answering),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                Ok(())
            }
            Err(_) => Err(Problem::Unknown),
        }
    }

    fn state(&self, daemon: &Path) -> Result<State> {
        let svc = &self.service;
        let file = utf8(&svc.file)?;
        match svc.os {
            Os::Linux => {
                let text = self.call(&[
                    "--user", "show", svc.name(),
                    "--property=LoadState,UnitFileState,ActiveState,FragmentPath,DropInPaths,NeedDaemonReload",
                    "--all",
                ])?;
                let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key));
                if get("LoadState=") == Some("not-found")
                    && get("ActiveState=") == Some("inactive")
                    && get("FragmentPath=") == Some("")
                    && get("DropInPaths=") == Some("")
                {
                    return Ok(State::Absent);
                }
                if get("LoadState=") != Some("loaded")
                    || get("FragmentPath=") != Some(file)
                    || get("DropInPaths=") != Some("")
                    || get("NeedDaemonReload=") != Some("no")
                {
                    return Err(Problem::Unknown);
                }
                match get("UnitFileState=") {
                    Some("enabled") => {}
                    Some("disabled") => return Ok(State::Disabled),
                    _ => return Err(Problem::Unknown),
                }
                match get("ActiveState=") {
                    Some("inactive" | "failed") => Ok(State::Stopped),
                    Some("active" | "activating" | "reloading") => Ok(State::Running),
                    _ => Err(Problem::Unknown),
                }
            }
            Os::MacOs => {
                let disabled = self.call(&["print-disabled", &svc.domain()])?;
                if !disabled.contains("disabled services = {")
                    || disabled.lines().any(|l| {
                        l.contains(svc.name())
                            && !matches!(
                                l.split_once("=>").map(|(_, v)| v.trim()),
                                Some("enabled" | "false")
                            )
                    })
                {
                    return Err(Problem::Unknown);
                }
                let Some(text) = self.manager(&["print", &svc.target()], NOT_LOADED)? else {
                    return Ok(State::Absent);
                };
                let get = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key));
                if get("path = ") != Some(file) || get("program = ") != Some(utf8(daemon)?) {
                    return Err(Problem::Unknown);
                }
                match get("state = ") {
                    Some("running" | "starting") => Ok(State::Running),
                    Some("not running" | "exited" | "waiting") => Ok(State::Stopped),
                    _ => Err(Problem::Unknown),
                }
            }
        }
    }

    fn check(&self) -> Result<()> {
        if self.from_app {
            let mut fd = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialized pollfd, valid until poll returns. The
            // app never writes. EOF, error or any data cancels the operation.
            #[allow(unsafe_code)]
            if unsafe { libc::poll(&mut fd, 1, 0) } != 0 {
                return Err(Problem::Unknown);
            }
        }
        if Instant::now() >= self.deadline {
            return Err(Problem::Unknown);
        }
        Ok(())
    }

    fn call(&self, args: &[&str]) -> Result<String> {
        self.manager(args, &[])?.ok_or(Problem::Unknown)
    }

    fn manager(&self, args: &[&str], absent: &[i32]) -> Result<Option<String>> {
        self.check()?;
        let (mut reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        let mut child = Command::new(&self.service.manager)
            .args(args)
            .env("LC_ALL", "C")
            .env("SYSTEMD_PAGER", "")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(OwnedFd::from(writer))
            .process_group(0)
            .spawn()?;
        let mut bytes = Vec::new();
        let mut buf = [0; 4096];
        loop {
            if self.check().is_err() || bytes.len() > 128 * 1024 {
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => {}
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                Err(_) => break,
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.code().is_some_and(|code| absent.contains(&code)) {
                        return Ok(None);
                    }
                    let text = String::from_utf8(bytes).map_err(|_| Problem::Unknown)?;
                    // Some systemctl versions return the LSB "unknown unit"
                    // status with a report. Never infer absence from 4 alone.
                    let not_found = status.code() == Some(4)
                        && args.starts_with(&["--user", "show"])
                        && text.lines().any(|l| l == "LoadState=not-found");
                    return if status.success() || not_found {
                        Ok(Some(text))
                    } else {
                        Err(Problem::Unknown)
                    };
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(15)),
                Err(_) => break,
            }
        }
        // SAFETY: the child leads a private group and hasn't been reaped.
        #[allow(unsafe_code)]
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
        Err(Problem::Unknown)
    }
}
