use super::*;

#[test]
fn a_process_that_ends_without_reading_its_input_says_why() {
    // More than a pipe holds, so that writing it fails.
    let input = vec![b'x'; 512 * 1024];
    let stop = AtomicBool::new(false);
    for (script, want) in [
        (
            "echo 'error: unknown option' >&2; exit 2",
            "Claude Code exited with code 2: error: unknown option",
        ),
        (
            r#"echo '{"type":"result","subtype":"success","is_error":true,"result":"Credit balance is too low"}'; exit 1"#,
            "Credit balance is too low",
        ),
        ("exit 0", "Claude Code exited before finishing this turn."),
    ] {
        let error = fake(script, &input, TIMEOUT, &stop, |_| {}).unwrap_err();
        assert_eq!(error, want);
    }
}

#[test]
fn stderr_is_read_while_the_process_runs_and_its_end_is_kept() {
    // Far more than a pipe holds: a process that nobody listens to would hang.
    let script = "i=0; while [ $i -lt 4000 ]; do echo \"line $i of a long and boring log\" >&2; i=$((i+1)); done; echo 'error: at last' >&2; exit 1";
    let (stop, soon) = (AtomicBool::new(false), Duration::from_secs(60));
    let error = fake(script, b"data", soon, &stop, |_| {}).unwrap_err();
    assert_eq!(error, "Claude Code exited with code 1: error: at last");
}
