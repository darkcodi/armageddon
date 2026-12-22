//! The hook as Claude Code starts it.
use super::*;
use std::{
    fs,
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};

/// Claude Code goes on with the call after any other exit code.
#[test]
fn a_refusal_that_nobody_reads_blocks_the_call() {
    const CHILD: &str = "ARMAGEDDON_TEST_UNREAD";
    if let Some(ended) = std::env::var_os(CHILD) {
        // Ends once nobody reads the output anymore.
        read_input().unwrap();
        let code = run(Args {
            kind: "unknown".into(),
            capability: "read_only".into(),
            write_dirs: vec![],
            deny_read: vec![],
            api_socket: None,
            allow_tools: vec![],
            allow_mcps: vec![],
        });
        fs::write(ended, format!("{code:?}")).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ended = dir.path().join("ended");
    let test = "backend::claude::hook::tests::a_refusal_that_nobody_reads_blocks_the_call";
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, &ended)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The test program says this before it runs the test.
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(stdout.any(|line| line.unwrap() == "running 1 test"));
    drop(stdout);
    drop(child.stderr.take());
    drop(child.stdin.take());
    child.wait().unwrap();
    let code = fs::read_to_string(ended).expect("the hook crashed");
    assert_eq!(code, format!("{:?}", ExitCode::from(2)));
}
