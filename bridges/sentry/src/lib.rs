//! An Armageddon bridge for Sentry (Bridge Protocol v1).

pub mod actions;
pub mod bridge;
pub mod client;
pub mod events;
pub mod model;
pub mod requests;
pub mod scan;
pub mod settings;
pub mod trace;

pub use bridge::SentryBridge;
