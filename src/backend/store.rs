//! One local writer. Each committed command atomically updates changed records
//! and the small workspace metadata document. The UI never sees half a command.
use super::*;
use rusqlite::{Connection as Database, params};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{DirBuilder, File, OpenOptions},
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
    Ok(root.join("armageddon-new"))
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
        let lock = open_private(dir.join("workspace.lock"))?;
        lock.try_lock().map_err(|_| {
            "This workspace is already open. Close the other window first.".to_string()
        })?;
        let path = dir.join("workspace.sqlite3");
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
        let store = Self {
            db,
            _lock: ProfileLock(lock),
        };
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
                while previous.peek().is_some_and(|p| id(p) < id(row)) {
                    remove(previous.next().unwrap())?;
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
