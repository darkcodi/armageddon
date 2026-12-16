//! `armctl scan`: asks a bridge to scan now; prints the request's id.

use std::process::ExitCode;

use armageddon_proto::local_api::bridges::ScanNow;
use serde_json::{Value, json};

use crate::client::{Failure, Target, params, print_json};

#[derive(Debug, clap::Args)]
pub struct Args {
    bridge: String,
    /// Only these scopes [default: all of them]
    scopes: Vec<String>,
    #[command(flatten)]
    target: Target,
}

pub fn run(args: Args, before: &Target) -> ExitCode {
    let target = args.target.clone().or(before);
    let query = json!({"id": args.bridge, "scopes": args.scopes});
    match scan(&target, query) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.report(),
    }
}

fn scan(target: &Target, query: Value) -> Result<(), Failure> {
    let query: ScanNow = params(query)?;
    let (raw, started) = target.connect()?.call(&query)?;
    if target.json {
        print_json(&raw);
    } else {
        println!("{}", started.request_id.as_str());
    }
    Ok(())
}
