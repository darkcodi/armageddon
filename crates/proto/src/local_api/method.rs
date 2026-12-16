//! The methods: each one's name, params, result and the capability it needs, written once in
//! [`methods!`], so the daemon's dispatcher and the app's client read the same table.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::bridges::{
    Bridge, BridgeList, GetBridge, GetBridgeLog, GetSettings, ListBridges, LogPage, PutSettings,
    RegenerateToken, RegisterBridge, RemoveBridge, RestartBridge, RevealToken, ScanNow,
    ScanStarted, SetBridgeEnabled, Settings, TestBridge, TestResult, TokenReveal, UpdateBridge,
};
use super::coverage::{CoverageReport, GetCoverage};
use super::events::{SearchEvents, SearchResult};
use super::hello::{ClientHello, HelloResult};
use super::status::{GetStatus, Status};
use super::topics::{Subscribe, Subscribed, Unsubscribe};
use super::wire::{ApiError, Request, params_as};
use crate::settings::SettingsPutReply;

/// What a connection may do (plan §3.3). Granted once, at accept, by the peer check; hello
/// reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Everything you can see. Every client.
    Read,
    /// Scan now, test, restart, enable; later defer, dismiss, notes, watches, agents. The app,
    /// `armctl`, the assistant.
    Operate,
    /// Approve, autonomy, rules, bridges and their secrets. The app only.
    Decide,
}

impl Capability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Operate => "operate",
            Self::Decide => "decide",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A method's params type: it names the method, and what the method answers.
pub trait Call: Serialize + DeserializeOwned {
    const METHOD: Method;
    type Result: Serialize + DeserializeOwned;
}

/// The answer `{}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

macro_rules! methods {
    ($(
        $(#[$doc:meta])*
        $variant:ident = $name:literal, $capability:ident, $params:ty => $result:ty;
    )*) => {
        /// A method of the local API.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Method {
            $($(#[$doc])* $variant,)*
        }

        impl Method {
            /// Every method, in the order of the contract.
            pub const ALL: &'static [Method] = &[$(Method::$variant),*];

            /// Its name on the wire.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Method::$variant => $name,)*
                }
            }

            /// The capability a connection needs to call it. `hello` is `read`, and is the one
            /// method allowed before hello.
            pub const fn capability(self) -> Capability {
                match self {
                    $(Method::$variant => Capability::$capability,)*
                }
            }

            /// The method named `name`, if there is one.
            pub fn parse(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|m| m.as_str() == name)
            }
        }

        $(
            impl Call for $params {
                const METHOD: Method = Method::$variant;
                type Result = $result;
            }
        )*

        /// A request's params, read for the method it names: what the daemon dispatches on.
        #[derive(Clone, Debug, PartialEq)]
        pub enum Params {
            $($variant($params),)*
        }

        impl Params {
            /// Reads `request`'s params as its method's type. An unknown method is
            /// `unknown_method`; params that don't fit are `invalid_params` with their path.
            pub fn parse(request: &Request) -> Result<Self, ApiError> {
                let Some(method) = Method::parse(&request.method) else {
                    return Err(ApiError::unknown_method(&request.method));
                };
                let params = request.params.clone();
                Ok(match method {
                    $(Method::$variant => Params::$variant(params_as(params)?),)*
                })
            }

            /// The params as they go on the wire.
            pub fn to_value(&self) -> Result<serde_json::Value, serde_json::Error> {
                match self {
                    $(Params::$variant(params) => serde_json::to_value(params),)*
                }
            }

            pub fn method(&self) -> Method {
                match self {
                    $(Params::$variant(_) => Method::$variant,)*
                }
            }
        }
    };
}

methods! {
    /// Who the client is and which API version it speaks; the capabilities it was granted.
    Hello = "hello", Read, ClientHello => HelloResult;
    /// The daemon's version, start, folders and counts.
    Status = "status", Read, GetStatus => Status;
    BridgesList = "bridges.list", Read, ListBridges => BridgeList;
    BridgesGet = "bridges.get", Read, GetBridge => Bridge;
    BridgesRegister = "bridges.register", Decide, RegisterBridge => Bridge;
    /// Changes a bridge's name or how it runs, keeping its id and token.
    BridgesUpdate = "bridges.update", Decide, UpdateBridge => Bridge;
    BridgesSetEnabled = "bridges.set_enabled", Operate, SetBridgeEnabled => Bridge;
    BridgesRegenerateToken = "bridges.regenerate_token", Decide, RegenerateToken => Empty;
    BridgesRemove = "bridges.remove", Decide, RemoveBridge => Empty;
    /// A URL-mode bridge's token, for reveal and copy.
    BridgesToken = "bridges.token", Decide, RevealToken => TokenReveal;
    /// SPEC §9.1's health call, now.
    BridgesTest = "bridges.test", Operate, TestBridge => TestResult;
    /// SPEC §13.4's `scan` request.
    BridgesScanNow = "bridges.scan_now", Operate, ScanNow => ScanStarted;
    BridgesRestart = "bridges.restart", Operate, RestartBridge => Empty;
    /// Older log lines; newer ones come on `bridge_log:<id>`.
    BridgesLog = "bridges.log", Read, GetBridgeLog => LogPage;
    BridgesSettingsGet = "bridges.settings_get", Read, GetSettings => Settings;
    BridgesSettingsPut = "bridges.settings_put", Decide, PutSettings => SettingsPutReply;
    Coverage = "coverage", Read, GetCoverage => CoverageReport;
    EventsSearch = "events.search", Read, SearchEvents => SearchResult;
    Subscribe = "subscribe", Read, Subscribe => Subscribed;
    Unsubscribe = "unsubscribe", Read, Unsubscribe => Empty;
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
