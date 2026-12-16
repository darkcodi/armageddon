//! The pure parts of running a command-mode bridge (SPEC §7.2): the restart
//! schedule, the log and the environment. The daemon's supervisor does the rest.

pub mod backoff;
pub mod env;
pub mod level;
pub mod log;
