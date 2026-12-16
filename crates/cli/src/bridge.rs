//! `armctl bridge`: the mock bridge, which plays a scenario from `fixtures/scenarios/` as a
//! real bridge would, for the app, the daemon and QA to work against.

use std::process::ExitCode;

use armageddon_bridge::sdk::{Env, Log, Sdk};
use armageddon_mock::{Mock, NAMES, Outcome, Scenario, StoryClock, queue, story_in};
use clap::Subcommand;

/// The exit code for what a restart can't mend (SPEC §7.2).
const EX_CONFIG: u8 = 78;

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the mock bridge, as the daemon runs a bridge: `ARMAGEDDON_*` say where.
    Mock {
        /// A built-in scenario's name, or a scenario file's path.
        #[arg(long, value_name = "NAME|PATH")]
        scenario: String,
        /// Play the story from this time rather than now: RFC 3339, or a time of the story's
        /// day (`11:24`). Only on a fresh state folder.
        #[arg(long, value_name = "TIME")]
        now: Option<String>,
        /// End every call of action KIND as SPEC says: `succeeded`, `failed:<code>[:<words>]`,
        /// `unknown[:<words>]` or `hold:<seconds>[:<then>]`.
        #[arg(long, value_name = "KIND=SPEC", value_parser = outcome_for_kind)]
        outcome: Vec<(String, Outcome)>,
    },
    /// Queue how the mock's next call of action KIND ends, as `--outcome`'s SPEC. KIND must be
    /// one the mock's scenario declares: one it doesn't is never called, and its outcome waits
    /// unused.
    MockNext {
        /// The mock's state folder: its `ARMAGEDDON_STATE_DIR`.
        #[arg(long, value_name = "DIR")]
        state_dir: std::path::PathBuf,
        kind: String,
        #[arg(value_parser = parse_outcome)]
        outcome: Outcome,
    },
}

fn parse_outcome(text: &str) -> Result<Outcome, String> {
    text.parse()
}

fn outcome_for_kind(text: &str) -> Result<(String, Outcome), String> {
    let (kind, outcome) = text
        .split_once('=')
        .ok_or_else(|| format!("{text}: KIND=SPEC, as message.reply=unknown"))?;
    Ok((kind.to_owned(), outcome.parse()?))
}

pub fn run(args: Args) -> ExitCode {
    match args.command {
        Command::Mock {
            scenario,
            now,
            outcome,
        } => mock(&scenario, now.as_deref(), outcome),
        Command::MockNext {
            state_dir,
            kind,
            outcome,
        } => match queue(&state_dir, &kind, &outcome) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("armctl: {kind}'s next outcome can't be queued: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

fn mock(scenario: &str, now: Option<&str>, outcomes: Vec<(String, Outcome)>) -> ExitCode {
    let log = Log::stderr();
    let refuse = |message: String| {
        log.error(message);
        ExitCode::from(EX_CONFIG)
    };
    let scenario = match Scenario::find(scenario) {
        Ok(scenario) => scenario,
        Err(e) => {
            return refuse(format!("{e} (built in: {})", NAMES.join(", ")));
        }
    };
    let env = match Env::from_process() {
        Ok(env) => env,
        Err(e) => return refuse(e.to_string()),
    };
    let clock = match now {
        None => None,
        Some(text) => {
            let at = match scenario.time(text) {
                Ok(at) => at,
                Err(e) => return refuse(format!("--now {e}")),
            };
            // On a story already played, the clock would go back to before what it holds.
            match story_in(&env.state_dir) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    return refuse(format!(
                        "--now needs a fresh state folder; this one has a story at {}",
                        env.state_dir.join("mock").display()
                    ));
                }
                Err(e) => return refuse(format!("the mock's state can't be read: {e}")),
            }
            Some(at)
        }
    };
    // An outcome for a kind nobody calls would never be used, and a check would pass for the
    // wrong reason.
    let declared: Vec<&str> = scenario
        .action_kinds()
        .filter(|k| *k != "test.echo")
        .collect();
    for (kind, _) in &outcomes {
        if !declared.contains(&kind.as_str()) {
            return refuse(format!(
                "--outcome {kind}: the scenario declares no such action; it has {}",
                declared.join(", ")
            ));
        }
    }
    let mut mock = Mock::new(scenario);
    for (kind, outcome) in outcomes {
        mock = mock.outcome(kind, outcome);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            log.error(format!("the runtime can't start: {e}"));
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async move {
        let sdk = Sdk::new(mock, env).log(log);
        match clock {
            Some(at) => sdk.clock(StoryClock::starting_at(at)).run().await,
            None => sdk.run().await,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Command,
    }

    #[test]
    fn outcomes_are_read_per_kind() {
        let cli = Cli::try_parse_from([
            "bridge",
            "mock",
            "--scenario",
            "slack",
            "--outcome",
            "message.reply=unknown:lost",
            "--outcome",
            "message.react=failed:rate_limited",
        ])
        .unwrap();
        let Command::Mock { outcome, .. } = cli.command else {
            panic!("not mock");
        };
        assert_eq!(outcome[0].0, "message.reply");
        assert_eq!(outcome[0].1.to_string(), "unknown:lost");
        assert_eq!(outcome[1].0, "message.react");
        for bad in ["message.reply", "message.reply=maybe"] {
            assert!(
                Cli::try_parse_from(["bridge", "mock", "--scenario", "slack", "--outcome", bad])
                    .is_err(),
                "{bad}"
            );
        }
    }
}
