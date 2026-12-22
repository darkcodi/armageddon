//! One local writer. Each committed command atomically updates changed records
//! and the small workspace metadata document. The UI never sees half a command.
use super::*;
use rusqlite::{Connection as Database, params};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) struct Store {
    db: Database,
    _lock: ProfileLock,
}
// Explicit unlock avoids a racing child inheriting the open file description
// during fork, delaying a rapid close and reopen until exec.
struct ProfileLock(File);
impl ProfileLock {
    fn acquire(dir: &Path) -> Result<Self, String> {
        let lock = open_private(dir.join("workspace.lock"))?;
        lock.try_lock().map_err(|_| {
            "This workspace is already open. Close the other window first.".to_string()
        })?;
        Ok(Self(lock))
    }
}
impl Drop for ProfileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
pub fn profile() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("ARMAGEDDON_PROFILE") {
        let path = PathBuf::from(dir);
        if !path.is_absolute() {
            return Err("ARMAGEDDON_PROFILE must be an absolute directory".into());
        }
        return Ok(path);
    }
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("Missing HOME")?);
    #[cfg(target_os = "macos")]
    let root = home.join("Library/Application Support");
    #[cfg(not(target_os = "macos"))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    default_profile(&root)
}

const PROFILE: &str = if cfg!(target_os = "macos") {
    "Armageddon"
} else {
    "armageddon"
};
const DATABASE: &str = "workspace.sqlite3";

// Only the default profile from the rewrite needs moving. The v0.3 daemon's
// armageddon.db and its configuration can coexist with the desktop workspace.
fn default_profile(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join(PROFILE);
    let old = root.join("armageddon-new");
    if dir.join(DATABASE).try_exists().map_err(err)?
        || !old.join(DATABASE).try_exists().map_err(err)?
    {
        return Ok(dir);
    }
    if old.is_symlink() || dir.is_symlink() || old.join(DATABASE).is_symlink() {
        return Err(
            "Cannot move a linked workspace. Set ARMAGEDDON_PROFILE to its absolute path.".into(),
        );
    }
    let _old_lock = ProfileLock::acquire(&old)?;
    if !dir.try_exists().map_err(err)? {
        // Keep SQLite sidecars and Lead directories together in one rename.
        fs::rename(&old, &dir).map_err(err)?;
        return Ok(dir);
    }

    let _lock = ProfileLock::acquire(&dir)?;
    if dir.join(DATABASE).try_exists().map_err(err)? {
        return Ok(dir);
    }
    for name in [
        DATABASE,
        "workspace.sqlite3-wal",
        "workspace.sqlite3-shm",
        "workspace.sqlite3-journal",
    ] {
        let target = dir.join(name);
        if target.is_symlink() || target.try_exists().map_err(err)? {
            return Err(format!("Cannot move workspace over {}.", target.display()));
        }
    }
    // When a v0.3 directory already exists, checkpoint the old WAL before
    // moving the database alone. Move the database last so a retry is safe.
    let source = old.join(DATABASE);
    let db = Database::open_with_flags(
        &source,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(err)?;
    let busy: i32 = db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(err)?;
    if busy != 0 {
        return Err("Close the previous workspace before moving it.".into());
    }
    db.close().map_err(|(_, e)| err(e))?;
    let sessions = old.join("lead-sessions");
    if sessions.try_exists().map_err(err)? {
        let target = dir.join("lead-sessions");
        if sessions.is_symlink() || target.is_symlink() || target.try_exists().map_err(err)? {
            return Err("Cannot merge Lead session directories.".into());
        }
        fs::rename(sessions, target).map_err(err)?;
    }
    fs::rename(source, dir.join(DATABASE)).map_err(err)?;
    Ok(dir)
}
fn err(e: impl std::fmt::Display) -> String {
    format!("Workspace storage error: {e}")
}
fn open_private(file: PathBuf) -> Result<File, String> {
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(file)
        .map_err(err)
}
impl Store {
    pub fn open(dir: &Path) -> Result<(Self, State), String> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(err)?;
        let lock = ProfileLock::acquire(dir)?;
        let path = dir.join(DATABASE);
        open_private(path.clone())?;
        let db = Database::open(path).map_err(err)?;
        let version: u32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(err)?;
        if version > 1 {
            return Err("This workspace requires a newer version of Armageddon.".into());
        }
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS records (kind TEXT NOT NULL, id INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(kind,id));
            PRAGMA user_version=1; COMMIT;").map_err(err)?;
        let store = Self { db, _lock: lock };
        let mut s: State = store.rows("metadata")?.pop().unwrap_or_else(|| State {
            settings: Settings {
                budget_usd: 1.,
                tools: ["Edit", "Write", "WebFetch", "WebSearch", "Bash"]
                    .into_iter()
                    .map(|name| (name.to_string(), Policy::Never))
                    .collect(),
                ..Default::default()
            },
            ..Default::default()
        });
        macro_rules! load {($($field:ident),*)=>{$(s.$field=store.rows(stringify!($field))?.into();)*}}
        load!(
            streams,
            events,
            connections,
            messages,
            batches,
            proposals,
            tasks,
            log_rules,
            log_wakes,
            guidelines
        );
        Ok((store, s))
    }
    fn rows<T: DeserializeOwned>(&self, kind: &str) -> Result<Vec<T>, String> {
        let mut q = self
            .db
            .prepare("SELECT data FROM records WHERE kind=? ORDER BY id")
            .map_err(err)?;
        let data = q
            .query_map([kind], |r| r.get::<_, Vec<u8>>(0))
            .map_err(err)?;
        data.map(|row| serde_json::from_slice(&row.map_err(err)?).map_err(err))
            .collect()
    }
    pub fn commit(&mut self, old: &State, s: &State) -> Result<(), String> {
        fn write(
            tx: &rusqlite::Transaction,
            kind: &str,
            id: Id,
            v: &impl Serialize,
        ) -> Result<(), String> {
            let bytes = serde_json::to_vec(v).map_err(err)?;
            tx.prepare_cached("INSERT OR REPLACE INTO records(kind,id,data) VALUES (?,?,?)")
                .map_err(err)?
                .execute(params![kind, id as i64, bytes])
                .map_err(err)?;
            Ok(())
        }
        let tx = self.db.transaction().map_err(err)?;
        // Record sets and transient indicators are skipped by State's serializer.
        write(&tx, "metadata", 0, s)?;
        fn changes<T: Clone + PartialEq + Serialize>(
            tx: &rusqlite::Transaction,
            kind: &str,
            old: &Records<T>,
            new: &Records<T>,
            id: impl Fn(&T) -> Id,
        ) -> Result<(), String> {
            if old.unchanged(new) {
                return Ok(());
            }
            let remove = |row: &T| {
                tx.execute(
                    "DELETE FROM records WHERE kind=? AND id=?",
                    params![kind, id(row) as i64],
                )
                .map_err(err)
            };
            let mut previous = old.iter().peekable();
            for row in new {
                while let Some(removed) = previous.next_if(|p| id(p) < id(row)) {
                    remove(removed)?;
                }
                if previous.peek().is_some_and(|p| id(p) == id(row)) && previous.next() == Some(row)
                {
                    continue;
                }
                write(tx, kind, id(row), row)?;
            }
            for row in previous {
                remove(row)?;
            }
            Ok(())
        }
        macro_rules! update {
            ($($field:ident),*)=>{$(changes(&tx,stringify!($field),&old.$field,&s.$field,|r|r.id)?;)*}
        }
        update!(
            streams,
            events,
            connections,
            messages,
            batches,
            proposals,
            tasks,
            log_rules,
            log_wakes,
            guidelines
        );
        tx.commit().map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_bridges_are_removed_before_scanning_but_event_links_survive() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, empty) = Store::open(dir.path()).unwrap();
        let mut state = empty.clone();
        state.next = 3;
        state.streams.push(Workspace {
            id: 2,
            name: "Release".into(),
            ..Default::default()
        });
        store.commit(&empty, &state).unwrap();
        for (kind, id, row) in [
            (
                "connections",
                1,
                serde_json::json!({
                    "id":1, "source":"Custom", "name":"Old", "address":"/unused/bridge",
                    "enabled":true, "interval":5
                }),
            ),
            (
                "events",
                3,
                serde_json::json!({
                    "id":3, "connection":1, "source":"Custom", "data":{"title":"Build completed"},
                    "received":100, "links":[2], "pending":false, "revision":1
                }),
            ),
        ] {
            store
                .db
                .execute(
                    "INSERT INTO records(kind,id,data) VALUES(?,?,?)",
                    params![kind, id, serde_json::to_vec(&row).unwrap()],
                )
                .unwrap();
        }
        drop(store);
        let (backend, state) = Backend::open(Context::default(), dir.path()).unwrap();
        assert!(state.connections.is_empty());
        assert_eq!(state.events[0].source, Source::Archived);
        assert_eq!(state.events[0].data.title, "Build completed");
        drop(backend);
        let (_, mut saved) = Store::open(dir.path()).unwrap();
        assert!(saved.connections.is_empty());
        assert_eq!(saved.events[0].links, [2]);
        assert_eq!(saved.stream(2).unwrap().name, "Release");
        assert!(
            saved
                .command(Command::Connect {
                    connection: Box::new(Connection {
                        source: Source::Archived,
                        name: "Old".into(),
                        address: "https://example.test".into(),
                        interval: 5,
                        ..Default::default()
                    }),
                    secret: String::new(),
                })
                .is_err()
        );
    }

    #[test]
    fn default_profile_moves_the_closed_workspace_once() {
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join(PROFILE);
        let old = root.path().join("armageddon-new");
        assert_eq!(default_profile(root.path()).unwrap(), current);
        let (mut store, mut state) = Store::open(&old).unwrap();
        let empty = state.clone();
        state.drafts.insert(0, "In progress".into());
        store.commit(&empty, &state).unwrap();
        assert!(default_profile(root.path()).is_err());
        assert!(!current.exists());
        drop(store);

        assert_eq!(default_profile(root.path()).unwrap(), current);
        assert!(!old.exists());
        assert_eq!(Store::open(&current).unwrap().1.drafts[&0], "In progress");

        // Never overwrite an existing workspace with a second legacy copy.
        drop(Store::open(&old).unwrap());
        assert_eq!(default_profile(root.path()).unwrap(), current);
        assert!(old.join(DATABASE).exists());
        assert_eq!(Store::open(&current).unwrap().1.drafts[&0], "In progress");
    }

    #[test]
    fn migration_preserves_wal_and_v03_data() {
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join(PROFILE);
        fs::create_dir(&current).unwrap();
        let daemon = current.join("armageddon.db");
        fs::write(&daemon, "v0.3").unwrap();
        let old = root.path().join("armageddon-new");
        fs::create_dir_all(old.join("lead-sessions/1")).unwrap();

        // Simulate an unclean shutdown with the last commit still in the WAL.
        let source = tempfile::tempdir().unwrap();
        let (mut store, mut state) = Store::open(source.path()).unwrap();
        let empty = state.clone();
        state.drafts.insert(1, "Latest edit".into());
        store.commit(&empty, &state).unwrap();
        for name in [DATABASE, "workspace.sqlite3-wal"] {
            fs::copy(source.path().join(name), old.join(name)).unwrap();
        }
        drop(store);

        fs::create_dir(current.join("lead-sessions")).unwrap();
        assert!(default_profile(root.path()).is_err());
        assert!(old.join(DATABASE).exists());
        fs::remove_dir(current.join("lead-sessions")).unwrap();
        assert_eq!(default_profile(root.path()).unwrap(), current);
        assert_eq!(Store::open(&current).unwrap().1.drafts[&1], "Latest edit");
        assert!(current.join("lead-sessions/1").is_dir());
        assert_eq!(fs::read_to_string(daemon).unwrap(), "v0.3");
    }
}
