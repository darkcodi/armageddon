//! `armctl`, Armageddon's command line. Each group of commands is a module of its own; this
//! file only dispatches.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod bridge;
mod doctor;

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
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Doctor(args) => doctor::run(args),
        Command::Bridge(args) => bridge::run(args),
    }
}
