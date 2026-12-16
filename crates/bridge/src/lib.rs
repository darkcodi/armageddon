//! Both ends of the bridge protocol's daemon → bridge half (SPEC §9, §17):
//! - [`client`] (feature `client`): the daemon's client for one bridge;
//! - [`sdk`] (feature `sdk`): the SDK a bridge is written with, which serves §9 and pushes §8;
//! - [`testing`] (feature `testing`, for tests only): a fake daemon and a virtual clock to run a
//!   bridge against.
//!
//! [`Pacer`] is shared by both, so every wait runs on a clock tests can replace.

mod pacer;

/// The header that carries the protocol version on every call, both ways (SPEC §5).
pub const PROTOCOL_HEADER: &str = "armageddon-protocol";

pub use pacer::{Pacer, TokioPacer};

#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "client")]
pub use client::{
    ActionDelivery, ActionSent, BridgeClient, CallError, HealthCheck, PreparedAction,
    PreparedRequest, RequestDelivery, RequestSent, Timeouts,
};

#[cfg(feature = "sdk")]
pub mod sdk;

#[cfg(feature = "testing")]
pub mod testing;
