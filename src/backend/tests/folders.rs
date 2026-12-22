//! Which folders agents may be given.
use super::*;
use std::{fs, path::PathBuf, process::Command as Program};

/// A program of its own, because its home folder is a link.
#[test]
fn a_linked_home_doesnt_open_its_credential_folders() {
    const DISK: &str = "ARMAGEDDON_TEST_DISK";
    let test = "backend::tests::folders::a_linked_home_doesnt_open_its_credential_folders";
    let Some(disk) = std::env::var_os(DISK).map(PathBuf::from) else {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::os::unix::fs::symlink("disk", root.join("home")).unwrap();
        // The other home has no such folder yet.
        for folders in [&["me/pay", "me/.ssh/keys"][..], &["you/pay"]] {
            let (home, _) = folders[0].split_once('/').unwrap();
            for folder in folders {
                fs::create_dir_all(root.join("disk").join(folder)).unwrap();
            }
            let disk = root.join("disk").join(home);
            let status = Program::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env(DISK, &disk)
                .env("HOME", root.join("home").join(home))
                .status()
                .unwrap();
            assert!(status.success());
            // A name that no test has would pass without running anything.
            assert!(disk.join("ran").exists(), "There is no test {test}");
        }
        return;
    };
    fs::write(disk.join("ran"), "").unwrap();
    let home = crate::runtime::cli::home().unwrap();
    let mut s = seeded();
    let mut grant = |path: &std::path::Path| {
        s.command(Command::Grant(1, path.display().to_string(), true))?;
        Ok::<_, String>(s.streams[0].folders.clone())
    };
    let mut closed = vec![
        home.join(".ssh"),
        disk.join(".ssh/keys"),
        disk.clone(),
        disk.parent().unwrap().into(),
    ];
    closed.retain(|path| path.exists());
    for path in closed {
        let e = grant(&path).unwrap_err();
        assert!(e.contains("outside credential directories"), "{e}");
    }
    let open = disk.join("pay").display().to_string();
    assert_eq!(grant(&home.join("pay")).unwrap(), [open]);
}
