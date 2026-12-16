//! The only build scripting (plan §3.1): `cargo xtask <task>`.
//!
//! - `ci`: what CI runs on every OS. Formatting, clippy with warnings as errors, the tests, and
//!   cargo-deny's checks of the dependency graph (deny.toml).

use std::env;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("ci") => ci(),
        Some(other) => Err(format!("unknown task `{other}`\n\n{USAGE}")),
        None => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("xtask: {message}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "usage: cargo xtask <task>

tasks:
  ci    fmt check, clippy -D warnings, tests, cargo deny (what CI runs)";

fn ci() -> Result<(), String> {
    cargo(&["fmt", "--all", "--check"])?;
    cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])?;
    cargo(&["test", "--workspace", "--locked"])?;
    if !has_cargo_deny() {
        return Err(
            "cargo-deny isn't installed: cargo install cargo-deny --version 0.22.3 --locked"
                .to_owned(),
        );
    }
    cargo(&["deny", "--locked", "check"])
}

/// Runs `cargo` with `args` and fails unless it succeeds. Uses the `cargo` that runs xtask, so the
/// pinned toolchain is used throughout.
fn cargo(args: &[&str]) -> Result<(), String> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    eprintln!("xtask: cargo {}", args.join(" "));
    let status = Command::new(&cargo)
        .args(args)
        .status()
        .map_err(|e| format!("couldn't run {cargo}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`cargo {}` failed ({status})", args.join(" ")))
    }
}

fn has_cargo_deny() -> bool {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    Command::new(cargo)
        .args(["deny", "--version"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}
