//! `armctl mcp`: the MCP server Claude Code starts from `--mcp-config`. It relays stdio to
//! the run's endpoint in the daemon, which decides everything (agents' `mcp::relay`).

use std::io::{self, BufReader};
use std::path::PathBuf;
use std::process::ExitCode;

use armageddon_agents::mcp::{endpoint, relay};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The run's endpoint, which the daemon made.
    #[arg(long)]
    socket: PathBuf,
}

pub fn run(args: Args) -> ExitCode {
    let Some(secret) = std::env::var(endpoint::SECRET_ENV)
        .ok()
        .filter(|s| !s.is_empty())
    else {
        eprintln!("armctl mcp: no {} in the environment", endpoint::SECRET_ENV);
        return ExitCode::FAILURE;
    };
    let input = BufReader::new(io::stdin());
    match relay::connect(&args.socket, &secret, input, io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("armctl mcp: {e}");
            ExitCode::FAILURE
        }
    }
}
