//! `config.toml` (plan §3.2): what the daemon needs before its database opens, and nothing else.
//!
//! ```toml
//! data_dir = "~/Armageddon"   # an absolute path, or one under ~/
//! port = 47821                # the loopback port bridges push to; 0 takes a free one
//! ```
//!
//! - **Where:** `$XDG_CONFIG_HOME/armageddon/config.toml` (or `~/.config/armageddon/…`) on
//!   Linux, `~/Library/Application Support/Armageddon/config.toml` on macOS. `--config` names
//!   another.
//! - **Precedence:** a flag over the file, the file over the default.
//! - **No file** is the defaults. A key it doesn't know, or a value it can't use, is a
//!   configuration it can't use (exit 78), and the error names the key.
//! - **Not here:** the socket. The app and `armctl` find it by `local_api::paths` alone, so a
//!   socket moved here would leave them knocking on the old one. The rest of the settings live
//!   in the database.
//! - **As a service** (`armctl service install`), the daemon runs with no flags, so this file
//!   says everything. On Linux it runs while you're logged in: `loginctl enable-linger` keeps
//!   it running after you log out, which is the person's call and never armctl's. On macOS its
//!   log stays `~/Library/Application Support/Armageddon/logs/armageddond.log` even when
//!   `data_dir` moves the data.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use armageddon_proto::local_api::paths::Os;

/// The file's name, in its folder.
pub const FILE: &str = "config.toml";

/// What a config file says. A key it leaves out is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileConfig {
    pub data_dir: Option<PathBuf>,
    pub port: Option<u16>,
}

/// Why a config file can't be used. Each names the file, and the key where there is one.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{}: couldn't read it: {error}", file.display())]
    Read {
        file: PathBuf,
        error: std::io::Error,
    },
    #[error("{}: {message}", file.display())]
    Syntax { file: PathBuf, message: String },
    #[error("{}: `{key}` isn't a key it knows; it knows `data_dir` and `port`", file.display())]
    UnknownKey { file: PathBuf, key: String },
    #[error("{}: `{key}` {why}", file.display())]
    Value {
        file: PathBuf,
        key: &'static str,
        why: &'static str,
    },
}

/// Where the config file is on `os`, reading the environment through `var`. `None` with no
/// HOME to put it under.
pub fn default_file(os: Os, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let folder = match os {
        Os::Linux => absolute("XDG_CONFIG_HOME")
            .or_else(|| absolute("HOME").map(|h| h.join(".config")))?
            .join("armageddon"),
        Os::MacOs => absolute("HOME")?.join("Library/Application Support/Armageddon"),
    };
    Some(folder.join(FILE))
}

/// Reads `file`. A file that isn't there is the defaults, unless `must_exist` (it was named by
/// `--config`). `home` expands a `data_dir` under `~/`.
pub fn read(file: &Path, must_exist: bool, home: Option<&Path>) -> Result<FileConfig, ConfigError> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !must_exist => {
            return Ok(FileConfig::default());
        }
        Err(error) => {
            return Err(ConfigError::Read {
                file: file.to_owned(),
                error,
            });
        }
    };
    parse(file, &text, home)
}

/// Reads a config file's text; `file` names it in errors.
pub fn parse(file: &Path, text: &str, home: Option<&Path>) -> Result<FileConfig, ConfigError> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        let line = e
            .span()
            .and_then(|span| text.get(..span.start))
            .map_or(1, |before| before.matches('\n').count() + 1);
        ConfigError::Syntax {
            file: file.to_owned(),
            message: format!("line {line}: {}", e.message().trim_end()),
        }
    })?;
    let value = |key: &'static str, why: &'static str| ConfigError::Value {
        file: file.to_owned(),
        key,
        why,
    };
    let mut config = FileConfig::default();
    for (key, item) in &table {
        match key.as_str() {
            "data_dir" => {
                const WHY: &str = "must be an absolute path, or one under ~/";
                let text = item.as_str().ok_or_else(|| value("data_dir", WHY))?;
                let path = match (text.strip_prefix("~/"), home) {
                    (Some(rest), Some(home)) => home.join(rest),
                    (Some(_), None) => {
                        return Err(value("data_dir", "is under ~/, and HOME isn't set"));
                    }
                    (None, _) => PathBuf::from(text),
                };
                if !path.is_absolute() {
                    return Err(value("data_dir", WHY));
                }
                config.data_dir = Some(path);
            }
            "port" => {
                let port = item
                    .as_integer()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or_else(|| value("port", "must be a whole number from 0 to 65535"))?;
                config.port = Some(port);
            }
            _ => {
                return Err(ConfigError::UnknownKey {
                    file: file.to_owned(),
                    key: key.clone(),
                });
            }
        }
    }
    Ok(config)
}

/// A flag over the file, the file over the default.
pub fn choose<T>(
    flag: Option<T>,
    file: Option<T>,
    default: impl FnOnce() -> Option<T>,
) -> Option<T> {
    flag.or(file).or_else(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.into())
        }
    }

    fn parsed(text: &str) -> Result<FileConfig, String> {
        parse(
            Path::new("/c/config.toml"),
            text,
            Some(Path::new("/home/z")),
        )
        .map_err(|e| e.to_string())
    }

    #[test]
    fn it_lives_in_the_config_folder() {
        let linux = |pairs| default_file(Os::Linux, env(pairs));
        assert_eq!(
            linux(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/home/z")]).unwrap(),
            Path::new("/x/armageddon/config.toml")
        );
        assert_eq!(
            linux(&[("XDG_CONFIG_HOME", "x"), ("HOME", "/home/z")]).unwrap(),
            Path::new("/home/z/.config/armageddon/config.toml")
        );
        assert_eq!(linux(&[]), None);
        assert_eq!(
            default_file(
                Os::MacOs,
                env(&[("HOME", "/Users/z"), ("XDG_CONFIG_HOME", "/x")])
            )
            .unwrap(),
            Path::new("/Users/z/Library/Application Support/Armageddon/config.toml")
        );
    }

    #[test]
    fn it_reads_its_two_keys() {
        assert_eq!(parsed(""), Ok(FileConfig::default()));
        assert_eq!(
            parsed("data_dir = \"/d\"\nport = 0\n"),
            Ok(FileConfig {
                data_dir: Some(PathBuf::from("/d")),
                port: Some(0)
            })
        );
        assert_eq!(
            parsed("data_dir = \"~/Armageddon\"").unwrap().data_dir,
            Some(PathBuf::from("/home/z/Armageddon"))
        );
    }

    #[test]
    fn what_it_can_t_use_names_the_key() {
        let cases = [
            ("colour = 1", "`colour` isn't a key it knows"),
            ("[colour]\nred = 1", "`colour` isn't a key it knows"),
            ("port = \"x\"", "`port` must be a whole number"),
            ("port = 65536", "`port` must be a whole number"),
            ("port = -1", "`port` must be a whole number"),
            ("data_dir = \"d\"", "`data_dir` must be an absolute path"),
            ("data_dir = 1", "`data_dir` must be an absolute path"),
            ("port = ", "/c/config.toml: line 1: "),
        ];
        for (text, says) in cases {
            let e = parsed(text).unwrap_err();
            assert!(e.starts_with("/c/config.toml: "), "{text}: {e}");
            assert!(e.contains(says), "{text}: {e}");
        }
        let no_home = parse(Path::new("/c"), "data_dir = \"~/d\"", None).unwrap_err();
        assert!(
            no_home.to_string().contains("`data_dir` is under ~/"),
            "{no_home}"
        );
    }

    #[test]
    fn no_file_is_the_defaults_unless_it_was_named() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("config.toml");
        assert_eq!(read(&missing, false, None).unwrap(), FileConfig::default());
        assert!(matches!(
            read(&missing, true, None),
            Err(ConfigError::Read { .. })
        ));
    }

    #[test]
    fn a_flag_wins_over_the_file_and_the_file_over_the_default() {
        assert_eq!(choose(Some(1), Some(2), || Some(3)), Some(1));
        assert_eq!(choose(None, Some(2), || Some(3)), Some(2));
        assert_eq!(choose(None, None, || Some(3)), Some(3));
        assert_eq!(choose::<u8>(None, None, || None), None);
    }
}
