//! `armctl`, Armageddon's command line. Each group of commands is a module of its own; this
//! file only dispatches.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod bridge;
mod doctor;
mod hook;
mod mcp;

#[derive(Debug, Parser)]
#[command(name = "armctl", version, about = "Armageddon's command line")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check that this machine can run Armageddon's agents.
    Doctor(doctor::Args),
    /// Run or steer the mock bridge.
    Bridge(bridge::Args),
    /// The MCP server Claude Code starts for an agent's run (it relays to the daemon).
    Mcp(mcp::Args),
    /// The PreToolUse hook of an agent's run.
    Hook(hook::Args),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Doctor(args) => doctor::run(args),
        Command::Bridge(args) => bridge::run(args),
        Command::Mcp(args) => mcp::run(args),
        Command::Hook(args) => hook::run(args),
    }
}
