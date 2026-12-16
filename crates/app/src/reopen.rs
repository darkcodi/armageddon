//! What Restart brings back. GPUI's restart runs the app again with no arguments, so before it
//! goes the app notes its open windows, and Settings' page, in a small file beside the cache.
//! The next start reads it once, opens the same if it is fresh, and deletes it.

use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::api::cache;
use crate::settings_window::Page;

/// The file's name, in the cache's folder.
pub const FILE: &str = "reopen.json";
/// This layout's number. Another is read as no file.
pub const FORMAT: u32 = 1;
/// A file older than this was left by a start that never came: it isn't read.
pub const FRESH: Duration = Duration::from_secs(60);
/// How far ahead of now a file may say it was written (the clock set back meanwhile).
pub const AHEAD: Duration = Duration::from_secs(5);
/// A file larger than this isn't ours.
const MAX_BYTES: u64 = 4096;

/// The windows to open again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reopen {
    pub main: bool,
    /// Settings, at its page, if it was open.
    pub settings: Option<Page>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    at: Timestamp,
    main: bool,
    /// The page in `--settings`' words.
    settings: Option<String>,
}

/// The file beside the cache file `cache_file`.
pub fn beside(cache_file: &Path) -> PathBuf {
    cache_file.with_file_name(FILE)
}

/// Notes `reopen`, as true at `at`, whole or not at all.
pub fn write(path: &Path, reopen: &Reopen, at: Timestamp) -> io::Result<()> {
    let stored = Stored {
        format: FORMAT,
        at,
        main: reopen.main,
        settings: reopen.settings.as_ref().map(Page::words),
    };
    cache::write(
        path,
        &serde_json::to_vec(&stored).map_err(io::Error::other)?,
    )
}

/// Reads the file once and deletes it, whatever it holds. `None` when there's none, or it is
/// damaged, of another format, stale or from ahead of `now`.
pub fn take(path: &Path, now: Timestamp) -> Option<Reopen> {
    let mut bytes = Vec::new();
    let read =
        fs::File::open(path).and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes));
    if read.is_err() {
        return None;
    }
    if let Err(e) = fs::remove_file(path) {
        eprintln!("armageddon: couldn't delete {}: {e}", path.display());
    }
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let stored: Stored = serde_json::from_slice(&bytes).ok()?;
    let age = now.duration_since(stored.at);
    let fresh = age < SignedDuration::try_from(FRESH).ok()?
        && age > -SignedDuration::try_from(AHEAD).ok()?;
    if stored.format != FORMAT || !fresh {
        return None;
    }
    Some(Reopen {
        main: stored.main,
        // A page that no longer parses opens Settings at its first.
        settings: stored
            .settings
            .map(|words| Page::from_words(&words).unwrap_or(Page::Bridges)),
    })
}

/// What to open at start: the command line's asks win; else what Restart noted; else the main
/// window. Some window always opens.
pub fn opening(asked: Option<Page>, noted: Option<Reopen>) -> Reopen {
    match (asked, noted) {
        (Some(page), _) => Reopen {
            main: true,
            settings: Some(page),
        },
        (None, Some(noted)) => Reopen {
            main: noted.main || noted.settings.is_none(),
            settings: noted.settings,
        },
        (None, None) => Reopen {
            main: true,
            settings: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2026-12-16T09:00:00Z".parse().unwrap()
    }

    fn settings_at(page: Page) -> Reopen {
        Reopen {
            main: false,
            settings: Some(page),
        }
    }

    #[test]
    fn noted_then_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = beside(&dir.path().join("cache").join(cache::FILE));
        let noted = settings_at(Page::Bridge("splunk".try_into().unwrap()));
        write(&path, &noted, now()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""settings":"bridge:splunk""#), "{text}");
        assert_eq!(
            take(&path, now() + SignedDuration::from_secs(3)),
            Some(noted)
        );
        assert!(!path.exists());
        assert_eq!(take(&path, now()), None);
    }

    #[test]
    fn a_stale_file_is_deleted_unread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        for at in [
            now() - SignedDuration::from_secs(60),
            now() + SignedDuration::from_secs(6),
        ] {
            write(&path, &settings_at(Page::General), at).unwrap();
            assert_eq!(take(&path, now()), None, "{at}");
            assert!(!path.exists());
        }
        write(
            &path,
            &settings_at(Page::General),
            now() - SignedDuration::from_secs(59),
        )
        .unwrap();
        assert_eq!(take(&path, now()), Some(settings_at(Page::General)));
    }

    #[test]
    fn a_damaged_file_is_deleted_unread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        for bytes in [
            b"{".to_vec(),
            br#"{"format":2,"at":"2026-12-16T09:00:00Z","main":true,"settings":null}"#.to_vec(),
            vec![b' '; 5000],
        ] {
            fs::write(&path, &bytes).unwrap();
            assert_eq!(take(&path, now()), None);
            assert!(!path.exists());
        }
    }

    #[test]
    fn the_command_line_wins_and_some_window_opens() {
        let noted = settings_at(Page::General);
        assert_eq!(
            opening(Some(Page::Bridges), Some(noted.clone())),
            Reopen {
                main: true,
                settings: Some(Page::Bridges)
            }
        );
        assert_eq!(opening(None, Some(noted.clone())), noted);
        let nothing = Reopen {
            main: false,
            settings: None,
        };
        assert!(opening(None, Some(nothing)).main);
        assert!(opening(None, None).main);
    }
}
