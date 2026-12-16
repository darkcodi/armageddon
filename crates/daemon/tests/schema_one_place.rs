//! A bridge's schema is compiled in one place only, `schema/mod.rs`, with the linear-time pattern
//! engine (SPEC §8.1): no other file of the daemon builds a validator.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn only_schema_mod_rs_builds_a_validator() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    assert!(files.len() > 5, "{files:?}");
    for file in files {
        if file.ends_with("schema/mod.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for word in [
            "draft202012::",
            "jsonschema::options",
            "validator_for",
            "jsonschema::validate",
            "PatternOptions",
        ] {
            assert!(!text.contains(word), "{} uses {word}", file.display());
        }
    }
}
