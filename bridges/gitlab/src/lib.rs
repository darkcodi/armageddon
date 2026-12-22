//! An Armageddon bridge for GitLab (Bridge Protocol v1).

pub mod actions;
pub mod bridge;
pub mod client;
pub mod events;
pub mod model;
pub mod requests;
pub mod scan;
pub mod settings;

pub use bridge::GitLabBridge;
