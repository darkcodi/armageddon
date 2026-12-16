//! What a bridge is given to start (SPEC §7.2, §7.3): the daemon's address, its id, its token
//! and its state folder.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use armageddon_proto::{BridgeId, LoopbackUrl};

/// `EX_CONFIG`: "cannot run in this environment" (SPEC §7.2). The daemon doesn't restart a
/// bridge that exits with it.
pub const EX_CONFIG: u8 = 78;

/// `EX_TEMPFAIL`: another copy holds the state folder (SPEC §7.2). The daemon restarts the
/// bridge after its backoff, as after any exit.
pub const EX_TEMPFAIL: u8 = 75;

/// The variables of SPEC §7.2.
pub const VAR_URL: &str = "ARMAGEDDON_URL";
pub const VAR_BRIDGE_ID: &str = "ARMAGEDDON_BRIDGE_ID";
pub const VAR_TOKEN: &str = "ARMAGEDDON_TOKEN";
pub const VAR_PROTOCOL: &str = "ARMAGEDDON_PROTOCOL";
pub const VAR_STATE_DIR: &str = "ARMAGEDDON_STATE_DIR";

/// The bridge's secret (SPEC §4). It never prints: `Debug` is redacted and there is no
/// `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// A token as it is sent in `Authorization: Bearer …`: printable ASCII without spaces.
    pub fn new(token: impl Into<String>) -> Result<Self, EnvError> {
        let token = token.into();
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(EnvError::Token);
        }
        Ok(Self(token))
    }

    /// The token itself, for the one header that carries it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("armb_[redacted]")
    }
}

/// Where a bridge runs: the daemon it talks to, who it is, and where it keeps its state.
#[derive(Clone, Debug)]
pub struct Env {
    /// The daemon's base URL, loopback only (SPEC §3).
    pub daemon: LoopbackUrl,
    pub bridge_id: BridgeId,
    pub token: Token,
    /// The bridge's own folder (SPEC §7.2), absolute.
    pub state_dir: PathBuf,
    /// The port to serve on: `0` lets the OS choose (command mode); a URL-mode bridge serves on
    /// the port the person registered.
    pub port: u16,
}

/// Why a bridge can't start with what it was given. It exits [`EX_CONFIG`] with this line.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EnvError {
    #[error("{0} isn't set")]
    Missing(&'static str),
    #[error("{0} isn't valid text")]
    NotText(&'static str),
    #[error("ARMAGEDDON_URL must be plain http to 127.0.0.1, [::1] or localhost: {0}")]
    NotLoopback(String),
    #[error("ARMAGEDDON_BRIDGE_ID isn't a bridge id: {0}")]
    BridgeId(String),
    #[error("ARMAGEDDON_PROTOCOL is {0:?}, and this bridge speaks protocol 1")]
    Protocol(String),
    #[error("the token must be printable ASCII without spaces")]
    Token,
    #[error("the state folder must be an absolute path")]
    StateDir,
    #[error("a URL-mode bridge serves on the port the person registered, so not port 0")]
    Port,
}

impl Env {
    /// Command mode: the variables of SPEC §7.2, from this process's environment.
    pub fn from_process() -> Result<Self, EnvError> {
        Self::from_vars(|name| std::env::var_os(name))
    }

    /// Command mode, with the variables read through `var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Result<Self, EnvError> {
        let text = |name: &'static str| -> Result<String, EnvError> {
            var(name)
                .ok_or(EnvError::Missing(name))?
                .into_string()
                .map_err(|_| EnvError::NotText(name))
        };
        let protocol = text(VAR_PROTOCOL)?;
        if protocol != "1" {
            return Err(EnvError::Protocol(protocol));
        }
        let env = Self::build(
            &text(VAR_URL)?,
            &text(VAR_BRIDGE_ID)?,
            text(VAR_TOKEN)?,
            PathBuf::from(var(VAR_STATE_DIR).ok_or(EnvError::Missing(VAR_STATE_DIR))?),
            0,
        )?;
        Ok(env)
    }

    /// URL mode (SPEC §7.3): the same values, given however the bridge likes, and the port the
    /// person registered it on. Hello then announces `http://127.0.0.1:<port>`.
    pub fn url_mode(
        daemon: &str,
        bridge_id: &str,
        token: impl Into<String>,
        state_dir: impl Into<PathBuf>,
        port: u16,
    ) -> Result<Self, EnvError> {
        if port == 0 {
            return Err(EnvError::Port);
        }
        Self::build(daemon, bridge_id, token.into(), state_dir.into(), port)
    }

    fn build(
        daemon: &str,
        bridge_id: &str,
        token: String,
        state_dir: PathBuf,
        port: u16,
    ) -> Result<Self, EnvError> {
        let daemon =
            LoopbackUrl::try_from(daemon).map_err(|e| EnvError::NotLoopback(e.to_string()))?;
        let bridge_id =
            BridgeId::try_from(bridge_id).map_err(|e| EnvError::BridgeId(e.to_string()))?;
        if !state_dir.is_absolute() {
            return Err(EnvError::StateDir);
        }
        Ok(Self {
            daemon,
            bridge_id,
            token: Token::new(token)?,
            state_dir,
            port,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn vars(changes: &[(&str, Option<&str>)]) -> Result<Env, EnvError> {
        let mut vars: HashMap<&str, Option<&str>> = HashMap::from([
            (VAR_URL, Some("http://127.0.0.1:47821")),
            (VAR_BRIDGE_ID, Some("slack")),
            (VAR_TOKEN, Some("armb_secret-token")),
            (VAR_PROTOCOL, Some("1")),
            (VAR_STATE_DIR, Some("/state/slack")),
        ]);
        for (name, value) in changes {
            vars.insert(name, *value);
        }
        Env::from_vars(|name| vars.get(name).copied().flatten().map(OsString::from))
    }

    #[test]
    fn command_mode_reads_the_five_variables() {
        let env = vars(&[]).unwrap();
        assert_eq!(env.daemon, "http://127.0.0.1:47821");
        assert_eq!(env.bridge_id, "slack");
        assert_eq!(env.token.expose(), "armb_secret-token");
        assert_eq!(env.state_dir, PathBuf::from("/state/slack"));
        assert_eq!(env.port, 0);
    }

    #[test]
    fn each_variable_is_checked() {
        assert_eq!(
            vars(&[(VAR_TOKEN, None)]).unwrap_err(),
            EnvError::Missing(VAR_TOKEN)
        );
        assert_eq!(
            vars(&[(VAR_PROTOCOL, Some("2"))]).unwrap_err(),
            EnvError::Protocol("2".into())
        );
        assert!(matches!(
            vars(&[(VAR_URL, Some("http://10.0.0.1:47821"))]).unwrap_err(),
            EnvError::NotLoopback(_)
        ));
        assert!(matches!(
            vars(&[(VAR_URL, Some("https://127.0.0.1:47821"))]).unwrap_err(),
            EnvError::NotLoopback(_)
        ));
        assert!(matches!(
            vars(&[(VAR_BRIDGE_ID, Some("Not An Id"))]).unwrap_err(),
            EnvError::BridgeId(_)
        ));
        assert_eq!(
            vars(&[(VAR_TOKEN, Some("has space"))]).unwrap_err(),
            EnvError::Token
        );
        assert_eq!(
            vars(&[(VAR_STATE_DIR, Some("relative"))]).unwrap_err(),
            EnvError::StateDir
        );
    }

    #[test]
    fn the_token_never_prints() {
        let env = vars(&[]).unwrap();
        let shown = format!("{env:?}");
        assert!(!shown.contains("secret-token"), "{shown}");
        assert!(shown.contains("armb_[redacted]"), "{shown}");
        let error = Token::new("bad token").unwrap_err().to_string();
        assert!(!error.contains("bad token"), "{error}");
    }

    #[test]
    fn url_mode_takes_the_registered_port() {
        let env = Env::url_mode("http://127.0.0.1:47821", "splunk", "armb_t", "/s", 47900).unwrap();
        assert_eq!(env.port, 47900);
        assert_eq!(
            Env::url_mode("http://127.0.0.1:47821", "splunk", "armb_t", "/s", 0).unwrap_err(),
            EnvError::Port
        );
    }
}
