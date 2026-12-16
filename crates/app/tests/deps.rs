//! I5: the app is a thin client. It depends on proto and the GPUI stack, never on
//! armageddon-core, and it runs no tokio (GPUI has its own executor).
//!
//! Checked for the platform the test runs on: CI runs it on Linux and on macOS, so both OSes
//! we ship are checked on every run. Another `--target` would need that target's crates in the
//! package cache, which a cold CI runner hasn't downloaded, and `--offline` can't fetch them.

use std::process::Command;

const FORBIDDEN: [&str; 2] = ["armageddon-core", "tokio"];

/// The app's normal dependencies on this platform, one `name vX.Y.Z` per line.
fn tree() -> Result<String, String> {
    // `cargo tree` only reads Cargo.lock and the package cache (offline, locked): it takes no
    // build-directory lock, so it can't wait on the `cargo test` that runs it.
    let out = Command::new(env!("CARGO"))
        .args([
            "tree",
            "-p",
            "armageddon",
            "-e",
            "normal",
            "--prefix",
            "none",
        ])
        .args(["--offline", "--locked"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .map_err(|e| format!("couldn't run cargo tree: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo tree failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

fn offenders(tree: &str) -> Vec<&str> {
    tree.lines()
        .filter(|line| {
            FORBIDDEN
                .iter()
                .any(|name| line.split(' ').next() == Some(name))
        })
        .collect()
}

#[test]
fn the_app_links_neither_core_nor_tokio() {
    let tree = tree().unwrap();
    assert!(
        tree.contains("gpui v0.3.0"),
        "the tree looks wrong:\n{tree}"
    );
    assert_eq!(offenders(&tree), Vec::<&str>::new());
}

#[test]
fn the_check_sees_a_forbidden_crate() {
    let tree = "armageddon v0.1.0 (/x)\ngpui v0.3.0\ntokio v1.54.2\ntokio-util v0.7.0\n";
    assert_eq!(offenders(tree), vec!["tokio v1.54.2"]);
}
