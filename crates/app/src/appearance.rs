//! The person's choice of appearance (Settings → Appearance): System, Light or Dark.
//!
//! It is the app's own display preference, kept on this machine in [`FILE`] beside Armageddon's
//! `config.toml`: `$XDG_CONFIG_HOME/armageddon/` on Linux (`~/.config/armageddon/` without it)
//! and `~/Library/Application Support/Armageddon/` on macOS. The daemon never reads it. It is
//! read before the first window, so no window opens in the other mode first.
//!
//! A file that is missing, unreadable, too big, of another format or with an unknown value is
//! read as System, said once in the log and never on screen. It is written whole to a file beside
//! it and renamed over it, `0600`, as the cache is.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use armageddon_proto::local_api::paths::Os;
use serde::{Deserialize, Serialize};

/// The file's name in the config folder.
pub const FILE: &str = "app.json";
/// This layout's number. Another number is read as no file.
pub const FORMAT: u32 = 1;
/// A file larger than this is not read.
pub const MAX_BYTES: u64 = 64 * 1024;

/// What the app looks like: the system's light or dark, or one of them always.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    /// In the order Settings shows them.
    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    appearance: Appearance,
}

/// The folder holding `config.toml` on `os`, reading the environment through `var`; `None`
/// with no home. A relative `XDG_CONFIG_HOME` is ignored, as the XDG spec says.
pub fn folder(os: Os, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    match os {
        Os::Linux => absolute("XDG_CONFIG_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".config")))
            .map(|config| config.join("armageddon")),
        Os::MacOs => {
            absolute("HOME").map(|home| home.join("Library/Application Support/Armageddon"))
        }
    }
}

/// The file for this run: [`crate::api::dev::CONFIG`]'s folder in a debug build that sets it,
/// else this host's config folder.
pub fn host_file() -> Option<PathBuf> {
    crate::api::dev::var(crate::api::dev::CONFIG)
        .map(PathBuf::from)
        .or_else(|| folder(Os::HOST, |name| std::env::var_os(name)))
        .map(|folder| folder.join(FILE))
}

/// The choice kept at `path`: System for a missing file, and for anything wrong with it, which
/// is said once in the log.
pub fn read(path: &Path) -> Appearance {
    match try_read(path) {
        Ok(chosen) => chosen.unwrap_or_default(),
        Err(why) => {
            crate::api::log(format_args!(
                "ignoring the appearance file {}: {why}",
                path.display()
            ));
            Appearance::System
        }
    }
}

fn try_read(path: &Path) -> Result<Option<Appearance>, String> {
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
    Ok(Some(stored.appearance))
}

/// Keeps `chosen` at `path`, whole or not at all.
pub fn write(path: &Path, chosen: Appearance) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Stored {
        format: FORMAT,
        appearance: chosen,
    })?;
    crate::api::cache::write(path, &bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn the_folder_is_config_tomls() {
        let linux = |pairs: &[(&str, &str)]| folder(Os::Linux, env(pairs));
        assert_eq!(
            linux(&[("XDG_CONFIG_HOME", "/c"), ("HOME", "/home/z")]),
            Some(PathBuf::from("/c/armageddon"))
        );
        assert_eq!(
            linux(&[("HOME", "/home/z")]),
            Some(PathBuf::from("/home/z/.config/armageddon"))
        );
        assert_eq!(
            linux(&[("XDG_CONFIG_HOME", "relative"), ("HOME", "/home/z")]),
            Some(PathBuf::from("/home/z/.config/armageddon"))
        );
        assert_eq!(linux(&[]), None);
        assert_eq!(
            folder(
                Os::MacOs,
                env(&[("HOME", "/Users/z"), ("XDG_CONFIG_HOME", "/Users/z/c")])
            ),
            Some(PathBuf::from(
                "/Users/z/Library/Application Support/Armageddon"
            ))
        );
    }

    #[test]
    fn each_choice_is_kept_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join(FILE);
        for chosen in [Appearance::Dark, Appearance::Light, Appearance::System] {
            write(&path, chosen).unwrap();
            assert_eq!(read(&path), chosen);
        }
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE], "no temporary file is left");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"format":1,"appearance":"system"}"#
        );
    }

    #[test]
    fn anything_wrong_reads_as_system() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        assert_eq!(read(&path), Appearance::System, "missing");
        for bad in [
            "not json".to_owned(),
            r#"{"format":2,"appearance":"dark"}"#.to_owned(),
            r#"{"format":1,"appearance":"sepia"}"#.to_owned(),
            r#"{"format":1}"#.to_owned(),
            format!(
                r#"{{"format":1,"appearance":"dark","pad":"{}"}}"#,
                "x".repeat(MAX_BYTES as usize)
            ),
        ] {
            fs::write(&path, &bad).unwrap();
            assert_eq!(
                read(&path),
                Appearance::System,
                "{}",
                bad.chars().take(40).collect::<String>()
            );
        }
        // Over the limit by trailing spaces alone, it is still too big.
        let padded = format!(
            "{}{}",
            r#"{"format":1,"appearance":"dark"}"#,
            " ".repeat(MAX_BYTES as usize)
        );
        fs::write(&path, padded).unwrap();
        assert_eq!(read(&path), Appearance::System, "too big");
        // Within the limit, a field it doesn't know is left be.
        fs::write(&path, r#"{"format":1,"appearance":"dark","pad":"x"}"#).unwrap();
        assert_eq!(read(&path), Appearance::Dark);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(read(&path), Appearance::System, "a folder in its place");
    }

    #[test]
    fn a_folder_it_cant_write_keeps_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("config");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
        let path = folder.join(FILE);
        assert!(write(&path, Appearance::Dark).is_err());
        assert_eq!(read(&path), Appearance::System);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
