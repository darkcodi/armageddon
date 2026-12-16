//! I5: the app is a thin client. It depends on proto and the GPUI stack, never on
//! armageddon-core, and it runs no tokio (GPUI has its own executor).
//!
//! Checked on every target we ship (deny.toml's `targets`). With `--target all`, reqwest brings
//! tokio in for wasm only, which we don't build.

use std::process::Command;

const TARGETS: [&str; 4] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
];

const FORBIDDEN: [&str; 2] = ["armageddon-core", "tokio"];

/// The app's normal dependencies on `target`, one `name vX.Y.Z` per line.
fn tree(target: &str) -> Result<String, String> {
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
        .args(["--target", target, "--offline", "--locked"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .map_err(|e| format!("couldn't run cargo tree: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo tree --target {target} failed:\n{}",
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
    for target in TARGETS {
        let tree = tree(target).unwrap();
        assert!(
            tree.contains("gpui v0.3.0"),
            "{target}: the tree looks wrong:\n{tree}"
        );
        assert_eq!(offenders(&tree), Vec::<&str>::new(), "on {target}");
    }
}

#[test]
fn the_check_sees_a_forbidden_crate() {
    let tree = "armageddon v0.1.0 (/x)\ngpui v0.3.0\ntokio v1.54.2\ntokio-util v0.7.0\n";
    assert_eq!(offenders(tree), vec!["tokio v1.54.2"]);
}
