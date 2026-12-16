//! The record of each running bridge's process group, kept in the data folder while it runs, so
//! that the next run of the daemon can end what this one leaves (SPEC §7.2): a daemon that was
//! SIGKILLed outside a service manager leaves its bridges running.
//!
//! One file per bridge, `<records>/<bridge id>`: its pid, which is its group's id
//! (`process_group(0)`), when it started and in which boot, as [`super::started`] reads them.
//! Written as temp and rename, so it is whole or absent.

use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::BridgeId;

/// The most of a record that is read: one is a few dozen bytes.
const MAX_RECORD_BYTES: u64 = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub bridge: BridgeId,
    pub pid: u32,
    pub start: u64,
    /// The boot `start` counts in. A record without one is of no boot: stale.
    #[serde(default)]
    pub boot: String,
}

fn path(dir: &Path, id: &BridgeId) -> PathBuf {
    dir.join(id.as_str())
}

/// Writes `record` as the bridge's, replacing any.
pub fn write(dir: &Path, record: &Record) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    let next = dir.join(format!(".{}.next", record.bridge.as_str()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&next)?;
    file.write_all(&bytes)?;
    file.sync_data()?;
    std::fs::rename(&next, path(dir, &record.bridge))
}

/// Removes the bridge's record, if it has one.
pub fn remove(dir: &Path, id: &BridgeId) -> io::Result<()> {
    match std::fs::remove_file(path(dir, id)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Every record in `dir`, and the files there that are none: named for no bridge, unreadable,
/// or not a record (a write cut short leaves only its temp file).
pub fn all(dir: &Path) -> io::Result<(Vec<Record>, Vec<PathBuf>)> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), Vec::new())),
        entries => entries?,
    };
    let (mut records, mut others) = (Vec::new(), Vec::new());
    for entry in entries {
        let path = entry?.path();
        match read(&path) {
            Some(record) => records.push(record),
            None => others.push(path),
        }
    }
    records.sort_by(|a, b| a.bridge.cmp(&b.bridge));
    Ok((records, others))
}

/// The record at `path`, when it is one, and named for its bridge.
fn read(path: &Path) -> Option<Record> {
    let name = path.file_name()?.to_str()?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_RECORD_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let record: Record = serde_json::from_slice(&bytes).ok()?;
    (record.bridge.as_str() == name && record.pid > 1).then_some(record)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_record_is_written_whole_read_back_and_removed() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("run/groups");
        let slack: BridgeId = "slack".parse().unwrap();
        let record = Record {
            bridge: slack.clone(),
            pid: 4242,
            start: 987_654,
            boot: "b0".to_owned(),
        };
        write(&dir, &record).unwrap();
        write(
            &dir,
            &Record {
                pid: 4243,
                ..record.clone()
            },
        )
        .unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("slack")), 0o600);
        std::fs::write(
            dir.join("jira"),
            b"{\"bridge\": \"gitlab\", \"pid\": 7, \"start\": 1}",
        )
        .unwrap();
        std::fs::write(dir.join(".wiki.next"), b"{").unwrap();
        let (records, others) = all(&dir).unwrap();
        assert_eq!(
            records,
            [Record {
                pid: 4243,
                ..record
            }]
        );
        assert_eq!(others.len(), 2, "{others:?}");
        remove(&dir, &slack).unwrap();
        remove(&dir, &slack).unwrap();
        assert!(all(&dir).unwrap().0.is_empty());
        assert_eq!(
            all(&root.path().join("none")).unwrap(),
            (Vec::new(), Vec::new())
        );
    }
}
