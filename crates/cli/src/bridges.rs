//! `armctl bridges`: the bridges, a line each.

use std::process::ExitCode;

use armageddon_proto::local_api::bridges::ListBridges;
use serde_json::Value;

use crate::client::{Failure, Target, print_json};

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(flatten)]
    target: Target,
}

pub fn run(args: Args, before: &Target) -> ExitCode {
    let target = args.target.clone().or(before);
    match list(&target) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.report(),
    }
}

fn list(target: &Target) -> Result<(), Failure> {
    let (raw, _) = target.connect()?.call(&ListBridges {})?;
    if target.json {
        print_json(&raw);
        return Ok(());
    }
    let bridges = raw["bridges"].as_array().cloned().unwrap_or_default();
    if bridges.is_empty() {
        println!("no bridges");
    }
    for bridge in &bridges {
        println!("{}", line(bridge));
    }
    Ok(())
}

/// Id, state, name, and its scopes when any are stale or broken.
fn line(b: &Value) -> String {
    let text = |v: &Value| v.as_str().unwrap_or("?").to_owned();
    let mut line = format!(
        "{:<20} {:<15} {}",
        text(&b["id"]),
        text(&b["status"]["state"]).replace('_', " "),
        text(&b["name"])
    );
    let c = &b["coverage"];
    let (stale, broken) = (
        c["stale"].as_u64().unwrap_or(0),
        c["broken"].as_u64().unwrap_or(0),
    );
    if stale + broken > 0 {
        let fresh = c["fresh"].as_u64().unwrap_or(0);
        line.push_str(&format!(
            "  ({fresh} fresh, {stale} stale, {broken} broken)"
        ));
    }
    line
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_line_shows_coverage_only_when_something_is_behind() {
        let mut b = json!({"id": "slack", "name": "Slack", "status": {"state": "needs_settings"},
                           "coverage": {"fresh": 4, "stale": 0, "broken": 0, "archived": 0}});
        assert_eq!(
            super::line(&b),
            format!("{:<20} {:<15} Slack", "slack", "needs settings")
        );
        b["coverage"]["stale"] = json!(1);
        assert!(super::line(&b).ends_with("(4 fresh, 1 stale, 0 broken)"));
    }
}
