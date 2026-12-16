//! Why the service's daemon last failed to start, for `armctl service status`: a small file
//! beside the agent log, under the default data folder (config.toml may be what failed, so not
//! the folder it names).
//!
//! Only the daemon a service manager runs as Armageddon's service writes it: under launchd, the
//! job with our label (`XPC_SERVICE_NAME`); under systemd, the process in our unit's cgroup. A
//! daemon run by hand, or by a test, never touches the person's data folder.
//!
//! On 78 or 69 the file is written; under launchd the daemon then exits 0, since `KeepAlive`
//! has no exit-code filter and would start it again every 30 s for ever (systemd's unit has
//! `RestartPreventExitStatus=78 69`). Each start removes the file first, so a later stop never
//! shows an earlier reason.

use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use armageddon_proto::local_api::paths::{LABEL, UNIT};
use serde::{Deserialize, Serialize};

/// The file, under the default data folder.
pub const EXIT_FILE: &str = "logs/armageddond.exit";

/// What the file holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitNote {
    /// 78 or 69.
    pub exit: u8,
    /// The daemon's own error: a file and a key, a folder, a port. Tokens masked.
    pub why: String,
    /// When, RFC 3339.
    pub at: String,
}

/// The service manager that runs this daemon as Armageddon's service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Launchd,
    Systemd,
}

/// Which manager runs this process as our service, if one does: `var` reads the environment,
/// `cgroup` gives `/proc/self/cgroup`'s text.
pub fn manager(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    cgroup: impl FnOnce() -> Option<String>,
) -> Option<Manager> {
    if var("XPC_SERVICE_NAME").is_some_and(|name| name == LABEL) {
        return Some(Manager::Launchd);
    }
    cgroup()
        .is_some_and(|text| in_unit(&text))
        .then_some(Manager::Systemd)
}

/// Whether a `/proc/self/cgroup` puts this process in our unit's own cgroup.
fn in_unit(cgroup: &str) -> bool {
    cgroup.lines().any(|line| {
        line.splitn(3, ':')
            .nth(2)
            .and_then(|path| path.rsplit('/').next())
            == Some(UNIT)
    })
}

/// Writes `note` to `file` whole or not at all: a temporary file beside it, then a rename. The
/// folder is made 0700, the file 0600.
pub fn write(file: &Path, note: &ExitNote) -> io::Result<()> {
    let folder = file
        .parent()
        .ok_or_else(|| io::Error::other("the exit file has no folder"))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let text = serde_json::to_vec(note).map_err(io::Error::other)?;
    let temporary = folder.join(".armageddond.exit.new");
    let _ = std::fs::remove_file(&temporary);
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    out.write_all(&text)?;
    out.sync_all()?;
    std::fs::rename(&temporary, file)
}

/// The note in `file`; `None` if there's none, or it can't be read or parsed, or it isn't for
/// 78 or 69.
pub fn read(file: &Path) -> Option<ExitNote> {
    let bytes = std::fs::read(file).ok()?;
    let note: ExitNote = serde_json::from_slice(&bytes).ok()?;
    matches!(note.exit, 69 | 78).then_some(note)
}

/// Removes the file, if it's there.
pub fn remove(file: &Path) {
    let _ = std::fs::remove_file(file);
}

/// The file under the data folder `data`.
pub fn file_in(data: &Path) -> PathBuf {
    data.join(EXIT_FILE)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn none(_: &str) -> Option<std::ffi::OsString> {
        None
    }

    #[test]
    fn our_launchd_job_or_our_unit_s_cgroup_is_the_service_and_nothing_else_is() {
        let label = |name: &str| (name == "XPC_SERVICE_NAME").then(|| LABEL.into());
        assert_eq!(manager(label, || None), Some(Manager::Launchd));
        let other = |name: &str| (name == "XPC_SERVICE_NAME").then(|| "com.other".into());
        assert_eq!(manager(other, || None), None);
        let unit =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/armageddond.service\n";
        assert_eq!(
            manager(none, || Some(unit.to_owned())),
            Some(Manager::Systemd)
        );
        for elsewhere in [
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-term.scope\n",
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/armageddond.service/x\n",
            "0::/armageddond.service.d\n",
            "",
        ] {
            assert_eq!(
                manager(none, || Some(elsewhere.to_owned())),
                None,
                "{elsewhere}"
            );
        }
        // cgroup v1: a line for each controller.
        let v1 = "12:pids:/user.slice\n1:name=systemd:/user.slice/user@1000.service/armageddond.service\n";
        assert!(in_unit(v1));
    }

    #[test]
    fn a_note_is_written_whole_and_read_back_and_anything_else_is_none() {
        let root = tempfile::tempdir().unwrap();
        let file = file_in(root.path());
        let note = ExitNote {
            exit: 78,
            why: "/x/config.toml: `colour` isn't a key it knows".to_owned(),
            at: "2026-12-16T10:00:00Z".to_owned(),
        };
        write(&file, &note).unwrap();
        assert_eq!(read(&file), Some(note.clone()));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
        let names: Vec<_> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["armageddond.exit"], "no temporary file left");
        for broken in [
            r#"{"exit":78,"why":"half"#,
            r#"{"exit":78,"at":"2026-12-16T10:00:00Z"}"#,
            r#"{"exit":70,"why":"x","at":"2026-12-16T10:00:00Z"}"#,
            "",
        ] {
            std::fs::write(&file, broken).unwrap();
            assert_eq!(read(&file), None, "{broken}");
        }
        remove(&file);
        assert_eq!(read(&file), None);
    }
}
