//! The `armageddond` binary as a service runs it: config.toml under the flags, a config it
//! can't use exiting 78, and `READY=1` to systemd once its API serves.
//!
//! Each run has an environment of its own (no D-Bus, so no keyring), its own folders, socket
//! and keyring service, and a port of 0 or one the test picked; never the person's.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::io::BufReader;
use std::net::TcpListener;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use armageddon_proto::local_api::status::GetStatus;
use armageddon_proto::local_api::wire::{Incoming, ServerLine, encode_line, read_line};
use armageddon_proto::local_api::{Call, ClientHello, ClientKind, Request};
use serde_json::Value;

const WAIT: Duration = Duration::from_secs(30);

/// One run's folders: HOME, the socket and the config's folder, all in a temporary folder.
struct Place {
    root: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.root.path().join(rest)
    }

    fn home(&self) -> PathBuf {
        self.path("home")
    }

    fn socket(&self) -> PathBuf {
        self.path("run/api.sock")
    }

    /// The daemon with `args` after the socket and keyring flags, and `env` over HOME alone.
    fn command(&self, args: &[&str], env: &[(&str, &Path)]) -> Command {
        std::fs::create_dir_all(self.home()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_armageddond"));
        command
            .env_clear()
            .env("HOME", self.home())
            .envs(env.iter().map(|(k, v)| (k, v.as_os_str())))
            .arg("--socket")
            .arg(self.socket())
            .args(["--keyring-service", "armageddond-test-binary"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command
    }
}

/// A daemon this test started: stopped by SIGTERM to its PID when dropped.
struct Daemon(Child);

impl Daemon {
    fn pid(&self) -> String {
        self.0.id().to_string()
    }

    fn term(&self) {
        let killed = Command::new("kill")
            .args(["-TERM", &self.pid()])
            .status()
            .unwrap();
        assert!(killed.success());
    }

    fn wait(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(start.elapsed() < WAIT, "it didn't exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = Command::new("kill").args(["-TERM", &self.pid()]).status();
            let _ = self.0.wait();
        }
    }
}

/// `method`'s result, as armctl would ask it.
fn ask<C: Call>(socket: &Path, params: &C) -> Value {
    let stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let mut call = |id: u64, line_out: Vec<u8>| -> Value {
        std::io::Write::write_all(&mut writer, &line_out).unwrap();
        loop {
            assert!(read_line(&mut reader, &mut line).unwrap());
            if let Incoming::Reply(reply) = ServerLine::parse(&line).unwrap()
                && reply.id == id
            {
                return reply.outcome.unwrap();
            }
        }
    };
    let hello = ClientHello::new(ClientKind::Armctl, "0.0.0");
    call(1, encode_line(&Request::new(1, &hello).unwrap()).unwrap());
    call(2, encode_line(&Request::new(2, params).unwrap()).unwrap())
}

/// Starts the daemon and waits for its socket to answer; its status.
fn running(command: &mut Command, socket: &Path) -> (Daemon, Value) {
    let mut daemon = Daemon(command.spawn().unwrap());
    let start = Instant::now();
    while UnixStream::connect(socket).is_err() {
        if let Some(status) = daemon.0.try_wait().unwrap() {
            panic!("it exited: {status}: {}", stderr(&mut daemon));
        }
        assert!(start.elapsed() < WAIT, "its socket never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = ask(socket, &GetStatus {});
    (daemon, status)
}

fn stderr(daemon: &mut Daemon) -> String {
    let mut text = String::new();
    if let Some(mut err) = daemon.0.stderr.take() {
        std::io::Read::read_to_string(&mut err, &mut text).unwrap();
    }
    text
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn config_toml_in_its_folder_is_over_the_defaults() {
    let place = Place::new();
    let config_home = place.path("config");
    let data = place.path("data from the file");
    let port = free_port();
    std::fs::create_dir_all(config_home.join("armageddon")).unwrap();
    std::fs::write(
        config_home.join("armageddon/config.toml"),
        format!("data_dir = \"{}\"\nport = {port}\n", data.display()),
    )
    .unwrap();
    let (daemon, status) = running(
        &mut place.command(&[], &[("XDG_CONFIG_HOME", &config_home)]),
        &place.socket(),
    );
    assert_eq!(status["data_dir"], data.display().to_string(), "{status}");
    assert_eq!(status["port"], port, "{status}");
    assert!(data.join("armageddon.db").exists());
    drop(daemon);
}

#[test]
fn a_flag_is_over_config_toml() {
    let place = Place::new();
    let config = place.path("elsewhere.toml");
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let from_file = place.path("data from the file");
    std::fs::write(
        &config,
        format!(
            "data_dir = \"{}\"\nport = {}\n",
            from_file.display(),
            taken.local_addr().unwrap().port()
        ),
    )
    .unwrap();
    let from_flag = place.path("data from the flag");
    let config_flag = config.display().to_string();
    let data_flag = from_flag.display().to_string();
    let (daemon, status) = running(
        &mut place.command(
            &[
                "--config",
                &config_flag,
                "--data-dir",
                &data_flag,
                "--port",
                "0",
            ],
            &[],
        ),
        &place.socket(),
    );
    assert_eq!(status["data_dir"], data_flag, "{status}");
    assert_ne!(
        status["port"],
        taken.local_addr().unwrap().port(),
        "{status}"
    );
    assert!(!from_file.exists());
    drop(daemon);
}

#[test]
fn with_no_config_toml_it_takes_the_defaults() {
    let place = Place::new();
    let (daemon, status) = running(&mut place.command(&["--port", "0"], &[]), &place.socket());
    let data = place.home().join(".local/share/armageddon");
    assert_eq!(status["data_dir"], data.display().to_string(), "{status}");
    assert!(!place.home().join(".config/armageddon").exists());
    drop(daemon);
}

#[test]
fn a_config_it_can_t_use_exits_78_naming_the_key() {
    for (text, key) in [
        ("colour = \"blue\"\n", "`colour`"),
        ("port = \"x\"\n", "`port`"),
        ("data_dir = \"relative\"\n", "`data_dir`"),
    ] {
        let place = Place::new();
        let config = place.path("config.toml");
        std::fs::write(&config, text).unwrap();
        let config = config.display().to_string();
        let mut daemon = Daemon(
            place
                .command(&["--config", &config, "--port", "0"], &[])
                .spawn()
                .unwrap(),
        );
        let status = daemon.wait();
        let said = stderr(&mut daemon);
        assert_eq!(status.code(), Some(78), "{text}: {said}");
        assert!(
            said.contains(key) && said.contains(&config),
            "{text}: {said}"
        );
        assert!(!place.socket().exists(), "{text}");
        assert!(!place.home().join(".local").exists(), "{text}");
    }
    // A file named by --config that isn't there: 78 too.
    let place = Place::new();
    let missing = place.path("missing.toml").display().to_string();
    let mut daemon = Daemon(
        place
            .command(&["--config", &missing, "--port", "0"], &[])
            .spawn()
            .unwrap(),
    );
    assert_eq!(daemon.wait().code(), Some(78), "{}", stderr(&mut daemon));
}

#[test]
fn it_tells_systemd_it_is_ready_once_its_api_serves_and_when_it_stops() {
    let place = Place::new();
    let notify = place.path("notify");
    let systemd = UnixDatagram::bind(&notify).unwrap();
    systemd.set_read_timeout(Some(WAIT)).unwrap();
    let mut daemon = Daemon(
        place
            .command(&["--port", "0"], &[("NOTIFY_SOCKET", &notify)])
            .spawn()
            .unwrap(),
    );
    let mut buf = [0; 256];
    let received = |buf: &mut [u8]| {
        let n = systemd.recv(buf).unwrap();
        String::from_utf8_lossy(buf.get(..n).unwrap()).into_owned()
    };
    assert_eq!(received(&mut buf), "READY=1");
    // Ready means the socket answers already: no wait, no retry.
    let status = ask(&place.socket(), &GetStatus {});
    assert_eq!(status["socket"], place.socket().display().to_string());
    daemon.term();
    assert_eq!(received(&mut buf), "STOPPING=1");
    let status = daemon.wait();
    assert_eq!(status.code(), Some(0), "{}", stderr(&mut daemon));
}
