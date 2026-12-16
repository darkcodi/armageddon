//! `armctl status`: the daemon's version, start, folders and counts.

use std::process::ExitCode;

use armageddon_proto::local_api::status::GetStatus;
use serde_json::Value;

use crate::client::{Failure, Target, print_json, when};

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(flatten)]
    target: Target,
}

pub fn run(args: Args, before: &Target) -> ExitCode {
    let target = args.target.clone().or(before);
    match status(&target) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.report(),
    }
}

fn status(target: &Target) -> Result<(), Failure> {
    let (raw, _) = target.connect()?.call(&GetStatus {})?;
    if target.json {
        print_json(&raw);
        return Ok(());
    }
    for line in lines(&raw) {
        println!("{line}");
    }
    Ok(())
}

/// The states in the order they are shown: what needs a look after what is well.
const ORDER: &[&str] = &[
    "ok",
    "fresh",
    "degraded",
    "stale",
    "needs_settings",
    "error",
    "broken",
    "unreachable",
    "exited",
    "blocked",
    "starting",
    "stopped",
    "removing",
    "archived",
];

/// The plain form: a line each.
fn lines(s: &Value) -> Vec<String> {
    let text = |v: &Value| v.as_str().unwrap_or("?").to_owned();
    let counts = |v: &Value| -> String {
        let total = v["total"].as_u64();
        let mut names: Vec<&str> = ORDER.to_vec();
        names.extend(
            v.as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .filter(|k| *k != "total" && !ORDER.contains(k)),
        );
        let parts: Vec<String> = names
            .into_iter()
            .filter_map(|k| Some((k, v.get(k)?.as_u64()?)))
            .filter(|(_, n)| *n > 0)
            .map(|(k, n)| format!("{n} {}", k.replace('_', " ")))
            .collect();
        match (total, parts.is_empty()) {
            (Some(total), false) => format!("{total}: {}", parts.join(", ")),
            (Some(total), true) => total.to_string(),
            (None, false) => parts.join(", "),
            (None, true) => "0".to_owned(),
        }
    };
    vec![
        format!(
            "armageddond {}, running since {}",
            text(&s["daemon_version"]),
            when(&s["started_at"])
        ),
        format!("socket   {}", text(&s["socket"])),
        format!("port     {}", s["port"]),
        format!("data     {}", text(&s["data_dir"])),
        format!("bridges  {}", counts(&s["bridges"])),
        format!("scopes   {}", counts(&s["scopes"])),
        format!("events   {}", s["events"]),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn counts_name_only_what_isnt_zero() {
        let s = json!({"daemon_version": "0.1.0", "started_at": "2026-12-15T08:00:00Z",
                       "socket": "/s", "port": 47821, "data_dir": "/d", "events": 3,
                       "bridges": {"total": 2, "ok": 1, "needs_settings": 1, "stopped": 0},
                       "scopes": {"fresh": 0, "stale": 0}});
        let lines = super::lines(&s);
        assert_eq!(lines[4], "bridges  2: 1 ok, 1 needs settings");
        assert_eq!(lines[5], "scopes   0");
    }
}
