//! `armctl doctor --probe` against the real, installed Claude Code. It spends money (about
//! $0.02 on haiku), so it runs only when asked:
//!
//! ```sh
//! cargo test -p armctl --test probe_live -- --ignored --nocapture
//! ```
//!
//! The data folder is a fresh one under `$TMPDIR`, never the person's. With
//! `ARMAGEDDON_PROBE_RECORD=DIR` the evidence goes to `DIR` too, for
//! `crates/agents/tests/fixtures/probe/`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

fn slug(p: &std::path::Path) -> String {
    p.display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[test]
#[ignore = "runs the real claude and spends money"]
fn doctor_probe_live() {
    let tmp = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let data = std::fs::canonicalize(tmp.path()).unwrap().join("data");
    let armctl = env!("CARGO_BIN_EXE_armctl");
    let mut args = vec![
        "doctor".to_owned(),
        "--probe".into(),
        "--data-dir".into(),
        data.display().to_string(),
    ];
    if let Some(dir) = std::env::var_os("ARMAGEDDON_PROBE_RECORD") {
        args.extend([
            "--evidence".into(),
            PathBuf::from(dir).display().to_string(),
        ]);
    }
    let json_args: Vec<String> = args.iter().cloned().chain(["--json".into()]).collect();
    let out = Command::new(armctl).args(&json_args).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let report: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("no report ({e}); stderr: {stderr}"));

    println!(
        "claude: {}  model: {}",
        report["claude_version"], report["model"]
    );
    for c in report["checks"].as_array().unwrap() {
        let v = &c["verdict"];
        println!(
            "{:<9}{:<13}{}  ${:.4}  {:.0}s",
            v["status"].as_str().unwrap(),
            c["name"].as_str().unwrap(),
            v["why"].as_str().unwrap(),
            c["cost_usd"].as_f64().unwrap(),
            c["seconds"].as_f64().unwrap()
        );
        for n in v["notes"].as_array().into_iter().flatten() {
            println!("{:<22}{}", "", n.as_str().unwrap());
        }
    }
    println!("cleanup: {}", report["cleanup"]);
    println!(
        "total: ${:.4}  {:.0}s",
        report["cost_usd"].as_f64().unwrap(),
        report["seconds"].as_f64().unwrap()
    );

    // Nothing of the run is left: its folder, and every slug folder under its path.
    let home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".claude"));
    let prefix = slug(&data);
    let left: Vec<String> = std::fs::read_dir(home.join("projects"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&prefix))
        .collect();
    println!("slug folders under {prefix}*: {left:?}");
    assert!(left.is_empty(), "left behind: {left:?}");
    assert_eq!(report["cleanup"]["problems"], serde_json::json!([]));
    // Claude Code keeps per-folder state in ~/.claude.json, which the probe never writes:
    // nothing it did may have made Claude Code add one of its folders there.
    let state = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".claude.json");
    if let Ok(text) = std::fs::read_to_string(&state) {
        let v: Value = serde_json::from_str(&text).unwrap();
        let prefix = data.display().to_string();
        let ours: Vec<&String> = v["projects"]
            .as_object()
            .map(|m| m.keys().filter(|k| k.starts_with(&prefix)).collect())
            .unwrap_or_default();
        println!("~/.claude.json entries under the run: {ours:?}");
        assert!(
            ours.is_empty(),
            "Claude Code recorded the probe's folders: {ours:?}"
        );
    }
    assert_eq!(
        std::fs::read_dir(data.join("probe")).unwrap().count(),
        0,
        "the run folder is gone"
    );

    assert!(report["claude_version"].is_string());
    for c in report["checks"].as_array().unwrap() {
        let status = c["verdict"]["status"].as_str().unwrap();
        // The coder's reads are the person's call (plan §3.5); until it lands, the
        // sandbox check reports the read that gets through.
        if c["name"] == "sandbox" {
            assert_ne!(status, "untested", "{}", c["verdict"]["why"]);
        } else {
            assert_eq!(status, "pass", "{}: {}", c["name"], c["verdict"]["why"]);
        }
    }
}
