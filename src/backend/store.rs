//! One local writer. Each committed command atomically updates changed records
//! and the small workspace metadata document. The UI never sees half a command.
use super::*;
use rusqlite::{Connection as Database, OpenFlags, params};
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
/// What v0.3.0 had stored for a bridge, and for the one that it replaced.
type OldBridge = (Option<Box<V03>>, Option<Box<V03>>);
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
const DATABASE: &str = "armageddon.db";
const PREVIOUS: &str = "workspace.sqlite3";
pub(super) const V03_BACKUP: &str = "armageddon-v0.3.db";
pub(super) const DAEMON: &str = "Stop the v0.3 daemon before opening this workspace.";

// SQLite's own NOFOLLOW also refuses a link in the path to the folder, as a
// home folder on another disk has. Only the database must not be one.
fn check_link(path: &Path) -> Result<(), String> {
    if path.is_symlink() {
        let name = path.file_name().unwrap_or_default().display();
        return Err(format!(
            "{name} is a link. Put the database itself in its place."
        ));
    }
    Ok(())
}

// Both schemas use user_version 1. Only the daemon stamped its SQLite
// application_id with ARM3.
pub(super) const ARM3: i32 = 0x4152_4d33;
fn is_v03(path: &Path) -> Result<bool, String> {
    check_link(path)?;
    let err = cannot_open(path);
    let db = Database::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    let id: i32 = db
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(err)?;
    Ok(id == ARM3)
}

fn check_destination(dir: &Path, name: &str) -> Result<(), String> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let target = dir.join(format!("{name}{suffix}"));
        if target.is_symlink() || target.try_exists().map_err(err)? {
            return Err(format!("Cannot move workspace over {}.", target.display()));
        }
    }
    Ok(())
}

fn in_use(path: &Path) -> String {
    let path = import::shown(path);
    format!("Another program has {path} open. Close it, then try again.")
}
fn cannot_open(path: &Path) -> impl Fn(rusqlite::Error) -> String + Copy {
    move |e| match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy) => in_use(path),
        _ => format!("Cannot open {}: {e}", import::shown(path)),
    }
}

// Fold any committed WAL pages into the main file before changing its name.
// The profile lock excludes only other windows, not every program.
fn checkpoint(source: &Path) -> Result<(), String> {
    check_link(source)?;
    let err = cannot_open(source);
    let db = Database::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(err)?;
    let busy: i32 = db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(err)?;
    db.close().map_err(|(_, e)| err(e))?;
    // The last program that closes the database removes its WAL.
    let mut wal = source.as_os_str().to_owned();
    wal.push("-wal");
    if busy != 0 || Path::new(&wal).exists() {
        return Err(in_use(source));
    }
    Ok(())
}

fn default_profile(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join(PROFILE);
    let old = root.join("armageddon-new");
    let source = old.join(PREVIOUS);
    let has_workspace = || -> Result<bool, String> {
        let current = dir.join(DATABASE);
        Ok(dir.join(PREVIOUS).try_exists().map_err(err)?
            || (current.try_exists().map_err(err)? && !is_v03(&current)?))
    };
    if !source.try_exists().map_err(err)? || has_workspace()? {
        return Ok(dir);
    }
    if old.is_symlink() || dir.is_symlink() || source.is_symlink() {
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
    if has_workspace()? {
        return Ok(dir);
    }
    check_destination(&dir, PREVIOUS)?;
    checkpoint(&source)?;
    let sessions = old.join("lead-sessions");
    if sessions.try_exists().map_err(err)? {
        let target = dir.join("lead-sessions");
        if sessions.is_symlink() || target.is_symlink() || target.try_exists().map_err(err)? {
            return Err("Cannot merge Lead session directories.".into());
        }
        fs::rename(sessions, target).map_err(err)?;
    }
    fs::rename(source, dir.join(PREVIOUS)).map_err(err)?;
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
        // A trailing slash would hide that the folder is a link.
        let dir = &dir.components().collect::<PathBuf>();
        if dir.is_symlink() {
            return Err(
                "The data folder is a link. Set ARMAGEDDON_PROFILE to the folder itself.".into(),
            );
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(err)?;
        let lock = ProfileLock::acquire(dir)?;
        let path = dir.join(DATABASE);
        let previous = dir.join(PREVIOUS);
        check_link(&path)?;
        let _daemon_lock;
        if path.try_exists().map_err(err)? && is_v03(&path)? {
            // The old daemon takes this lock for its entire lifetime.
            _daemon_lock = open_private(dir.join("daemon.lock"))?;
            _daemon_lock.try_lock().map_err(|_| DAEMON)?;
            check_destination(dir, V03_BACKUP)?;
            checkpoint(&path)?;
            fs::rename(&path, dir.join(V03_BACKUP)).map_err(err)?;
        }
        if !path.try_exists().map_err(err)? {
            check_destination(dir, DATABASE)?;
            if previous.try_exists().map_err(err)? {
                checkpoint(&previous)?;
                fs::rename(previous, &path).map_err(err)?;
            }
        }
        open_private(path.clone())?;
        let db = Database::open(path).map_err(err)?;
        let id: i32 = db
            .pragma_query_value(None, "application_id", |row| row.get(0))
            .map_err(err)?;
        let version: u32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(err)?;
        if version > 1 {
            return Err("This workspace requires a newer version of Armageddon.".into());
        }
        let foreign_tables: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table'
                 AND name!='records' AND name NOT GLOB 'sqlite_*')",
                [],
                |row| row.get(0),
            )
            .map_err(err)?;
        if id != 0 || foreign_tables {
            return Err("Unrecognized Armageddon database. Check the profile directory.".into());
        }
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS records (kind TEXT NOT NULL, id INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(kind,id));
            PRAGMA user_version=1; COMMIT;").map_err(err)?;
        let store = Self { db, _lock: lock };
        let mut s = store
            .rows("metadata")?
            .pop()
            .unwrap_or_else(State::new_profile);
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
        if let Some(mut bridges) = store.rows::<HashMap<Id, OldBridge>>("imported")?.pop() {
            s.imported = true;
            for c in &mut s.connections {
                let own = dir.join("bridges").join(&c.credential);
                let renewed = c.builtin().is_some() && own.join("settings.json").exists();
                if let (Some(w), Some((v03, old))) = (&mut c.wire, bridges.remove(&c.id)) {
                    // The person set it up again where an earlier build looks for its settings.
                    (w.v03, w.replaced) = if renewed {
                        (None, v03.or(old))
                    } else {
                        (v03, old)
                    };
                }
            }
        }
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
        if s.imported {
            // Earlier builds drop what they don't know from the records that they save, but
            // leave rows of other kinds alone.
            let wires = s.connections.iter();
            let wires = wires.filter_map(|c| Some((c.id, c.wire.as_ref()?)));
            let bridges: HashMap<_, _> = wires.map(|(id, w)| (id, (&w.v03, &w.replaced))).collect();
            write(&tx, "imported", 0, &bridges)?;
        }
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
mod links;
#[cfg(test)]
mod moves;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_profiles_allow_all_builtins_and_reopening_preserves_tool_choices() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, initial) = Store::open(dir.path()).unwrap();
        let builtins = ["Read", "Edit", "Write", "Bash", "WebFetch", "WebSearch"];
        assert_eq!(initial.settings.tools.len(), builtins.len());
        for name in builtins {
            assert_eq!(initial.settings.tools[name], Policy::Always, "{name}");
        }

        let mut saved = initial.clone();
        let tools = &mut saved.settings.tools;
        tools.insert("Read".into(), Policy::Ask);
        tools.insert("WebFetch".into(), Policy::Never);
        tools.remove("Bash"); // Role
        store.commit(&initial, &saved).unwrap();
        drop(store);

        let (_, reopened) = Store::open(dir.path()).unwrap();
        assert_eq!(reopened.settings.tools, saved.settings.tools);
    }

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
    fn new_profiles_use_armageddon_db_and_existing_desktop_data_takes_priority() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, empty) = Store::open(dir.path()).unwrap();
        assert!(dir.path().join("armageddon.db").is_file());
        assert!(!dir.path().join(PREVIOUS).exists());
        let mut state = empty.clone();
        state.drafts.insert(0, "Current".into());
        store.commit(&empty, &state).unwrap();
        drop(store);
        let previous = dir.path().join(PREVIOUS);
        fs::write(&previous, "other copy").unwrap();
        assert_eq!(Store::open(dir.path()).unwrap().1.drafts[&0], "Current");
        assert_eq!(fs::read_to_string(previous).unwrap(), "other copy");
    }

    #[test]
    fn unknown_database_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE);
        Database::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE unrelated(id INTEGER);")
            .unwrap();
        let before = fs::read(&path).unwrap();
        assert!(Store::open(dir.path()).is_err());
        assert_eq!(fs::read(path).unwrap(), before);
    }

    #[test]
    fn existing_profile_renames_only_after_lock_and_destination_checks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE);
        let previous = dir.path().join(PREVIOUS);
        let (mut store, empty) = Store::open(dir.path()).unwrap();
        let mut state = empty.clone();
        state.drafts.insert(0, "Previous".into());
        store.commit(&empty, &state).unwrap();
        drop(store);
        fs::rename(&path, &previous).unwrap();
        let lock = ProfileLock::acquire(dir.path()).unwrap();
        assert!(Store::open(dir.path()).is_err());
        assert!(previous.exists());
        drop(lock);
        let stray = dir.path().join("armageddon.db-wal");
        fs::write(&stray, "unrelated").unwrap();
        assert!(Store::open(dir.path()).is_err());
        assert_eq!(fs::read_to_string(&stray).unwrap(), "unrelated");
        fs::remove_file(stray).unwrap();
        assert_eq!(Store::open(dir.path()).unwrap().1.drafts[&0], "Previous");
        assert!(!previous.exists());
        assert!(path.exists());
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
        drop(store);
        fs::rename(old.join(DATABASE), old.join(PREVIOUS)).unwrap();
        let lock = ProfileLock::acquire(&old).unwrap();
        assert!(default_profile(root.path()).is_err());
        assert!(!current.exists());
        drop(lock);

        assert_eq!(default_profile(root.path()).unwrap(), current);
        assert!(!old.exists());
        assert_eq!(Store::open(&current).unwrap().1.drafts[&0], "In progress");

        // Never overwrite an existing workspace with a second legacy copy.
        drop(Store::open(&old).unwrap());
        fs::rename(old.join(DATABASE), old.join(PREVIOUS)).unwrap();
        assert_eq!(default_profile(root.path()).unwrap(), current);
        assert!(old.join(PREVIOUS).exists());
        assert_eq!(Store::open(&current).unwrap().1.drafts[&0], "In progress");
    }

    #[test]
    fn migration_preserves_wal_and_v03_data() {
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join(PROFILE);
        fs::create_dir(&current).unwrap();
        let daemon = current.join("armageddon.db");
        Database::open(&daemon)
            .unwrap()
            .execute_batch(
                "PRAGMA application_id=0x41524D33; PRAGMA user_version=1;
             CREATE TABLE events(id INTEGER); INSERT INTO events VALUES(42);",
            )
            .unwrap();
        let old = root.path().join("armageddon-new");
        fs::create_dir_all(old.join("lead-sessions/1")).unwrap();

        // Simulate an unclean shutdown with the last commit still in the WAL.
        let source = tempfile::tempdir().unwrap();
        let (mut store, mut state) = Store::open(source.path()).unwrap();
        let empty = state.clone();
        state.drafts.insert(1, "Latest edit".into());
        store.commit(&empty, &state).unwrap();
        for suffix in ["", "-wal"] {
            fs::copy(
                source.path().join(format!("{DATABASE}{suffix}")),
                old.join(format!("{PREVIOUS}{suffix}")),
            )
            .unwrap();
        }
        drop(store);

        fs::create_dir(current.join("lead-sessions")).unwrap();
        assert!(default_profile(root.path()).is_err());
        assert!(old.join(PREVIOUS).exists());
        fs::remove_dir(current.join("lead-sessions")).unwrap();
        assert_eq!(default_profile(root.path()).unwrap(), current);
        let lock = open_private(current.join("daemon.lock")).unwrap();
        lock.try_lock().unwrap();
        assert!(Store::open(&current).is_err());
        drop(lock);
        let backup = current.join(V03_BACKUP);
        fs::write(&backup, "earlier backup").unwrap();
        assert!(Store::open(&current).is_err());
        assert_eq!(fs::read_to_string(&backup).unwrap(), "earlier backup");
        assert!(is_v03(&daemon).unwrap());
        fs::remove_file(&backup).unwrap();
        assert_eq!(Store::open(&current).unwrap().1.drafts[&1], "Latest edit");
        assert!(current.join("lead-sessions/1").is_dir());
        assert!(!current.join(PREVIOUS).exists());
        assert!(!is_v03(&daemon).unwrap());
        let archived = Database::open(backup).unwrap();
        assert_eq!(
            archived
                .query_row("SELECT id FROM events", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            42
        );
    }
}
