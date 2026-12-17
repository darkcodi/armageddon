//! A blocking client of the daemon's local API: std's `UnixStream` and proto's wire, no tokio.
//! It says hello as `armctl`, so it gets `read` and `operate`.

use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use armageddon_proto::local_api::bridges::{BridgeList, ListBridges};
use armageddon_proto::local_api::wire::{Incoming, ServerLine, encode_line, read_line};
use armageddon_proto::local_api::{ApiError, Call, ClientHello, ClientKind, Request};
use serde_json::Value;

/// No daemon answers (`EX_UNAVAILABLE`).
pub const EX_UNAVAILABLE: u8 = 69;

/// How long a call may take: the daemon's own waits (a bridge 10 s, the keyring 120 s) end
/// before it.
const CALL_TIMEOUT: Duration = Duration::from_secs(150);

/// Why a command failed: its exit code and what it says on stderr.
#[derive(Debug)]
pub enum Failure {
    /// The daemon said no: exit 1, `code: message`.
    Api(ApiError),
    /// No daemon answered at the socket: exit 69.
    Unreachable(String),
}

impl Failure {
    pub fn report(&self) -> ExitCode {
        match self {
            Self::Api(e) => {
                eprintln!("armctl: {}: {}", e.code.as_str(), e.message);
                ExitCode::from(1)
            }
            Self::Unreachable(why) => {
                eprintln!("armctl: {why}");
                ExitCode::from(EX_UNAVAILABLE)
            }
        }
    }
}

/// `--socket` and `--json`, before the command (`armctl --socket S bridges`) or after it.
#[derive(Clone, Debug, Default, clap::Args)]
pub struct Target {
    /// The daemon's socket, for status, bridges, events, coverage and scan [default:
    /// $XDG_RUNTIME_DIR/armageddon/api.sock, or ~/Library/Application
    /// Support/Armageddon/api.sock on macOS]
    #[arg(long, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Print the method's result as JSON, as the daemon gave it.
    #[arg(long)]
    pub json: bool,
}

impl Target {
    /// This, with what was given before the command where this has nothing.
    pub fn or(self, before: &Target) -> Target {
        Target {
            socket: self.socket.or_else(|| before.socket.clone()),
            json: self.json || before.json,
        }
    }

    pub fn connect(&self) -> Result<Client, Failure> {
        let socket = match &self.socket {
            Some(socket) => socket.clone(),
            None => armageddon_proto::local_api::paths::host_socket()
                .map_err(|e| Failure::Unreachable(format!("no socket path: {e}; give --socket")))?,
        };
        Client::connect(&socket)
    }
}

pub struct Client {
    socket: PathBuf,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
    line: Vec<u8>,
}

impl Client {
    /// Connects and says hello.
    pub fn connect(socket: &Path) -> Result<Self, Failure> {
        let unreachable = |e: std::io::Error| {
            Failure::Unreachable(format!("no daemon at {}: {e}", socket.display()))
        };
        let stream = UnixStream::connect(socket).map_err(unreachable)?;
        stream
            .set_read_timeout(Some(CALL_TIMEOUT))
            .map_err(unreachable)?;
        let writer = stream.try_clone().map_err(unreachable)?;
        let mut client = Self {
            socket: socket.to_owned(),
            reader: BufReader::new(stream),
            writer,
            next: 1,
            line: Vec::new(),
        };
        client.call(&ClientHello::new(
            ClientKind::Armctl,
            env!("CARGO_PKG_VERSION"),
        ))?;
        Ok(client)
    }

    fn lost(&self, what: impl std::fmt::Display) -> Failure {
        Failure::Unreachable(format!("the daemon at {}: {what}", self.socket.display()))
    }

    /// Calls `params`'s method; its result as the daemon sent it, and as `C` reads it.
    pub fn call<C: Call>(&mut self, params: &C) -> Result<(Value, C::Result), Failure> {
        let raw = self.call_raw(params)?;
        let typed = serde_json::from_value(raw.clone())
            .map_err(|e| self.lost(format!("an answer armctl can't read: {e}")))?;
        Ok((raw, typed))
    }

    /// Only the bridges command tolerates a newer daemon's unknown health
    /// failure. Validate the whole list, including every known failure, on
    /// a copy. The original remains available for display and --json.
    pub fn bridges(&mut self) -> Result<Value, Failure> {
        let raw = self.call_raw(&ListBridges {})?;
        let mut checked = raw.clone();
        if let Some(rows) = checked.get_mut("bridges").and_then(Value::as_array_mut) {
            for row in rows {
                let Some(status) = row.get_mut("status") else {
                    continue;
                };
                if status["state"] == "unreachable"
                    && let Some(kind) = status["failure"]["kind"].as_str()
                    && !matches!(
                        kind,
                        "connect"
                            | "timeout"
                            | "network"
                            | "unauthorized"
                            | "status"
                            | "malformed"
                            | "too_large"
                    )
                {
                    status["failure"] = Value::Null;
                }
            }
        }
        serde_json::from_value::<BridgeList>(checked)
            .map_err(|e| self.lost(format!("an answer armctl can't read: {e}")))?;
        Ok(raw)
    }

    fn call_raw<C: Call>(&mut self, params: &C) -> Result<Value, Failure> {
        let id = self.next;
        self.next += 1;
        let request = Request::new(id, params).map_err(|e| self.lost(e))?;
        let line = encode_line(&request).map_err(|e| self.lost(e))?;
        self.writer.write_all(&line).map_err(|e| self.lost(e))?;
        loop {
            match read_line(&mut self.reader, &mut self.line) {
                Ok(true) => {}
                Ok(false) => return Err(self.lost("it closed the connection")),
                Err(e) => return Err(self.lost(e)),
            }
            match ServerLine::parse(&self.line).map_err(|e| self.lost(e))? {
                Incoming::Reply(reply) if reply.id == id => {
                    return reply.outcome.map_err(Failure::Api);
                }
                // armctl subscribes to nothing; anything else isn't its answer.
                Incoming::Reply(_) | Incoming::Push(_) | Incoming::Lagged(_) => {}
            }
        }
    }
}

/// A method's params from the command's words; one that doesn't fit is `invalid_params`, as
/// the daemon would say.
pub fn params<C: Call>(value: Value) -> Result<C, Failure> {
    let mut value = value;
    if let Some(object) = value.as_object_mut() {
        object.retain(|_, v| !v.is_null());
    }
    serde_json::from_value(value)
        .map_err(|e| Failure::Api(ApiError::invalid_params(None, e.to_string())))
}

/// Prints `value` as `--json` does: pretty, once.
pub fn print_json(value: &Value) {
    match serde_json::to_string_pretty(value) {
        Ok(text) => outln!("{text}"),
        Err(e) => eprintln!("armctl: {e}"),
    }
}

/// A time as armctl prints it: to the second, rounded down (`2026-12-15T11:24:00Z`). `-` when
/// there is none; a text that isn't a time is printed as it is.
pub fn when(value: &Value) -> String {
    let Some(text) = value.as_str() else {
        return "-".to_owned();
    };
    let second = jiff::TimestampRound::new()
        .smallest(jiff::Unit::Second)
        .mode(jiff::RoundMode::Trunc);
    text.parse::<jiff::Timestamp>()
        .and_then(|t| t.round(second))
        .map_or_else(|_| text.to_owned(), |t| t.to_string())
}

/// One line of at most `width` characters: newlines become spaces, the rest is cut with `…`.
pub fn one_line(text: &str, width: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    if flat.chars().count() <= width {
        return flat.to_owned();
    }
    let mut cut: String = flat.chars().take(width.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridges_preserves_unknown_failures_on_the_wire_and_checks_everything_else() {
        use serde_json::json;
        let read = |result: &Value| {
            let (socket, mut daemon) = UnixStream::pair().unwrap();
            daemon
                .write_all(&encode_line(&json!({"id":1,"result":result})).unwrap())
                .unwrap();
            daemon.shutdown(std::net::Shutdown::Write).unwrap();
            Client {
                socket: "test.sock".into(),
                reader: BufReader::new(socket.try_clone().unwrap()),
                writer: socket,
                next: 1,
                line: Vec::new(),
            }
            .bridges()
        };
        let at = "2026-12-16T10:00:00Z";
        let mut reply = json!({"bridges":[{
            "id":"hook","name":"Hook","enabled":true,"registered_at":at,
            "mode":{"mode":"url","base_url":"http://127.0.0.1:47900"},
            "coverage":{"fresh":0,"stale":0,"broken":0,"archived":0},
            "status":{"state":"unreachable","since":at,"failures":3,
                      "failure":{"kind":"future","extra":42}}
        }]});
        assert_eq!(read(&reply).unwrap(), reply);
        let mut invalid = reply.clone();
        invalid["bridges"][0]["enabled"] = json!("yes");
        assert!(read(&invalid).is_err());
        for bad in [
            json!({"kind":"status"}),
            json!({"kind":"status","status":70000}),
            json!({"kind":7}),
            json!({}),
        ] {
            reply["bridges"][0]["status"]["failure"] = bad;
            assert!(read(&reply).is_err());
        }
    }

    #[test]
    fn a_time_is_printed_to_the_second() {
        let at = |t: &str| when(&Value::String(t.to_owned()));
        assert_eq!(at("2026-12-15T11:24:00.701188066Z"), "2026-12-15T11:24:00Z");
        assert_eq!(at("2026-12-15T11:24:59.999999999Z"), "2026-12-15T11:24:59Z");
        assert_eq!(at("2026-12-15T11:24:00Z"), "2026-12-15T11:24:00Z");
        assert_eq!(at("not a time"), "not a time");
        assert_eq!(when(&Value::Null), "-");
    }

    #[test]
    fn one_line_flattens_and_cuts() {
        assert_eq!(one_line("a\nb", 10), "a b");
        assert_eq!(one_line("abcdef", 4), "abc…");
        assert_eq!(one_line("  héllo  ", 5), "héllo");
    }
}
