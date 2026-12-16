//! Fixture mode: `armageddon --fixture fixtures/app/NAME.json` draws a saved snapshot, with no
//! daemon, at the snapshot's own "now". Pictures of the app are taken this way.

use std::path::{Path, PathBuf};

use std::collections::HashMap;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::bridges::{LogPage, Settings};
use armageddon_proto::local_api::coverage::CoverageReport;
use armageddon_proto::local_api::proposals::Proposal;
use jiff::Timestamp;
use serde::Deserialize;

use crate::model::{self, Inbox, Snapshot, Workstream};

/// Why a fixture can't be drawn, in one line that says each thing once: the OS's error is in
/// the words, not a source after them, and a place is given only when there is one.
#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    #[error("{path}: {error}")]
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("{path}: {}{message}", at_prefix(.at.as_deref()))]
    Parse {
        path: PathBuf,
        /// The field at fault, when the JSON was read far enough to have one.
        at: Option<String>,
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
    /// What the daemon says, in the local API's own shapes: the store holds it.
    pub api: Api,
}

/// A fixture's daemon: its bridges and, for the bridges' pages, their coverage, settings and
/// logs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Api {
    pub bridges: Vec<Bridge>,
    /// The `coverage` answer for the 24 hours ending at the fixture's now.
    pub coverage: Option<CoverageReport>,
    /// Each bridge's `bridges.settings_get` answer.
    pub settings: HashMap<BridgeId, Settings>,
    /// Each bridge's `bridges.log` answer.
    pub logs: HashMap<BridgeId, LogPage>,
    /// The Inbox's proposals, each as `proposals.get` answers it.
    pub proposals: Vec<Proposal>,
}

/// A fixture file: the shell's parts as the shell has them, the daemon's as the API sends them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    now: Option<Timestamp>,
    #[serde(default)]
    inbox: Inbox,
    #[serde(default)]
    workstreams: Vec<Workstream>,
    #[serde(default)]
    bridges: Vec<Bridge>,
    #[serde(default)]
    coverage: Option<CoverageReport>,
    #[serde(default)]
    settings: HashMap<BridgeId, Settings>,
    #[serde(default)]
    logs: HashMap<BridgeId, LogPage>,
    #[serde(default)]
    proposals: Vec<Proposal>,
}

pub fn load(path: &Path) -> Result<Fixture, FixtureError> {
    let text = std::fs::read_to_string(path).map_err(|error| FixtureError::Read {
        path: path.to_owned(),
        error,
    })?;
    parse(&text, path)
}

pub fn parse(text: &str, path: &Path) -> Result<Fixture, FixtureError> {
    let de = &mut serde_json::Deserializer::from_str(text);
    let file: File = serde_path_to_error::deserialize(de).map_err(|e| {
        // The root reads as "." and a place serde couldn't follow as "?".
        let at = e.path().to_string();
        FixtureError::Parse {
            path: path.to_owned(),
            at: (!matches!(at.as_str(), "." | "?")).then_some(at),
            message: e.inner().to_string(),
        }
    })?;
    let now = file.now.ok_or_else(|| FixtureError::NoNow {
        path: path.to_owned(),
    })?;
    let snapshot = Snapshot {
        now: Some(now),
        inbox: file.inbox,
        workstreams: file.workstreams,
        bridges: file.bridges.iter().map(model::Bridge::from_api).collect(),
        offline: false,
    };
    Ok(Fixture {
        snapshot,
        now,
        api: Api {
            bridges: file.bridges,
            coverage: file.coverage,
            settings: file.settings,
            logs: file.logs,
            proposals: file.proposals,
        },
    })
}

fn at_prefix(at: Option<&str>) -> String {
    at.map(|at| format!("at {at}: ")).unwrap_or_default()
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
            Some("2 sources are behind")
        );
        let confluence = f
            .snapshot
            .bridges
            .iter()
            .find(|b| b.name == "Confluence")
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
    fn errors_say_each_thing_once_and_a_place_only_when_there_is_one() {
        let path = Path::new("x.json");
        let say = |text: &str| parse(text, path).unwrap_err().to_string();
        assert_eq!(
            say(r#"{"workstreams": [{"id": "a", "title": "A", "state": "sleeping"}]}"#),
            "x.json: at workstreams[0].state: unknown variant `sleeping`, expected one of \
             `needs_you`, `working`, `waiting`, `next`, `done` at line 1 column 62"
        );
        assert_eq!(
            say("{not json"),
            "x.json: key must be a string at line 1 column 2"
        );
        assert_eq!(say("{}"), "x.json: a fixture needs its \"now\"");
        assert!(say(r#"{"now": "2026-12-15T11:24:00Z", "extra": 1}"#).contains("extra"));
        let missing = load(Path::new("/nonexistent/x.json")).unwrap_err();
        assert_eq!(
            format!("{:#}", anyhow::Error::from(missing)),
            "/nonexistent/x.json: No such file or directory (os error 2)"
        );
    }
}
