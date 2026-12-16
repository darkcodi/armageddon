//! `armctl coverage`: each scope's health, how far it is complete, and its gaps.

use std::process::ExitCode;

use armageddon_proto::local_api::coverage::GetCoverage;
use serde_json::{Value, json};

use crate::client::{Failure, Target, params, print_json, when};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// One bridge's scopes.
    bridge: Option<String>,
    /// One scope of that bridge.
    scope: Option<String>,
    /// From this time (RFC 3339) [default: 24 hours ago]
    #[arg(long)]
    from: Option<String>,
    /// To this time [default: now]
    #[arg(long)]
    to: Option<String>,
    #[command(flatten)]
    target: Target,
}

pub fn run(args: Args, before: &Target) -> ExitCode {
    let target = args.target.clone().or(before);
    let query = json!({"bridge": args.bridge, "scope": args.scope,
                       "from": args.from, "to": args.to});
    match coverage(&target, query) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.report(),
    }
}

fn coverage(target: &Target, query: Value) -> Result<(), Failure> {
    let query: GetCoverage = params(query)?;
    let (raw, _) = target.connect()?.call(&query)?;
    if target.json {
        print_json(&raw);
        return Ok(());
    }
    let scopes = raw["scopes"].as_array().cloned().unwrap_or_default();
    if scopes.is_empty() {
        println!("no scopes");
    }
    for scope in &scopes {
        println!("{}", line(scope));
    }
    Ok(())
}

/// Bridge and scope, health, complete until, and the gaps.
fn line(s: &Value) -> String {
    let text = |v: &Value| v.as_str().unwrap_or("-").to_owned();
    let gaps: Vec<String> = s["gaps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|g| format!("{}–{}", when(&g["from"]), when(&g["to"])))
        .collect();
    let mut line = format!(
        "{:<12} {:<24} {:<7} complete until {}",
        text(&s["bridge"]),
        text(&s["scope"]),
        text(&s["health"]["state"]),
        when(&s["complete_until"])
    );
    if !gaps.is_empty() {
        line.push_str(&format!("  gaps {}", gaps.join(", ")));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn its_times_are_printed_to_the_second() {
        let scope = json!({"bridge": "slack", "scope": "dms", "health": {"state": "fresh"},
            "complete_until": "2026-12-15T11:24:00.701188066Z",
            "gaps": [{"from": "2026-12-15T09:00:00.5Z", "to": "2026-12-15T10:00:00.25Z"}]});
        let line = line(&scope);
        assert!(line.ends_with(
            "complete until 2026-12-15T11:24:00Z  gaps 2026-12-15T09:00:00Z–2026-12-15T10:00:00Z"
        ), "{line}");
    }
}
