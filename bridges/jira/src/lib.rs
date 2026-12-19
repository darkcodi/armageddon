//! An Armageddon bridge for Jira Cloud (Bridge Protocol v1).

pub mod actions;
pub mod adf;
pub mod bridge;
pub mod client;
pub mod events;
pub mod model;
pub mod refs;
pub mod requests;
pub mod scan;
pub mod settings;

pub use bridge::JiraBridge;
