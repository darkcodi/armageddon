//! Only the very process that was written down may be ended, with everything it started.
use super::super::leftovers::{self, Process, end, record, started};
use super::*;
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader},
    os::unix::{
        ffi::OsStrExt,
        fs::symlink,
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Command, Stdio},
};

/// At the start of an app with one bridge, `old`.
fn find(bridges: &Path) -> Vec<Process> {
    leftovers::find(bridges, ["old"])
}

/// A process that leads a group like a bridge does, and the line it says when it is ready.
fn start(script: &str) -> (Child, String) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", script])
        .process_group(0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (child, line)
}
fn records(bridges: &Path) -> PathBuf {
    bridges.with_file_name("processes")
}

#[test]
fn a_left_over_bridge_ends_with_everything_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let bridges = dir.path().join("bridges");
    let (mut bridge, helper) = start("sleep 60 & echo $!; wait");
    let helper = helper.trim().parse().unwrap();
    record(&bridges, "mock", &bridge).unwrap();
    assert!(started(helper).is_ok());
    let ended = thread::spawn(move || bridge.wait().unwrap());
    let left = find(&bridges);
    assert_eq!(left.len(), 1);
    end(left, Duration::from_secs(10));
    assert_eq!(ended.join().unwrap().signal(), Some(libc::SIGTERM));
    assert!(started(helper).is_err());
    assert_eq!(fs::read_dir(records(&bridges)).unwrap().count(), 0);
}

/// A bridge of an earlier build, which didn't write down what it started. The bridge holds its
/// folder, with `number` or else its own number in the lock.
fn unrecorded(bridges: &Path, number: Option<u32>) -> (Child, PathBuf) {
    unrecorded_in(0, bridges, number)
}
fn unrecorded_in(group: i32, bridges: &Path, number: Option<u32>) -> (Child, PathBuf) {
    let folder = bridges.join("old");
    fs::create_dir_all(&folder).unwrap();
    let lock = folder.join("lock");
    let script = "
import fcntl, os, sys, time
lock = open(sys.argv[1], 'w')
fcntl.flock(lock, fcntl.LOCK_EX)
print(sys.argv[2] or os.getpid(), file=lock, flush=True)
print(flush=True)
time.sleep(60)
";
    let mut child = Command::new("python3")
        .args(["-I", "-c", script])
        .arg(&lock)
        .arg(number.map_or(String::new(), |n| n.to_string()))
        .process_group(group)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (child, lock)
}

#[test]
fn a_bridge_that_an_earlier_build_left_ends_too() {
    let dir = tempfile::tempdir().unwrap();
    let bridges = dir.path().join("bridges");
    let (mut bridge, _) = unrecorded(&bridges, None);
    // One that is written down as well is still one.
    record(&bridges, "old", &bridge).unwrap();
    assert_eq!(find(&bridges).len(), 1);
    fs::remove_dir_all(records(&bridges)).unwrap();
    let left = find(&bridges);
    assert_eq!(left.len(), 1);
    let ended = thread::spawn(move || bridge.wait().unwrap());
    end(left, Duration::from_secs(10));
    assert_eq!(ended.join().unwrap().signal(), Some(libc::SIGTERM));
    assert!(find(&bridges).is_empty());
}

#[test]
fn a_number_in_a_lock_can_be_another_process() {
    let dir = tempfile::tempdir().unwrap();
    let bridges = dir.path().join("bridges");
    let (mut stranger, _) = start("echo; exec sleep 60");
    // The bridge that had this number has ended, and its lock isn't held any more.
    let (mut holder, lock) = unrecorded(&bridges, Some(stranger.id()));
    let before = std::time::SystemTime::now() - Duration::from_secs(60);
    let file = fs::File::options().write(true).open(&lock).unwrap();
    file.set_modified(before).unwrap();
    assert!(find(&bridges).is_empty());
    holder.kill().unwrap();
    holder.wait().unwrap();
    fs::write(&lock, stranger.id().to_string()).unwrap();
    assert!(find(&bridges).is_empty());
    // A lock that is a link belongs to nobody here.
    let (mut holder, elsewhere) = unrecorded(&dir.path().join("elsewhere"), None);
    fs::remove_file(&lock).unwrap();
    symlink(elsewhere, &lock).unwrap();
    assert!(find(&bridges).is_empty());
    // The app gives each bridge a group of its own. This one belongs to whoever started it.
    let group = rustix::process::getpgrp().as_raw_pid();
    let (mut member, _) = unrecorded_in(group, &dir.path().join("member"), None);
    assert!(find(&dir.path().join("member")).is_empty());
    for child in [&mut stranger, &mut holder, &mut member] {
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn a_bridge_that_you_run_yourself_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let bridges = dir.path().join("bridges");
    let (mut bridge, _) = unrecorded(&bridges, None);
    let start = |mode, enabled| {
        let connection = Connection {
            credential: "old".into(),
            enabled,
            wire: Some(Box::new(Registration {
                mode,
                ..Default::default()
            })),
            ..Default::default()
        };
        let state = State {
            connections: vec![connection].into(),
            ..Default::default()
        };
        Manager::new(bridges.clone(), bounded(1).0, &state).leftovers
    };
    assert!(start(BridgeMode::Url, true).is_none());
    assert!(start(BridgeMode::Command, false).is_none());
    assert!(bridge.try_wait().unwrap().is_none());
    // The app is going to run this one itself.
    let ending = start(BridgeMode::Command, true).unwrap();
    assert_eq!(bridge.wait().unwrap().signal(), Some(libc::SIGTERM));
    ending.join().unwrap();
}

#[test]
fn no_bridge_starts_while_a_left_over_one_still_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _rx, env) = engine(dir.path());
    let connection = &mut Arc::make_mut(&mut app.state).connections[0];
    connection.wire.as_mut().unwrap().mode = BridgeMode::Url;
    let token = bridges::entry(bridges::SERVICE, &connection.credential).unwrap();
    token.set_password(env.token.expose()).unwrap();
    app.protocol.running.clear();
    let (ended, wait) = bounded::<()>(0);
    app.protocol.leftovers = Some(thread::spawn(move || {
        let _ = wait.recv();
    }));
    app.tick_bridges();
    assert!(app.protocol.running.is_empty());
    drop(ended);
    let limit = Instant::now() + Duration::from_secs(10);
    while app.protocol.running.is_empty() {
        assert!(Instant::now() < limit);
        thread::sleep(Duration::from_millis(5));
        app.tick_bridges();
    }
}

#[test]
fn a_bridge_that_does_not_stop_is_made_to() {
    let dir = tempfile::tempdir().unwrap();
    let bridges = dir.path().join("bridges");
    let (mut bridge, helper) = start("trap '' TERM; sleep 9 & echo $!; wait; sleep 9");
    record(&bridges, "mock", &bridge).unwrap();
    let ended = thread::spawn(move || bridge.wait().unwrap());
    end(find(&bridges), Duration::from_millis(100));
    assert_eq!(ended.join().unwrap().signal(), Some(libc::SIGKILL));
    assert!(started(helper.trim().parse().unwrap()).is_err());
}

#[test]
fn no_other_process_is_ever_ended() {
    let dir = tempfile::tempdir().unwrap();
    let bridges = dir.path().join("bridges");
    let (mut stranger, _) = start("echo; exec sleep 60");
    record(&bridges, "mock", &stranger).unwrap();
    let file = records(&bridges).join("mock");
    let good: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let changed = |field: &str, value: Value| {
        let mut record = good.clone();
        record[field] = value;
        record
    };
    // The number belongs to someone else now, in this boot or since another one.
    let later = changed("start", json!(good["start"].as_u64().unwrap() + 1));
    let mut unknown = good.clone();
    unknown.as_object_mut().unwrap().remove("boot");
    for record in [
        later.clone(),
        changed("boot", json!("another")),
        unknown,
        // Every process the person may end, the app's own group, and the system's first one.
        changed("pid", json!(-1)),
        changed("pid", json!(0)),
        changed("pid", json!(1)),
        json!("nonsense"),
    ] {
        fs::write(&file, record.to_string()).unwrap();
        assert!(find(&bridges).is_empty(), "{record}");
        assert!(!file.exists());
    }
    // It can also change hands while the app waits.
    let later: Process = serde_json::from_value(later).unwrap();
    end(vec![later], Duration::from_millis(50));
    assert!(stranger.try_wait().unwrap().is_none());
    stranger.kill().unwrap();
    // A process that has ended is gone, also before anyone asks for its status.
    let pid = stranger.id().try_into().unwrap();
    let limit = Instant::now() + Duration::from_secs(10);
    while started(pid).is_ok() {
        assert!(Instant::now() < limit);
        thread::sleep(Duration::from_millis(5));
    }
    stranger.wait().unwrap();
    assert!(started(pid).is_err());
}

#[test]
fn a_copy_of_a_profile_does_not_own_the_bridges() {
    let dir = tempfile::tempdir().unwrap();
    // Linux also takes names that aren't valid text, and tells them apart.
    let [first, copy]: [&[u8]; 2] = if cfg!(target_os = "linux") {
        [b"profile \xfe", b"profile \xff"]
    } else {
        [b"profile", b"copy"]
    };
    let [first, copy] = [first, copy].map(|name| {
        let bridges = dir.path().join(OsStr::from_bytes(name)).join("bridges");
        fs::create_dir_all(&bridges).unwrap();
        bridges
    });
    let (mut bridge, _) = start("echo; exec sleep 60");
    record(&first, "mock", &bridge).unwrap();
    fs::create_dir(records(&copy)).unwrap();
    fs::copy(records(&first).join("mock"), records(&copy).join("mock")).unwrap();
    assert!(find(&copy).is_empty());
    assert_eq!(fs::read_dir(records(&copy)).unwrap().count(), 0);
    // Another way to the same folder isn't a copy.
    let link = dir.path().join("link");
    symlink(first.parent().unwrap(), &link).unwrap();
    assert_eq!(find(&link.join("bridges")).len(), 1);
    bridge.kill().unwrap();
    bridge.wait().unwrap();
}

#[test]
fn a_linked_folder_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let kept = other.path().join("kept");
    fs::write(&kept, "").unwrap();
    let bridges = dir.path().join("bridges");
    symlink(other.path(), records(&bridges)).unwrap();
    assert!(find(&bridges).is_empty());
    assert!(kept.exists());
}

#[test]
fn a_link_does_not_lead_to_the_bridges_of_another_profile() {
    let dir = tempfile::tempdir().unwrap();
    let [other, bridges] = ["other", "mine"].map(|name| dir.path().join(name).join("bridges"));
    let (mut bridge, _) = unrecorded(&other, None);
    fs::create_dir(bridges.parent().unwrap()).unwrap();
    symlink(&other, &bridges).unwrap();
    assert!(find(&bridges).is_empty());
    fs::remove_file(&bridges).unwrap();
    fs::create_dir(&bridges).unwrap();
    symlink(other.join("old"), bridges.join("old")).unwrap();
    assert!(find(&bridges).is_empty());
    assert_eq!(find(&other).len(), 1);
    bridge.kill().unwrap();
    bridge.wait().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn a_program_name_cannot_forge_a_start() {
    use leftovers::from_stat;
    let stat = |name: &str, state: &str| {
        format!("42 ({name}) {state} 1 42 42 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 123 4")
    };
    for name in ["bridge", "a) S 1 (b", ") ) 5 5 5"] {
        assert_eq!(from_stat(&stat(name, "S")), Some(987_654));
        assert_eq!(from_stat(&stat(name, "Z")), None);
    }
    assert_eq!(from_stat("42 (cut"), None);
}
