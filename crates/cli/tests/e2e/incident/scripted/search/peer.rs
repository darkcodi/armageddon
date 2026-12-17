//! Like decide::plain_client, say "app" from a different executable. Only
//! the peer check distinguishes this reader from the approving process.
use super::*;

const SOCKET: &str = "ARMAGEDDON_E2E_INCIDENT_SOCKET";
const SESSION: &str = "ARMAGEDDON_E2E_INCIDENT_SESSION";
const FINISHED: &str = "ARMAGEDDON_E2E_INCIDENT_FINISHED";
const ASK: &str = "ARMAGEDDON_E2E_INCIDENT_ASK";

pub(super) async fn verify(e: &E2e, session: &str, ask: Option<&str>, finished: bool) {
    let reader = e.path("incident-reader");
    if !reader.exists() {
        std::fs::copy(std::env::current_exe().unwrap(), &reader).unwrap();
    }
    let mut command = tokio::process::Command::new(reader);
    command
        .env_clear()
        .env(SOCKET, e.socket())
        .env(SESSION, session)
        .args([
            "--exact",
            "incident::scripted::search::peer::reader",
            "--ignored",
            "--nocapture",
        ])
        .kill_on_drop(true);
    if finished {
        command.env(FINISHED, "1");
    }
    if let Some(id) = ask {
        command.env(ASK, id);
    }
    let output = tokio::time::timeout(Duration::from_secs(30), output(&mut command))
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("@@withheld@@"));
}

/// Runs `command` to completion. A sibling test in this process that forks
/// while the copy is being written holds its write descriptor until that
/// child execs, and Linux refuses to exec a file open for writing (ETXTBSY).
/// Renaming keeps the inode, so wait briefly for the descriptor to close.
async fn output(command: &mut tokio::process::Command) -> std::process::Output {
    for _ in 0..BUSY_TRIES {
        match command.output().await {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            result => return result.unwrap(),
        }
    }
    panic!("the peer executable stayed busy for {BUSY_TRIES} tries")
}

const BUSY_TRIES: u32 = 100;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_copy_still_open_for_writing_runs_once_released() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("busy-peer");
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    // A writer the child of a concurrent fork would still hold.
    let writer = std::fs::OpenOptions::new().write(true).open(&copy).unwrap();
    let mut command = tokio::process::Command::new(&copy);
    command
        .args(["--exact", "no::such::test"])
        .env_clear()
        .kill_on_drop(true);
    assert_eq!(
        command.output().await.unwrap_err().kind(),
        std::io::ErrorKind::ExecutableFileBusy
    );
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(writer);
    });
    assert!(output(&mut command).await.status.success());
    release.await.unwrap();
}

// Prompt parameters are encoded as text. The transcript's bridge
// tool stores a JSON value. Both must be withheld in their entirety.
fn withheld(view: &Value) -> usize {
    match view {
        Value::Array(items) => items.iter().map(withheld).sum(),
        Value::Object(fields) => {
            if let Some(params) = fields.get("params") {
                assert!(params == &json!({"withheld":true}) || params == r#"{"withheld":true}"#);
                1
            } else {
                fields.values().map(withheld).sum()
            }
        }
        _ => 0,
    }
}

#[tokio::test]
#[ignore = "run by the search story as a separate non-Decide peer"]
async fn reader() {
    let Some(socket) = std::env::var_os(SOCKET) else {
        return;
    };
    let session = std::env::var(SESSION).unwrap();
    let ask = std::env::var(ASK).ok();
    let mut api = Api::connect(std::path::Path::new(&socket)).await;
    assert_eq!(
        api.call("agents.incident_settings", json!({"bridge":"splunk"}))
            .await["error"]["code"],
        "forbidden"
    );
    let finished = std::env::var_os(FINISHED).is_some();
    let check = |v: Value| {
        let text = v.to_string();
        assert!(!text.contains(QUERY));
        assert_eq!(withheld(&v), usize::from(ask.is_some()));
        if finished {
            assert!(text.contains(REPORT));
        }
        if let Some(id) = &ask {
            assert!(text.contains(id));
        }
    };
    if !finished {
        let id = ask.as_ref().unwrap();
        check(
            api.ok("agents.waiting", json!({"session":session,"ask":id}))
                .await,
        );
        for topic in ["agents", "inbox"] {
            check(api.ok("subscribe", json!({"topic":topic})).await);
        }
    } else {
        check(
            api.ok("agents.transcript", json!({"session":session}))
                .await,
        );
    }
    check(api.ok("agents.get", json!({"session":session})).await);
    check(
        api.ok("subscribe", json!({"topic":format!("agent:{session}")}))
            .await,
    );
    println!("@@withheld@@");
}
