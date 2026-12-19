//! The app and the mock draw every source and person the same: same display name, monogram,
//! initials and colour. The mock's code is included as it is.

#[allow(
    dead_code,
    clippy::all,
    reason = "the mock's own code, checked as it is"
)]
#[path = "../../../docs/design/mock/identity.rs"]
#[rustfmt::skip] // The mock's file, in the mock's own style.
mod mock;

use std::path::{Path, PathBuf};

use armageddon::identity;

type Names = (Vec<String>, Vec<String>);

/// The names the mock's pages and the app's fixtures use: `@src(name …)` and `@av(handle …)` in
/// the pages, `"name"` of bridges and `"handle"` of people in the fixtures.
fn names() -> Result<Names, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let (mut sources, mut people) = (Vec::new(), Vec::new());
    for path in files(&root.join("docs/design/mock/src"), "html")? {
        let text = read(&path)?;
        for (marker, out) in [("@src(", &mut sources), ("@av(", &mut people)] {
            for rest in text.split(marker).skip(1) {
                let name = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || "-_".contains(*c));
                out.push(name.collect());
            }
        }
    }
    for path in files(&root.join("fixtures/app"), "json")? {
        let value: serde_json::Value =
            serde_json::from_str(&read(&path)?).map_err(|e| format!("{}: {e}", path.display()))?;
        collect(&value, &mut sources, &mut people);
    }
    for list in [&mut sources, &mut people] {
        list.sort();
        list.dedup();
        list.retain(|n| !n.is_empty());
    }
    Ok((sources, people))
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every file under `dir` with extension `ext`, sorted.
fn files(dir: &Path, ext: &str) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            found.extend(files(&path, ext)?);
        } else if path.extension().is_some_and(|e| e == ext) {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

fn collect(value: &serde_json::Value, sources: &mut Vec<String>, people: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, v) in map {
                match (key.as_str(), v.as_str()) {
                    ("bridges", _) => {
                        for b in v.as_array().into_iter().flatten() {
                            if let Some(name) = b.get("name").and_then(|n| n.as_str()) {
                                sources.push(name.to_string());
                            }
                        }
                    }
                    ("handle", Some(h)) => people.push(h.to_string()),
                    _ => collect(v, sources, people),
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|v| collect(v, sources, people)),
        _ => {}
    }
}

#[test]
fn the_app_draws_every_source_as_the_mock_does() {
    let (sources, _) = names().unwrap();
    assert!(sources.len() >= 5, "too few sources found: {sources:?}");
    for name in &sources {
        let (display, mono) = mock::source_names(name);
        assert_eq!(identity::source_display_name(&display), display, "{name}");
        assert_eq!(identity::monogram(&display), mono, "{name}");
        assert_eq!(
            identity::source_colour(name),
            mock::source_colour(name) as usize,
            "{name}"
        );
    }
}

#[test]
fn the_app_draws_every_person_as_the_mock_does() {
    let (_, people) = names().unwrap();
    assert!(people.len() >= 5, "too few people found: {people:?}");
    for handle in &people {
        let (full, initials) = mock::person(handle);
        assert_eq!(identity::initials(&full), initials, "{handle}");
        assert_eq!(
            identity::person_colour(handle),
            mock::person_colour(handle) as usize,
            "{handle}"
        );
    }
}
