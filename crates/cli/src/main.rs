//! `armctl`, Armageddon's command line. Each group of commands is a module of its own; this
//! file only dispatches.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[macro_use]
mod out;

mod bridge;
mod bridges;
mod client;
mod coverage;
mod doctor;
mod events;
mod hook;
mod mcp;
mod scan;
mod service;
mod status;

#[derive(Debug, Parser)]
#[command(
    name = "armctl",
    version,
    about = "Armageddon's command line",
    after_help = "Exit codes: 0 done; 1 the daemon refused (code: message on stderr), or `service` couldn't do it; 69 no daemon answers."
)]
struct Cli {
    #[command(flatten)]
    target: client::Target,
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
    /// The daemon's version, folders and counts.
    Status(status::Args),
    /// The bridges, a line each.
    Bridges(bridges::Args),
    /// The events the daemon stored.
    Events(events::Args),
    /// Each scope's coverage: health, complete until, gaps.
    Coverage(coverage::Args),
    /// Ask a bridge to scan now.
    Scan(scan::Args),
    /// The daemon as your own service: install, uninstall, status.
    Service(service::Args),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let before = &cli.target;
    match cli.command {
        Command::Doctor(args) => doctor::run(args),
        Command::Bridge(args) => bridge::run(args),
        Command::Mcp(args) => mcp::run(args),
        Command::Hook(args) => hook::run(args),
        Command::Status(args) => status::run(args, before),
        Command::Bridges(args) => bridges::run(args, before),
        Command::Events(args) => events::run(args, before),
        Command::Coverage(args) => coverage::run(args, before),
        Command::Scan(args) => scan::run(args, before),
        Command::Service(args) => service::run(args, before),
    }
}
