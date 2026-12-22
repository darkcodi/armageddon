//! An Armageddon bridge for Slack (Bridge Protocol v1).
//!
//! It has no Slack token of its own: it runs `claude -p` with its own mod, which calls
//! the claude.ai Slack connector with no model turn. The bridge reads the connector's
//! raw tool results.

pub mod actions;
pub mod bridge;
pub mod claude;
pub mod events;
pub mod messages;
pub mod requests;
pub mod scan;
pub mod settings;
pub mod slack;

pub use bridge::SlackBridge;
