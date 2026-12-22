//! Settings and secrets (SPEC §9.2, §9.3, §14), kept by the bridge.
//!
//! On disk, in the state folder, each file owner-only (`0600`):
//! - `settings.json`: `{"revision": N, "values": {…}}`, replaced whole and synced, so a revision
//!   survives a restart and is never half-written;
//! - `secrets.json` ([`FileSecrets`]): `{name: value}`, the secrets the daemon forwarded once and
//!   forgot (§9.3). A bridge can keep them elsewhere, such as the OS keyring, with a
//!   [`SecretStore`] of its own.
//!
//! A `PUT` writes the secrets first, then the settings with the next revision. A crash between
//! the two leaves the new secrets under the old revision, which the daemon's next `PUT` mends.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use armageddon_proto::error::Problem;
use armageddon_proto::ids::{Name, Revision};
use armageddon_proto::settings::{
    SettingKind, SettingNode, SettingsSchema, StringFormat, StringSetting,
};
use armageddon_proto::{Secret, SettingsGet, SettingsPut};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::bridge::Starting;
use super::fsutil::write_durably;

/// The settings a bridge works with: the values the person set, with the schema's defaults for
/// the rest, and the secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    revision: Revision,
    values: Map<String, Value>,
    pub(crate) secrets: BTreeMap<String, Secret>,
}

impl Settings {
    /// Provision a new managed bridge before it starts. The same lock, revision
    /// checks and secret separation apply as for a settings PUT. Existing state
    /// is never replaced, even if the caller knows its current revision.
    pub fn initialize(
        dir: &Path,
        schema: &Value,
        secrets: impl SecretStore,
        put: SettingsPut,
        validate: impl FnOnce(&Settings) -> Vec<Problem>,
    ) -> io::Result<()> {
        super::fsutil::ensure_dir(dir)?;
        let _lock = super::lock::StateLock::take(dir)
            .map_err(|_| io::Error::other("Cannot lock bridge state"))?;
        let store = SettingsStore::open(dir, Some(schema), Box::new(secrets))?;
        if !store.fresh {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        store.put(put, validate).map(|_| ()).map_err(|e| match e {
            PutError::Io(e) => e,
            _ => io::Error::other("Invalid starting settings"),
        })
    }

    pub fn revision(&self) -> &Revision {
        &self.revision
    }

    /// Every value, defaults included.
    pub fn values(&self) -> &Map<String, Value> {
        &self.values
    }

    /// The value of `name` as `T`: `None` when it is unset with no default, or isn't a `T`.
    pub fn value<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        self.values
            .get(name)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// The secret `name`, if it has a value.
    pub fn secret(&self, name: &str) -> Option<&Secret> {
        self.secrets.get(name)
    }
}

/// Where a bridge keeps its secrets. Each call is one step: after `apply` returns, the change
/// is durable.
pub trait SecretStore: Send + Sync + 'static {
    /// Every secret that has a value.
    fn all(&self) -> io::Result<BTreeMap<String, Secret>>;
    /// Sets (`Some`) or clears (`None`) each named secret, together.
    fn apply(&self, changes: &BTreeMap<String, Option<Secret>>) -> io::Result<()>;
}

/// Secrets in `secrets.json` in the state folder, owner-only.
#[derive(Debug)]
pub struct FileSecrets {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileSecrets {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("secrets.json"),
            lock: Mutex::new(()),
        }
    }

    fn read(&self) -> io::Result<BTreeMap<String, String>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                // serde_json's error names a position, never the text.
                io::Error::new(io::ErrorKind::InvalidData, format!("secrets.json: {e}"))
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e),
        }
    }
}

impl SecretStore for FileSecrets {
    fn all(&self) -> io::Result<BTreeMap<String, Secret>> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(self
            .read()?
            .into_iter()
            .map(|(name, value)| (name, Secret::new(value)))
            .collect())
    }

    fn apply(&self, changes: &BTreeMap<String, Option<Secret>>) -> io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut secrets = self.read()?;
        for (name, value) in changes {
            match value {
                Some(value) => secrets.insert(name.clone(), value.expose().to_owned()),
                None => secrets.remove(name),
            };
        }
        let bytes = serde_json::to_vec(&secrets).map_err(io::Error::other)?;
        write_durably(&self.path, &bytes)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    revision: u64,
    #[serde(default)]
    values: Map<String, Value>,
}

/// Why a `PUT` changed nothing.
#[derive(Debug)]
pub(crate) enum PutError {
    /// `base_revision` isn't the current one: `409`.
    Conflict {
        current: Revision,
    },
    /// `422 invalid_settings`.
    Invalid(Vec<Problem>),
    Io(io::Error),
}

pub(crate) struct SettingsStore {
    path: PathBuf,
    schema: Option<SettingsSchema>,
    secret_names: BTreeSet<String>,
    secrets: Box<dyn SecretStore>,
    stored: Mutex<Stored>,
    /// No settings.json was there when it opened.
    fresh: bool,
}

impl std::fmt::Debug for SettingsStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl SettingsStore {
    /// Reads `settings.json` from `state_dir`; a missing file is revision `r0` with no values.
    pub(crate) fn open(
        state_dir: &Path,
        schema: Option<&Value>,
        secrets: Box<dyn SecretStore>,
    ) -> io::Result<Self> {
        let path = state_dir.join("settings.json");
        let (mut stored, fresh): (Stored, bool) = match std::fs::read(&path) {
            Ok(bytes) => (
                serde_json::from_slice(&bytes).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("settings.json: {e}"))
                })?,
                false,
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Stored::default(), true),
            Err(e) => return Err(e),
        };
        let schema = schema.map(SettingsSchema::read);
        if let Some(schema) = &schema {
            // A file written before secrets were refused at every depth may still hold one.
            take_secrets(&schema.root, &mut stored.values, "", &mut Vec::new());
        }
        let secret_names = schema
            .as_ref()
            .map(|s| s.secret_paths().into_iter().collect())
            .unwrap_or_default();
        Ok(Self {
            path,
            schema,
            secret_names,
            secrets,
            stored: Mutex::new(stored),
            fresh,
        })
    }

    /// Writes the bridge's starting settings when the folder had none, as a `PUT` would, at
    /// their own revision. A folder that has settings keeps them.
    pub(crate) fn start_with(
        &self,
        starting: &Starting,
        validate: impl FnOnce(&Settings) -> Vec<Problem>,
    ) -> Result<(), PutError> {
        if !self.fresh {
            return Ok(());
        }
        let mut problems = Vec::new();
        let mut name = |text: &str, under: &str| match Name::try_from(text) {
            Ok(name) => Some(name),
            Err(e) => {
                problems.push(Problem::new(format!("{under}{text}"), e.to_string()));
                None
            }
        };
        let values = starting
            .values
            .iter()
            .filter_map(|(n, v)| Some((name(n, "")?, v.clone())))
            .collect();
        let secrets = starting
            .secrets
            .iter()
            .filter_map(|(n, v)| Some((name(n, "secrets.")?, Some(v.clone()))))
            .collect();
        if !problems.is_empty() {
            return Err(PutError::Invalid(problems));
        }
        let put = SettingsPut {
            base_revision: revision(0),
            values,
            secrets,
        };
        self.put_at(put, validate, Some(starting.revision))
            .map(drop)
    }

    fn lock(&self) -> MutexGuard<'_, Stored> {
        self.stored.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `GET /v1/settings`: the values as set, and the names of the secrets that have a value.
    /// Never a secret's value.
    pub(crate) fn get(&self) -> io::Result<SettingsGet> {
        let stored = self.lock();
        // What is stored holds no secret: a PUT refuses one, and `open` drops any an older
        // settings.json held.
        let values = stored
            .values
            .iter()
            .filter_map(|(name, value)| Some((Name::try_from(name.as_str()).ok()?, value.clone())))
            .collect();
        let secrets_set = self
            .secrets
            .all()?
            .into_keys()
            .filter_map(|name| Name::try_from(name).ok())
            .collect();
        Ok(SettingsGet {
            revision: revision(stored.revision),
            values,
            secrets_set,
        })
    }

    /// The settings as they stand, for the bridge's hooks.
    pub(crate) fn current(&self) -> io::Result<Settings> {
        let stored = self.lock();
        Ok(self.settings(stored.revision, &stored.values, self.secrets.all()?))
    }

    fn settings(
        &self,
        number: u64,
        values: &Map<String, Value>,
        secrets: BTreeMap<String, Secret>,
    ) -> Settings {
        let mut values = values.clone();
        if let Some(schema) = &self.schema {
            fill_defaults(&schema.root, &mut values);
        }
        Settings {
            revision: revision(number),
            values,
            secrets,
        }
    }

    /// `PUT /v1/settings`: checks the revision and the values, then stores both. Returns the
    /// settings before and after. Blocks on the disk.
    pub(crate) fn put(
        &self,
        put: SettingsPut,
        validate: impl FnOnce(&Settings) -> Vec<Problem>,
    ) -> Result<(Settings, Settings), PutError> {
        self.put_at(put, validate, None)
    }

    /// A `PUT`, to revision `at` when given, else the next one.
    fn put_at(
        &self,
        put: SettingsPut,
        validate: impl FnOnce(&Settings) -> Vec<Problem>,
        at: Option<u64>,
    ) -> Result<(Settings, Settings), PutError> {
        let mut stored = self.lock();
        let current = revision(stored.revision);
        if put.base_revision != current {
            return Err(PutError::Conflict { current });
        }

        let mut problems = Vec::new();
        let mut values: Map<String, Value> = put
            .values
            .into_iter()
            .map(|(name, value)| (String::from(name), value))
            .collect();
        if let Some(schema) = &self.schema {
            let mut taken = Vec::new();
            take_secrets(&schema.root, &mut values, "", &mut taken);
            for path in taken {
                problems.push(Problem::new(
                    path,
                    "a secret is set through secrets, never values",
                ));
            }
        }
        let changes: BTreeMap<String, Option<Secret>> = put
            .secrets
            .into_iter()
            .map(|(name, value)| (String::from(name), value))
            .collect();
        for name in changes.keys().filter(|n| !self.secret_names.contains(*n)) {
            problems.push(Problem::new(
                format!("secrets.{name}"),
                "this bridge has no secret setting by that name",
            ));
        }
        if !problems.is_empty() {
            return Err(PutError::Invalid(problems));
        }

        let old_secrets = self.secrets.all().map_err(PutError::Io)?;
        let mut new_secrets = old_secrets.clone();
        for (name, value) in &changes {
            match value {
                Some(value) => new_secrets.insert(name.clone(), value.clone()),
                None => new_secrets.remove(name),
            };
        }
        let old = self.settings(stored.revision, &stored.values, old_secrets);
        let next = at.unwrap_or(stored.revision + 1);
        let new = self.settings(next, &values, new_secrets);
        let problems = validate(&new);
        if !problems.is_empty() {
            return Err(PutError::Invalid(problems));
        }

        if !changes.is_empty() {
            self.secrets.apply(&changes).map_err(PutError::Io)?;
        }
        let next_stored = Stored {
            revision: next,
            values,
        };
        let bytes =
            serde_json::to_vec(&next_stored).map_err(|e| PutError::Io(io::Error::other(e)))?;
        write_durably(&self.path, &bytes).map_err(PutError::Io)?;
        *stored = next_stored;
        Ok((old, new))
    }
}

fn revision(number: u64) -> Revision {
    #[allow(clippy::expect_used)] // `r` and digits is always a valid revision.
    Revision::try_from(format!("r{number}")).expect("r<digits> is a revision")
}

/// Fills each property the person left out with the schema's `default`, nested objects too.
/// Removes every secret from `values`, at any depth (`auth.token` in a group), and adds the
/// dotted path of each one found to `taken`.
fn take_secrets(
    node: &SettingNode,
    values: &mut Map<String, Value>,
    prefix: &str,
    taken: &mut Vec<String>,
) {
    let SettingKind::Object { properties } = &node.kind else {
        return;
    };
    for property in properties {
        let path = if prefix.is_empty() {
            property.name.clone()
        } else {
            format!("{prefix}.{}", property.name)
        };
        if is_secret(&property.node) {
            if values.remove(&property.name).is_some() {
                taken.push(path);
            }
        } else if let Some(Value::Object(inner)) = values.get_mut(&property.name) {
            take_secrets(&property.node, inner, &path, taken);
        }
    }
}

fn is_secret(node: &SettingNode) -> bool {
    matches!(
        node.kind,
        SettingKind::String(StringSetting {
            format: StringFormat::Secret,
            ..
        })
    )
}

/// Fills in the schema's default for each value not set, at any depth. Never a secret's: a
/// secret is never among the values.
fn fill_defaults(node: &SettingNode, values: &mut Map<String, Value>) {
    let SettingKind::Object { properties } = &node.kind else {
        return;
    };
    for property in properties {
        if is_secret(&property.node) {
            continue;
        }
        match values.get_mut(&property.name) {
            Some(Value::Object(inner)) => fill_defaults(&property.node, inner),
            Some(_) => {}
            None => {
                if let Some(default) = &property.node.default {
                    values.insert(property.name.clone(), default.clone());
                } else if matches!(property.node.kind, SettingKind::Object { .. }) {
                    let mut inner = Map::new();
                    fill_defaults(&property.node, &mut inner);
                    if !inner.is_empty() {
                        values.insert(property.name.clone(), Value::Object(inner));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "api_token": {"type": "string", "format": "secret"},
                "room": {"type": "string"},
                "interval_minutes": {"type": "integer", "default": 5}
            }
        })
    }

    fn store(dir: &Path) -> SettingsStore {
        SettingsStore::open(dir, Some(&schema()), Box::new(FileSecrets::new(dir))).unwrap()
    }

    fn put(base: &str, values: Value, secrets: Value) -> SettingsPut {
        serde_json::from_value(json!({"base_revision": base, "values": values, "secrets": secrets}))
            .unwrap()
    }

    #[test]
    fn initial_settings_are_validated_and_never_replace_an_existing_store() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let init = |revision, room| {
            Settings::initialize(
                dir,
                &schema(),
                FileSecrets::new(dir),
                put(
                    revision,
                    json!({"room":room}),
                    json!({"api_token":"synthetic"}),
                ),
                |s| {
                    if s.values()["room"] == "bad" {
                        vec![Problem::new("room", "invalid")]
                    } else {
                        vec![]
                    }
                },
            )
        };
        assert!(init("r0", "bad").is_err());
        assert!(!dir.join("settings.json").exists());
        assert!(!dir.join("secrets.json").exists());
        init("r0", "ops").unwrap();
        assert!(init("r1", "other").is_err());
        let settings = store(dir).current().unwrap();
        assert_eq!(settings.values()["room"], "ops");
        assert_eq!(settings.secret("api_token").unwrap().expose(), "synthetic");
    }

    #[test]
    fn a_put_survives_a_restart_and_a_get_never_returns_a_secret() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = store(dir.path());
            assert_eq!(store.get().unwrap().revision, "r0");
            let (old, new) = store
                .put(
                    put(
                        "r0",
                        json!({"room": "ops"}),
                        json!({"api_token": "xoxp-secret"}),
                    ),
                    |_| vec![],
                )
                .unwrap();
            assert_eq!(old.revision(), "r0");
            assert_eq!(new.revision(), "r1");
            assert_eq!(new.secret("api_token").unwrap().expose(), "xoxp-secret");
            assert_eq!(new.value::<u32>("interval_minutes"), Some(5));
        }
        let store = store(dir.path());
        let get = store.get().unwrap();
        assert_eq!(get.revision, "r1");
        let shown = serde_json::to_string(&get).unwrap();
        assert!(!shown.contains("xoxp-secret"), "{shown}");
        assert_eq!(get.secrets_set, ["api_token"]);
        assert_eq!(get.values.len(), 1);
        let current = store.current().unwrap();
        assert_eq!(current.value::<String>("room").as_deref(), Some("ops"));
        assert!(!format!("{current:?}").contains("xoxp-secret"));
        for file in ["settings.json", "secrets.json"] {
            let mode = std::fs::metadata(dir.path().join(file))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{file}");
        }
    }

    fn starting(values: Value, secrets: &[(&str, &str)]) -> Starting {
        Starting {
            revision: 17,
            values: values.as_object().unwrap().clone(),
            secrets: secrets
                .iter()
                .map(|(n, v)| ((*n).to_owned(), Secret::new(*v)))
                .collect(),
        }
    }

    #[test]
    fn the_starting_settings_are_written_once_at_their_revision() {
        let dir = tempfile::tempdir().unwrap();
        let start = starting(json!({"room": "ops"}), &[("api_token", "mock-token")]);
        store(dir.path()).start_with(&start, |_| vec![]).unwrap();
        let store_ = store(dir.path());
        let get = store_.get().unwrap();
        assert_eq!(get.revision, "r17");
        assert_eq!(get.values.len(), 1);
        assert_eq!(get.secrets_set, ["api_token"]);
        store_
            .put(put("r17", json!({"room": "dev"}), json!({})), |_| vec![])
            .unwrap();
        // A folder with settings keeps them.
        let again = store(dir.path());
        again.start_with(&start, |_| vec![]).unwrap();
        let current = again.current().unwrap();
        assert_eq!(current.revision(), "r18");
        assert_eq!(current.value::<String>("room").as_deref(), Some("dev"));
    }

    #[test]
    fn starting_settings_a_put_would_refuse_are_refused_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let refused =
            |start: Starting, validate: fn(&Settings) -> Vec<Problem>| match store(dir.path())
                .start_with(&start, validate)
            {
                Err(PutError::Invalid(problems)) => {
                    problems.into_iter().map(|p| p.path).collect::<Vec<_>>()
                }
                other => panic!("{other:?}"),
            };
        assert_eq!(
            refused(starting(json!({"api_token": "x"}), &[]), |_| vec![]),
            ["api_token"]
        );
        assert_eq!(
            refused(starting(json!({}), &[("nope", "x")]), |_| vec![]),
            ["secrets.nope"]
        );
        assert_eq!(
            refused(starting(json!({"room": 3}), &[]), |_| vec![Problem::new(
                "room", "a string"
            )]),
            ["room"]
        );
        assert!(!dir.path().join("settings.json").exists());
        assert!(!dir.path().join("secrets.json").exists());
    }

    #[test]
    fn values_are_the_complete_set_and_secrets_change_only_where_named() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        store
            .put(
                put(
                    "r0",
                    json!({"room": "ops", "interval_minutes": 9}),
                    json!({"api_token": "t1"}),
                ),
                |_| vec![],
            )
            .unwrap();
        let (_, new) = store
            .put(put("r1", json!({}), json!({})), |_| vec![])
            .unwrap();
        assert_eq!(new.value::<String>("room"), None, "a value left out goes");
        assert_eq!(
            new.value::<u32>("interval_minutes"),
            Some(5),
            "back to its default"
        );
        assert_eq!(
            new.secret("api_token").unwrap().expose(),
            "t1",
            "a secret not named stays"
        );
        let (_, new) = store
            .put(put("r2", json!({}), json!({"api_token": null})), |_| vec![])
            .unwrap();
        assert!(new.secret("api_token").is_none(), "null clears it");
        assert!(store.get().unwrap().secrets_set.is_empty());
    }

    #[test]
    fn a_stale_revision_or_invalid_values_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        store
            .put(put("r0", json!({"room": "ops"}), json!({})), |_| vec![])
            .unwrap();
        assert!(matches!(
            store.put(
                put("r0", json!({"room": "x"}), json!({"api_token": "t"})),
                |_| vec![]
            ),
            Err(PutError::Conflict { .. })
        ));
        let refused = store.put(
            put("r1", json!({"room": ""}), json!({"api_token": "t"})),
            |s| {
                if s.value::<String>("room").is_some_and(|r| r.is_empty()) {
                    vec![Problem::new("room", "Set a room")]
                } else {
                    vec![]
                }
            },
        );
        let Err(PutError::Invalid(problems)) = refused else {
            panic!("{refused:?}")
        };
        assert_eq!(problems[0].path, "room");
        let get = store.get().unwrap();
        assert_eq!(get.revision, "r1");
        assert!(get.secrets_set.is_empty(), "a refused PUT sets no secret");
    }

    #[test]
    fn a_secret_in_values_or_an_unknown_secret_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let refused = store.put(
            put(
                "r0",
                json!({"api_token": "in the open"}),
                json!({"room": "x"}),
            ),
            |_| vec![],
        );
        let Err(PutError::Invalid(problems)) = refused else {
            panic!("{refused:?}")
        };
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["api_token", "secrets.room"]);
        assert!(!dir.path().join("settings.json").exists());
    }

    /// A group with a secret in it, as SPEC §14 allows; the secret has a default.
    fn grouped() -> Value {
        json!({
            "type": "object",
            "properties": {
                "auth": {
                    "type": "object",
                    "properties": {
                        "token": {"type": "string", "format": "secret", "default": "d3fault"},
                        "user": {"type": "string"}
                    }
                }
            }
        })
    }

    fn grouped_store(dir: &Path) -> SettingsStore {
        SettingsStore::open(dir, Some(&grouped()), Box::new(FileSecrets::new(dir))).unwrap()
    }

    #[test]
    fn a_secret_in_a_group_is_refused_in_values_at_its_dotted_path() {
        let dir = tempfile::tempdir().unwrap();
        let refused = grouped_store(dir.path()).put(
            put(
                "r0",
                json!({"auth": {"token": "s3cret", "user": "me"}}),
                json!({}),
            ),
            |_| vec![],
        );
        let Err(PutError::Invalid(problems)) = refused else {
            panic!("{refused:?}")
        };
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["auth.token"]);
        assert!(!dir.path().join("settings.json").exists());
    }

    #[test]
    fn a_secret_kept_in_a_group_by_an_older_settings_file_is_never_returned() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            br#"{"revision":1,"values":{"auth":{"token":"s3cret","user":"me"}}}"#,
        )
        .unwrap();
        let store = grouped_store(dir.path());
        let got = serde_json::to_string(&store.get().unwrap()).unwrap();
        assert!(!got.contains("s3cret"), "{got}");
        assert!(got.contains("\"user\":\"me\""), "{got}");
        let current = store.current().unwrap();
        assert_eq!(current.values()["auth"], json!({"user": "me"}));
    }

    #[test]
    fn a_secret_s_default_never_becomes_a_value() {
        let dir = tempfile::tempdir().unwrap();
        let store = grouped_store(dir.path());
        let (_, new) = store
            .put(
                put("r0", json!({"auth": {"user": "me"}}), json!({})),
                |_| vec![],
            )
            .unwrap();
        assert_eq!(new.values()["auth"], json!({"user": "me"}));
        let empty = tempfile::tempdir().unwrap();
        let current = grouped_store(empty.path()).current().unwrap();
        assert!(
            !serde_json::to_string(current.values())
                .unwrap()
                .contains("d3fault")
        );
        let got = serde_json::to_string(&store.get().unwrap()).unwrap();
        assert!(!got.contains("d3fault"), "{got}");
    }
}
