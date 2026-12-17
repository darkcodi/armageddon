//! The Claude Code implementation of both traits (plan §3.5).

pub mod argv;
pub mod env;
pub(crate) mod group;
pub mod inference;
pub mod leftovers;
pub mod session;
pub(crate) mod strays;
pub mod wire;

pub use argv::{LaunchSpec, Start};
pub use inference::ClaudeInference;
pub use session::ClaudeRuntime;
