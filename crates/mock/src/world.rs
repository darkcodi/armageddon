//! The world the mock plays: the scenario's happenings and objects, and what its actions have
//! added since, kept in the state folder's `mock/world.json` so a restart carries on.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use armageddon_proto::Timestamp;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::files;
use crate::scenario::{Item, ObjectDef, Story, later};

/// What persists of a world.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Saved {
    /// The scenario whose story this is ([`Scenario::id`](crate::Scenario::id)). Absent in a
    /// folder from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scenario: Option<String>,
    /// The scenario file it started from, in full; absent for a built-in one, and in a folder
    /// from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    /// The clock's time at the first start, when the story's now was set to it.
    started_at: Timestamp,
    /// How far every story time is moved: the first start's time less the story's now.
    shift_seconds: i64,
    /// Whether the first start's history is in the outbox.
    played: bool,
    /// The happenings the mock's actions made, in story time.
    #[serde(default)]
    added: Vec<Item>,
    /// Fields of objects the mock's actions changed, by ref.
    #[serde(default)]
    fields: BTreeMap<String, Map<String, Value>>,
}

pub(crate) struct World {
    path: PathBuf,
    saved: Saved,
}

fn path_in(state_dir: &Path) -> PathBuf {
    state_dir.join("mock").join("world.json")
}

/// A story a state folder holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Begun {
    /// When it first started.
    pub started_at: Timestamp,
    /// Its scenario ([`Scenario::id`](crate::Scenario::id)), when the folder says.
    pub scenario: Option<String>,
    /// The scenario file it started from, when it was a file's and the folder says.
    pub path: Option<PathBuf>,
    /// Where it is kept: the state folder's `mock/`.
    pub at: PathBuf,
}

/// The story in `state_dir`, if there is one.
pub fn story_in(state_dir: &Path) -> io::Result<Option<Begun>> {
    match std::fs::read(path_in(state_dir)) {
        Ok(bytes) => {
            let saved: Saved = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            Ok(Some(Begun {
                started_at: saved.started_at,
                scenario: saved.scenario,
                path: saved.path,
                at: state_dir.join("mock"),
            }))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Why `scenario` can't play where `begun` is, or `None` when it can: its story is the one
/// the folder holds.
pub fn another_story(begun: &Begun, scenario: &crate::Scenario) -> Option<String> {
    let theirs = begun.scenario.as_deref()?;
    refusal(theirs, begun.path.as_deref(), &scenario.0, &begun.at)
}

/// The words for a folder at `at` (its `mock/`) holding the story of `theirs`, started from the
/// file at `path` if it was a file's, where `story` would play.
fn refusal(theirs: &str, path: Option<&Path>, story: &Story, at: &Path) -> Option<String> {
    if theirs == story.id {
        return None;
    }
    if !theirs.starts_with("file:") {
        return Some(format!(
            "this state folder has the story of {theirs} at {}: play that scenario, or use a \
             fresh folder",
            at.display()
        ));
    }
    Some(match path {
        Some(path) if story.file.as_deref() == Some(path) => format!(
            "this state folder has the story of {} as it was when it started; the file has \
             changed since: use a fresh folder",
            path.display()
        ),
        Some(path) => format!(
            "this state folder has the story of a scenario file ({}) at {}: play that file, or \
             use a fresh folder",
            path.display(),
            at.display()
        ),
        None => format!(
            "this state folder has the story of a scenario file at {}: play that file, or use \
             a fresh folder",
            at.display()
        ),
    })
}

impl World {
    /// The world in `state_dir`, or a new one whose story's now is `now`.
    pub(crate) fn open(state_dir: &Path, story: &Story, now: Timestamp) -> io::Result<Self> {
        let path = path_in(state_dir);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let saved: Saved = serde_json::from_slice(&bytes).map_err(|e| {
                    io::Error::other(format!("{} can't be read: {e}", path.display()))
                })?;
                // Another scenario's story would push its events as this one's.
                if let Some(theirs) = &saved.scenario
                    && let Some(refused) = refusal(
                        theirs,
                        saved.path.as_deref(),
                        story,
                        &state_dir.join("mock"),
                    )
                {
                    return Err(io::Error::other(refused));
                }
                Ok(Self { path, saved })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let shift = now.as_jiff().duration_since(story.now.as_jiff());
                let world = Self {
                    path,
                    saved: Saved {
                        scenario: Some(story.id.clone()),
                        path: story.file.clone(),
                        started_at: now,
                        shift_seconds: shift.as_secs(),
                        played: false,
                        added: Vec::new(),
                        fields: BTreeMap::new(),
                    },
                };
                world.save()?;
                Ok(world)
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn save(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.saved).map_err(io::Error::other)?;
        files::write_durably(&self.path, &bytes)
    }

    fn shift(&self) -> SignedDuration {
        SignedDuration::from_secs(self.saved.shift_seconds)
    }

    /// A story time, played now.
    pub(crate) fn real(&self, story_time: Timestamp) -> Timestamp {
        later(story_time, self.shift())
    }

    /// A time played now, in the story.
    pub(crate) fn story(&self, real: Timestamp) -> Timestamp {
        later(real, -self.shift())
    }

    pub(crate) fn played(&self) -> bool {
        self.saved.played
    }

    pub(crate) fn set_played(&mut self) -> io::Result<()> {
        self.saved.played = true;
        self.save()
    }

    /// Every happening: the scenario's, then those added.
    pub(crate) fn items<'a>(&'a self, story: &'a Story) -> impl Iterator<Item = &'a Item> {
        story.events.iter().chain(&self.saved.added)
    }

    pub(crate) fn item<'a>(&'a self, story: &'a Story, id: &str) -> Option<&'a Item> {
        self.items(story).find(|i| i.id == id)
    }

    /// Adds a happening, durably.
    pub(crate) fn add(&mut self, item: Item) -> io::Result<()> {
        self.saved.added.push(item);
        self.save()
    }

    /// The object `r#ref` as it stands now: the scenario's, with what actions changed.
    pub(crate) fn object(&self, story: &Story, r#ref: &str) -> Option<ObjectDef> {
        let mut object = story.objects.get(r#ref)?.clone();
        // An object with no fields yet gets those the actions set.
        if let Some(changed) = self.saved.fields.get(r#ref)
            && let Value::Object(fields) = object
                .body
                .entry("fields")
                .or_insert_with(|| Value::Object(Map::new()))
        {
            fields.extend(changed.clone());
        }
        Some(object)
    }

    /// Sets one field of an object, durably.
    pub(crate) fn set_field(&mut self, r#ref: &str, name: &str, value: Value) -> io::Result<()> {
        self.saved
            .fields
            .entry(r#ref.to_owned())
            .or_default()
            .insert(name.to_owned(), value);
        self.save()
    }

    /// How many happenings the mock's actions have added: the next one's number.
    pub(crate) fn added(&self) -> usize {
        self.saved.added.len()
    }
}
