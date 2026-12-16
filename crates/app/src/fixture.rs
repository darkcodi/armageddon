//! Fixture mode: `armageddon --fixture fixtures/app/NAME.json` draws a saved snapshot, with no
//! daemon, at the snapshot's own "now". Pictures of the app are taken this way.

use std::path::{Path, PathBuf};

use jiff::Timestamp;

use crate::model::Snapshot;

#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    #[error("{path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}: at {at}: {message}")]
    Parse {
        path: PathBuf,
        at: String,
        message: String,
    },
    #[error("{path}: a fixture needs its \"now\"")]
    NoNow { path: PathBuf },
}

/// A snapshot and the instant it was taken at.
#[derive(Debug, Clone, PartialEq)]
pub struct Fixture {
    pub snapshot: Snapshot,
    pub now: Timestamp,
}

pub fn load(path: &Path) -> Result<Fixture, FixtureError> {
    let text = std::fs::read_to_string(path).map_err(|source| FixtureError::Read {
        path: path.to_owned(),
        source,
    })?;
    parse(&text, path)
}

pub fn parse(text: &str, path: &Path) -> Result<Fixture, FixtureError> {
    let de = &mut serde_json::Deserializer::from_str(text);
    let snapshot: Snapshot =
        serde_path_to_error::deserialize(de).map_err(|e| FixtureError::Parse {
            path: path.to_owned(),
            at: e.path().to_string(),
            message: e.inner().to_string(),
        })?;
    let now = snapshot.now.ok_or_else(|| FixtureError::NoNow {
        path: path.to_owned(),
    })?;
    Ok(Fixture { snapshot, now })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BridgeHealth, WorkstreamState};

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app")
    }

    #[test]
    fn the_inbox_fixture_is_the_frames_sidebar() {
        let f = load(&fixtures().join("inbox.json")).unwrap();
        assert_eq!(f.now, "2026-12-15T11:24:00Z".parse::<Timestamp>().unwrap());
        assert_eq!(f.snapshot.inbox.needs_you, 8);
        let ws: Vec<_> = f
            .snapshot
            .workstreams
            .iter()
            .map(|w| (w.state, w.title.as_str()))
            .collect();
        use WorkstreamState::*;
        assert_eq!(
            ws,
            [
                (NeedsYou, "PAY-42 Refund rounding"),
                (NeedsYou, "Review: pay/api!118 retry budget"),
                (NeedsYou, "Checkout latency after v2.31.0"),
                (Working, "Billing: move to minor units"),
                (Waiting, "OPS-7 Rotate staging certificates"),
                (Next, "PAY-57 Refund webhook retries"),
            ]
        );
        assert_eq!(
            f.snapshot.health_line().as_deref(),
            Some("GitLab and Splunk are behind")
        );
        let confluence = f
            .snapshot
            .bridges
            .iter()
            .find(|b| b.name == "confluence")
            .unwrap();
        assert_eq!(confluence.health, BridgeHealth::NeedsSettings);
    }

    #[test]
    fn the_bridges_empty_fixture_has_no_bridges() {
        let f = load(&fixtures().join("bridges-empty.json")).unwrap();
        assert!(f.snapshot.bridges.is_empty());
        assert_eq!(f.snapshot.health_line(), None);
    }

    #[test]
    fn every_fixture_loads() {
        let mut count = 0;
        for entry in std::fs::read_dir(fixtures()).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "json") {
                load(&path).unwrap_or_else(|e| panic!("{e}"));
                count += 1;
            }
        }
        assert!(count >= 2);
    }

    #[test]
    fn errors_say_where() {
        let path = Path::new("x.json");
        let bad = r#"{"now": "2026-12-15T11:24:00Z", "workstreams": [{"id": "a", "title": "A", "state": "sleeping"}]}"#;
        let message = parse(bad, path).unwrap_err().to_string();
        assert!(
            message.starts_with("x.json: at workstreams[0].state: unknown variant `sleeping`"),
            "{message}"
        );
        let message = parse("{}", path).unwrap_err().to_string();
        assert_eq!(message, "x.json: a fixture needs its \"now\"");
        let message = load(Path::new("/nonexistent/x.json"))
            .unwrap_err()
            .to_string();
        assert!(message.starts_with("/nonexistent/x.json: "), "{message}");
    }
}
