//! systemd's readiness protocol (sd_notify(3)), by hand: one datagram to `$NOTIFY_SOCKET`.
//!
//! The unit `armctl service install` writes is `Type=notify`, so `systemctl --user start`
//! returns only once the daemon says `READY=1`, which it does once its API serves: the app's
//! Start then finds the socket answering. Without `NOTIFY_SOCKET` (run by hand, or by launchd)
//! nothing is sent.
//!
//! The variable stays in the daemon's environment: the bridges' and agents' environments
//! leave it out (core's `bridge_run::env`), and git runs with a cleared one.

use std::ffi::OsString;
use std::io;
use std::os::unix::net::UnixDatagram;

/// Where systemd listens for this service's notices: `NOTIFY_SOCKET`, read once at start.
#[derive(Clone, Debug)]
pub struct Notifier(Option<OsString>);

impl Notifier {
    /// From `NOTIFY_SOCKET`, through `var`. Unset or empty sends nothing.
    pub fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Self {
        Self(var("NOTIFY_SOCKET").filter(|s| !s.is_empty()))
    }

    /// The daemon serves: `systemctl start` may return.
    pub fn ready(&self) {
        self.send("READY=1");
    }

    /// The daemon is stopping (its bridges, its store): `systemctl status` says so meanwhile.
    pub fn stopping(&self) {
        self.send("STOPPING=1");
    }

    fn send(&self, state: &str) {
        let Some(target) = &self.0 else { return };
        if let Err(e) = send(target, state) {
            tracing::warn!(error = %e, state, "couldn't tell systemd");
        }
    }
}

/// Sends `state` to `target`: a path, or `@name` for a Linux abstract socket.
fn send(target: &OsString, state: &str) -> io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    let bytes = target.as_encoded_bytes();
    if let Some(name) = bytes.strip_prefix(b"@") {
        return send_abstract(&socket, name, state);
    }
    if bytes.first() != Some(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NOTIFY_SOCKET is neither a path nor @name",
        ));
    }
    socket.send_to(state.as_bytes(), target).map(drop)
}

#[cfg(target_os = "linux")]
fn send_abstract(socket: &UnixDatagram, name: &[u8], state: &str) -> io::Result<()> {
    use std::os::linux::net::SocketAddrExt as _;
    let address = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    socket.send_to_addr(state.as_bytes(), &address).map(drop)
}

#[cfg(not(target_os = "linux"))]
fn send_abstract(_: &UnixDatagram, _: &[u8], _: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "an abstract NOTIFY_SOCKET is Linux's alone",
    ))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn received(socket: &UnixDatagram) -> String {
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0; 64];
        let n = socket.recv(&mut buf).unwrap();
        String::from_utf8_lossy(buf.get(..n).unwrap()).into_owned()
    }

    #[test]
    fn it_sends_to_a_path() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("notify");
        let socket = UnixDatagram::bind(&path).unwrap();
        let notifier = Notifier::from_env(|_| Some(path.clone().into()));
        notifier.ready();
        assert_eq!(received(&socket), "READY=1");
        notifier.stopping();
        assert_eq!(received(&socket), "STOPPING=1");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn it_sends_to_an_abstract_socket() {
        use std::os::linux::net::SocketAddrExt as _;
        let name = format!("armageddond-notify-test-{}", std::process::id());
        let address = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let socket = UnixDatagram::bind_addr(&address).unwrap();
        Notifier::from_env(|_| Some(format!("@{name}").into())).ready();
        assert_eq!(received(&socket), "READY=1");
    }

    #[test]
    fn without_the_variable_it_sends_nothing() {
        Notifier::from_env(|_| None).ready();
        Notifier::from_env(|_| Some(OsString::new())).ready();
        assert!(send(&"relative".into(), "READY=1").is_err());
    }
}
