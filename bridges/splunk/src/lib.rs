//! An Armageddon bridge for Splunk (Bridge Protocol v1).

pub mod alerts;
pub mod bridge;
pub mod check;
pub mod client;
pub mod counts;
pub mod events;
pub mod requests;
pub mod scan;
pub mod settings;
pub mod spl;

pub use bridge::SplunkBridge;
