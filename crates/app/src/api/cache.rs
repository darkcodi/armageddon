//! The last known state on disk, so the window stays readable while the daemon isn't running
//! (DESIGN §Behaviour, Offline).
//!
//! One file, [`FILE`], in the app's own cache folder: `$XDG_CACHE_HOME/armageddon/` on Linux
//! (`~/.cache/armageddon/` without it) and `~/Library/Caches/Armageddon/` on macOS. The app never
//! reads the daemon's database or data folder.
//!
//! **What it holds:** the bridges as the daemon last described them, and every scope's coverage,
//! with the time they were true. **What it never holds:** a bridge's log lines, which are the
//! bridge's own text and can hold anything (the end of the log an `exited` bridge carries is
//! dropped too), and any bridge's settings. A secret environment value never reaches the app at
//! all: the daemon sends it as `None`.
//!
//! It is written whole to a file beside it and renamed over it, so a reader sees the old file or
//! the new one, never half of one; the file is `0600` in a `0700` folder. A file that is missing,
//! damaged, of another format or too big is ignored: the app starts knowing nothing, never fails.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use armageddon_proto::local_api::paths::Os;
use armageddon_proto::local_api::{Bridge, BridgeStatus, ScopeSummary};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::client::Data;

/// The file's name in the cache folder.
pub const FILE: &str = "last-state.json";
/// This layout's number. Another number is read as no cache. Bump it with any change that a
/// file of the last number no longer reads as, or that writes it differently: the test
/// `the_cached_shape_is_its_formats` holds a file of each number and fails until then.
pub const FORMAT: u32 = 2;
/// A file larger than this is not read.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    known_at: Timestamp,
    bridges: Vec<Bridge>,
    coverage: Vec<ScopeSummary>,
}

/// What a cache file gives back.
#[derive(Clone, Debug, PartialEq)]
pub struct Cached {
    pub data: Data,
    pub known_at: Timestamp,
}

/// The app's cache folder on `os`, reading the environment through `var`; `None` with no home.
pub fn folder(os: Os, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    match os {
        Os::Linux => absolute("XDG_CACHE_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".cache")))
            .map(|cache| cache.join("armageddon")),
        Os::MacOs => absolute("HOME").map(|home| home.join("Library/Caches/Armageddon")),
    }
}

/// The cache file for this run: [`super::dev::CACHE`]'s folder in a debug build that sets it,
/// else this host's cache folder.
pub fn host_file() -> Option<PathBuf> {
    super::dev::var(super::dev::CACHE)
        .map(PathBuf::from)
        .or_else(|| folder(Os::HOST, |name| std::env::var_os(name)))
        .map(|folder| folder.join(FILE))
}

/// `data` as it is stored, true at `known_at`: no log lines, no settings.
pub fn encode(data: &Data, known_at: Timestamp) -> Result<Vec<u8>, serde_json::Error> {
    let bridges = data
        .bridges
        .iter()
        .cloned()
        .map(|mut bridge| {
            if let BridgeStatus::Exited { last_lines, .. } = &mut bridge.status {
                last_lines.clear();
            }
            bridge
        })
        .collect();
    serde_json::to_vec(&Stored {
        format: FORMAT,
        known_at,
        bridges,
        coverage: data.coverage.clone(),
    })
}

/// Reads the cache at `path`. Anything wrong with it is said once in the log and read as no
/// cache.
pub fn read(path: &Path) -> Option<Cached> {
    match try_read(path) {
        Ok(cached) => cached,
        Err(why) => {
            super::log(format_args!("ignoring the cache {}: {why}", path.display()));
            None
        }
    }
}

fn try_read(path: &Path) -> Result<Option<Cached>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("over {MAX_BYTES} bytes"));
    }
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    let format: Format = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if format.format != FORMAT {
        return Err(format!("format {}, not {FORMAT}", format.format));
    }
    let stored: Stored = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    Ok(Some(Cached {
        data: Data {
            bridges: stored.bridges,
            coverage: stored.coverage,
            logs: Default::default(),
        },
        known_at: stored.known_at,
    }))
}

/// Writes `bytes` as the cache at `path`, whole or not at all.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path
        .parent()
        .ok_or_else(|| io::Error::other("the cache file has no folder"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temporary = folder.join(name);
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_data()?;
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use armageddon_proto::local_api::bridges::{BridgeList, LogLine};
    use armageddon_proto::local_api::wire::Response;

    use super::*;

    fn golden(name: &str) -> serde_json::Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/local_api")
            .join(name);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// The frames' bridges and coverage, from the API's examples.
    fn data() -> Data {
        let list: Response =
            serde_json::from_value(golden("methods/bridges.list.json")["response"].clone())
                .unwrap();
        let list: BridgeList = serde_json::from_value(list.outcome.unwrap()).unwrap();
        let coverage = golden("topics/coverage.json")["response"]["result"]["snapshot"].clone();
        Data {
            bridges: list.bridges,
            coverage: serde_json::from_value(coverage).unwrap(),
            logs: Default::default(),
        }
    }

    /// A log line's words: a bridge's own text, or a daemon event as JSON.
    fn text_of(line: &LogLine) -> String {
        match line {
            LogLine::Stdout(line) | LogLine::Stderr(line) => line.text.clone(),
            LogLine::Daemon(line) => serde_json::to_string(&line.event).unwrap(),
        }
    }

    fn at() -> Timestamp {
        "2026-12-15T10:58:00Z".parse().unwrap()
    }

    /// Every bridge state the app draws, as well as the API examples'.
    fn every_state() -> Data {
        let mut data = data();
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/bridge-states.json");
        let fixture = crate::fixture::parse(&fs::read_to_string(&path).unwrap(), &path).unwrap();
        data.bridges.extend(fixture.api.bridges);
        data
    }

    /// QA 660ae8e/notes: the cache's shape changed under the same FORMAT, so a cache from
    /// before failed to read. A file of this FORMAT, kept as a golden, must read and write back
    /// as itself; `ARMAGEDDON_WRITE_GOLDEN=1` writes the golden of a new FORMAT.
    #[test]
    fn the_cached_shape_is_its_formats() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../fixtures/app/cache/v{FORMAT}.json"));
        if std::env::var_os("ARMAGEDDON_WRITE_GOLDEN").is_some() {
            let bytes = encode(&every_state(), at()).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let mut text = serde_json::to_string_pretty(&value).unwrap();
            text.push('\n');
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
        }
        let golden: serde_json::Value = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(_) => panic!(
                "no golden for FORMAT {FORMAT} at {}: write it with ARMAGEDDON_WRITE_GOLDEN=1",
                path.display()
            ),
        };
        let cached = try_read(&path).unwrap_or_else(|why| {
            panic!("a FORMAT {FORMAT} cache no longer reads ({why}): bump FORMAT")
        });
        let cached = cached.expect("the golden");
        assert!(cached.data.bridges.len() > 5 && !cached.data.coverage.is_empty());
        let again: serde_json::Value =
            serde_json::from_slice(&encode(&cached.data, cached.known_at).unwrap()).unwrap();
        assert!(
            again == golden,
            "a FORMAT {FORMAT} cache is written differently now: bump FORMAT"
        );
    }

    #[test]
    fn written_then_read_it_gives_the_same_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache/armageddon").join(FILE);
        let data = data();
        assert!(!data.bridges.is_empty() && !data.coverage.is_empty());
        write(&path, &encode(&data, at()).unwrap()).unwrap();
        let cached = read(&path).unwrap();
        assert_eq!(
            cached,
            Cached {
                data,
                known_at: at()
            }
        );
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        // Nothing is left beside it.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn it_holds_no_log_lines() {
        // An exited bridge carries the end of its log; a watched log holds lines too.
        let states = golden("objects/bridge-states.json");
        let status: BridgeStatus = serde_json::from_value(
            states
                .as_array()
                .into_iter()
                .flatten()
                .find(|s| {
                    s["state"] == "exited"
                        && s["last_lines"].as_array().is_some_and(|l| !l.is_empty())
                })
                .cloned()
                .expect("an exited state with its log's end"),
        )
        .unwrap();
        let BridgeStatus::Exited { last_lines, .. } = &status else {
            panic!("exited");
        };
        let lines: Vec<LogLine> = last_lines.clone();
        let mut data = data();
        data.bridges[0].status = status;
        let id = data.bridges[0].id.clone();
        data.logs.insert(
            id,
            armageddon_proto::local_api::bridges::LogPage { lines, more: false },
        );
        let texts: Vec<String> = data
            .logs
            .values()
            .flat_map(|p| &p.lines)
            .map(text_of)
            .collect();
        assert!(!texts.is_empty());
        let text = String::from_utf8(encode(&data, at()).unwrap()).unwrap();
        for line in &texts {
            assert!(!text.contains(line.as_str()), "{line}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        write(&path, text.as_bytes()).unwrap();
        let cached = read(&path).unwrap();
        assert!(cached.data.logs.is_empty());
    }

    #[test]
    fn a_damaged_file_is_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        assert_eq!(read(&path), None, "missing");
        let good = encode(&data(), at()).unwrap();
        let other_format = String::from_utf8(good.clone()).unwrap().replacen(
            &format!("\"format\":{FORMAT}"),
            &format!("\"format\":{}", FORMAT + 1),
            1,
        );
        for bytes in [
            good[..good.len() / 2].to_vec(),
            b"not json".to_vec(),
            other_format.into_bytes(),
            Vec::new(),
        ] {
            fs::write(&path, &bytes).unwrap();
            assert_eq!(read(&path), None, "{}", String::from_utf8_lossy(&bytes));
        }
        // Too big: one byte over, and not read past it.
        let big = fs::File::create(&path).unwrap();
        big.set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(read(&path), None);
    }

    #[test]
    fn the_folder_is_the_platforms() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        assert_eq!(
            folder(
                Os::Linux,
                env(&[("XDG_CACHE_HOME", "/c"), ("HOME", "/home/z")])
            ),
            Some(PathBuf::from("/c/armageddon"))
        );
        assert_eq!(
            folder(
                Os::Linux,
                env(&[("XDG_CACHE_HOME", "relative"), ("HOME", "/home/z")])
            ),
            Some(PathBuf::from("/home/z/.cache/armageddon"))
        );
        assert_eq!(
            folder(Os::MacOs, env(&[("HOME", "/Users/z")])),
            Some(PathBuf::from("/Users/z/Library/Caches/Armageddon"))
        );
        assert_eq!(folder(Os::Linux, env(&[])), None);
    }
}
