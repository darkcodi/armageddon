//! `hello`: the first request on every connection.
//!
//! The client says what it is and which API version it speaks. The daemon answers with its own
//! version and the capabilities the peer check granted at accept (plan §3.3, S4). `client` is
//! never trusted for capabilities: it only says which refusal is worth reporting.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::API_VERSION;
use super::method::Capability;
use super::wire::ApiError;

/// `hello`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub client: ClientKind,
    /// The client's own version, for the daemon's log.
    pub client_version: String,
    /// The API version it speaks: [`API_VERSION`] when it was built.
    pub api_version: u32,
}

impl ClientHello {
    /// The app's or armctl's hello, at this build's [`API_VERSION`].
    pub fn new(client: ClientKind, client_version: impl Into<String>) -> Self {
        Self {
            client,
            client_version: client_version.into(),
            api_version: API_VERSION,
        }
    }

    /// The daemon's check: the app and the daemon ship together, so any other version is
    /// `unsupported_version`, and the app says "restart Armageddon".
    pub fn check(&self) -> Result<(), ApiError> {
        if self.api_version == API_VERSION {
            Ok(())
        } else {
            Err(ApiError::unsupported_version(self.api_version))
        }
    }
}

/// What the client says it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ClientKind {
    /// `armageddon`, the app.
    App,
    Armctl,
    Other(String),
}

impl ClientKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::App => "app",
            Self::Armctl => "armctl",
            Self::Other(name) => name,
        }
    }
}

impl fmt::Display for ClientKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ClientKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ClientKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(match name.as_str() {
            "app" => Self::App,
            "armctl" => Self::Armctl,
            _ => Self::Other(name),
        })
    }
}

/// `hello`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResult {
    pub daemon_version: String,
    pub api_version: u32,
    /// What this connection may do, from the peer check at accept.
    pub capabilities: Vec<Capability>,
    /// Set only when the client said it is the app and `decide` wasn't granted, so the app can
    /// say why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decide_refused: Option<DecideRefused>,
}

impl HelloResult {
    pub fn grants(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// Why a client that says it is the app may not decide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecideRefused {
    /// The app's binary was replaced since it started, a reinstall: it may decide again once
    /// it restarts (S4).
    BinaryChanged,
    /// The peer isn't the `armageddon` beside the daemon.
    NotTheApp,
}
