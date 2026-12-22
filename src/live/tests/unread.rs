//! The app, started by a program or from a terminal that is gone by now.
use super::start::Window;
use std::{fs::File, io, process::Command};

#[test]
fn a_start_error_is_shown_when_nobody_reads_stderr() {
    const CHILD: &str = "ARMAGEDDON_TEST_UNREAD";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let lock = File::create(dir.path().join("workspace.lock")).unwrap();
        lock.try_lock().unwrap();
        Window::open(dir.path(), None).wait("This workspace is already open.");
        println!("The window shows it");
        return;
    }
    let (reader, stderr) = io::pipe().unwrap();
    drop(reader);
    let test = "live::tests::unread::a_start_error_is_shown_when_nobody_reads_stderr";
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .stderr(stderr)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{said}");
    assert!(said.contains("The window shows it"), "{said}");
}
