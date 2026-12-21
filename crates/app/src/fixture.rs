//! Fixture mode: `armageddon --fixture fixtures/app/NAME.json` draws a saved snapshot, with no
//! daemon, at the snapshot's own "now". Pictures of the app are taken this way.

use std::path::{Path, PathBuf};

use std::collections::HashMap;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::Inbox;
use armageddon_proto::local_api::bridges::{LogPage, Settings};
use armageddon_proto::local_api::coverage::CoverageReport;
use armageddon_proto::local_api::proposals::Proposal;
use armageddon_proto::local_api::workstreams::WorkstreamList;
use jiff::Timestamp;
use serde::Deserialize;

use crate::model::{self, Snapshot, Workstream};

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
    /// The `inbox` topic's snapshot; none draws the Inbox loading.
    pub inbox: Option<Inbox>,
    /// The `workstreams` topic's snapshot.
    pub workstreams: Option<WorkstreamList>,
}

/// A fixture file: the shell's parts as the shell has them, the daemon's as the API sends them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    now: Option<Timestamp>,
    #[serde(default)]
    inbox: Option<Inbox>,
    #[serde(default)]
    workstreams: Option<WorkstreamList>,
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
        inbox: model::Inbox {
            needs_you: file.inbox.as_ref().map_or(0, |i| i.summary.needs_you),
        },
        workstreams: file
            .workstreams
            .as_ref()
            .map(|list| Workstream::sidebar(&list.workstreams))
            .unwrap_or_default(),
        bridges: file.bridges.iter().map(model::Bridge::from_api).collect(),
        offline: false,
        behind: file.inbox.as_ref().map(|inbox| {
            crate::inbox::words::sources_behind_named(&inbox.summary.behind, &file.bridges)
        }),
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
            inbox: file.inbox,
            workstreams: file.workstreams,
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

    /// The frames' sidebar, as the local API's story has it: 8 needing you, the Splunk ask
    /// among them, Checkout first with its two, and no PAY-57 workstream yet (it is a
    /// suggestion).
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
                (NeedsYou, "Checkout latency after v2.31.0"),
                (NeedsYou, "Review: pay/api!118 retry budget"),
                (Working, "Billing: move to minor units"),
                (Waiting, "OPS-7 Rotate staging certificates"),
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

    fn golden(topic: &str) -> serde_json::Value {
        let path = fixtures().join(format!("../local_api/topics/{topic}.json"));
        let golden: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        golden["response"]["result"]["snapshot"].clone()
    }

    /// The Inbox's fixtures tell the local API's story: their `inbox` and `workstreams` are its
    /// examples, and each row is the brief of the proposal its card shows.
    #[test]
    fn the_inbox_fixtures_are_the_local_apis() {
        for name in ["cards.json", "card-states.json", "inbox.json"] {
            let f = load(&fixtures().join(name)).unwrap();
            assert_eq!(
                serde_json::to_value(f.api.inbox.as_ref().unwrap()).unwrap(),
                golden("inbox"),
                "{name}"
            );
            assert_eq!(
                serde_json::to_value(f.api.workstreams.as_ref().unwrap()).unwrap(),
                golden("workstreams"),
                "{name}"
            );
        }
        let cards = load(&fixtures().join("cards.json")).unwrap();
        for row in &cards.api.inbox.unwrap().rows {
            let proposal = cards
                .api
                .proposals
                .iter()
                .find(|p| p.brief.id == row.id)
                .unwrap_or_else(|| panic!("{} has no card", row.id));
            assert_eq!(&proposal.brief, row, "{}", row.id);
        }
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
            say(r#"{"workstreams": {"workstreams": [{"state": "sleeping"}]}}"#),
            "x.json: at workstreams.workstreams[0].state: unknown variant `sleeping`, expected \
             one of `next`, `doing`, `waiting`, `done`, `archived` at line 1 column 53"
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
