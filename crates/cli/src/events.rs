//! `armctl events search`: the events the daemon stored, newest first.

use std::process::ExitCode;

use armageddon_proto::local_api::events::SearchEvents;
use clap::Subcommand;
use serde_json::{Value, json};

use crate::client::{Failure, Target, one_line, params, print_json, when};

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Events whose text has these words; with none, the newest.
    Search {
        words: Vec<String>,
        #[arg(long)]
        bridge: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        /// An event kind: message.mention, …
        #[arg(long)]
        kind: Option<String>,
        /// At most this many.
        #[arg(long)]
        limit: Option<u32>,
        #[command(flatten)]
        target: Target,
    },
}

pub fn run(args: Args, before: &Target) -> ExitCode {
    let Command::Search {
        words,
        bridge,
        scope,
        kind,
        limit,
        target,
    } = args.command;
    let query = json!({"text": words.join(" "), "bridge": bridge, "scope": scope,
                       "kind": kind, "limit": limit});
    match search(&target.or(before), query) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.report(),
    }
}

fn search(target: &Target, query: Value) -> Result<(), Failure> {
    let query: SearchEvents = params(query)?;
    let (raw, _) = target.connect()?.call(&query)?;
    if target.json {
        print_json(&raw);
        return Ok(());
    }
    let events = raw["events"].as_array().cloned().unwrap_or_default();
    if events.is_empty() {
        println!("no events");
    }
    for event in &events {
        println!("{}", line(event));
    }
    if raw["more"] == true {
        println!("… more: narrow the search or raise --limit");
    }
    Ok(())
}

/// Time, bridge, kind, and the title or text, on one line.
fn line(stored: &Value) -> String {
    let e = &stored["event"];
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    let what = [&e["subject_title"], &e["text"]]
        .into_iter()
        .map(text)
        .find(|t| !t.is_empty())
        .unwrap_or_default();
    format!(
        "{}  {:<12} {:<22} {}",
        when(&e["occurred_at"]),
        text(&stored["bridge"]),
        text(&e["kind"]),
        one_line(&what, 100)
    )
}
