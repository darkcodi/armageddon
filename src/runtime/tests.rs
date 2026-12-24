use super::*;
use crate::domain::{Event, Message, Workspace};
use std::{fs, os::unix::fs::PermissionsExt, sync::atomic::Ordering};

mod events;
mod failures;

fn fixture(role: &str) -> AgentInput {
    AgentInput {
        role: role.into(),
        streams: vec![Workspace {
            id: 2,
            folder: "private".into(),
            ..Default::default()
        }],
        events: vec![Event {
            id: 1,
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn parse(input: &AgentInput, answer: Value) -> Result<AgentOutput, String> {
    validate(answer, &contract(input).1, input)
}

#[test]
fn scope_and_shape_are_enforced_for_each_role() {
    let mut input = fixture("Sort");
    let route = json!({"event":1,"links":[2],"propose":"","group":"","proposal_key":"","reason":"Same issue"});
    let answer = |routing: Value| json!({"routing":routing,"text":"Done"});
    assert!(parse(&input, answer(json!([route]))).is_ok());
    assert!(parse(&input, answer(json!([]))).is_err());
    assert!(parse(&input, answer(json!([route, route]))).is_err());
    assert!(parse(&input, answer(json!([{"event":1}]))).is_err());
    input.streams[0].archived = true;
    assert!(parse(&input, answer(json!([route]))).is_err());
    input.role = "Hat".into();
    assert!(parse(&input, answer(json!([]))).is_ok());
    input.role = "Subagent".into();
    assert!(parse(&input, answer(json!([]))).is_err());
    assert!(parse(&input, json!({"text":"Result"})).is_ok());
    input.role = "Lead".into();
    let mut lead = json!({"text":"Investigating","reads":[{"kind":"thread","event":1,"body":""}],
        "actions":[],"tasks":[{"label":"Verify release","task":"Review","capability":"read_only"}],"withdrawals":[],"archive":false,"guidelines":[],"updates":[]});
    assert!(parse(&input, lead.clone()).is_err());
    input.capabilities.insert(1, vec!["read:thread".into()]);
    assert!(parse(&input, lead.clone()).is_ok());
    lead["tasks"][0]["role"] = json!("Lead");
    assert!(parse(&input, lead.clone()).is_err());
    lead["tasks"] = json!([]);
    lead["actions"] = lead["reads"].take();
    lead["reads"] = json!([]);
    assert!(parse(&input, lead).is_err());
}

#[test]
fn context_omits_private_metadata_and_filters_file_access() {
    let mut input = fixture("Subagent");
    input.capability = SubagentCapability::WriteFolders;
    input.history.push(Message {
        stream: 123,
        text: "private".into(),
        ..Default::default()
    });
    input.events[0].data.target = json!({"private":true});
    input.events[0].data.url = "private".into();
    input
        .files
        .insert("src/lib.rs".into(), "private-file-body".into());
    assert!(context(&input, None, None).is_err());
    input.settings.tools.insert("Edit".into(), Policy::Ask);
    let text = String::from_utf8(context(&input, None, None).unwrap()).unwrap();
    assert!(!text.contains("private"));
    let answer = |path: &str| json!({"text":"Updated","edits":[{"path":path,"content":"new"}]});
    assert!(parse(&input, answer("../secret")).is_err());
    assert!(parse(&input, answer("src/lib.rs")).is_err());
    assert!(!text.contains("private-file-body"));
    let snapshot = files::Snapshot::prepare(&input).unwrap().unwrap();
    assert_eq!(snapshot.tools, ["Read", "Grep", "Glob", "Edit"]);
    fs::write(snapshot.root.join("src/lib.rs"), "new").unwrap();
    assert_eq!(snapshot.changes(&input).unwrap()["src/lib.rs"], "new");
    input.role = "Lead".into();
    assert!(context(&input, None, None).is_err());
}

#[test]
fn metadata_discovery_does_not_launch_or_expose_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    let marker = dir.path().join("started");
    fs::write(&path,json!({"mcpServers":{"sample":{"command":"touch","args":[marker],"env":{"key":"private"}},"bad\nname":{}}}).to_string()).unwrap();
    assert_eq!(server_names(&path).unwrap(), ["sample"]);
    assert!(!marker.exists());
    fs::write(&path, "private").unwrap();
    assert!(!server_names(&path).unwrap_err().contains("private"));
}

/// Writes a program that a test can start at once. Only `cp` ever has it open for writing. This
/// process would share its own handle with whatever another test starts at that moment, and the
/// system doesn't run a program that is still open.
pub(crate) fn program(path: &Path, text: &str) {
    let draft = path.with_extension("draft");
    fs::write(&draft, text).unwrap();
    fs::set_permissions(&draft, fs::Permissions::from_mode(0o700)).unwrap();
    let mut copy = std::process::Command::new("/bin/cp");
    assert!(
        copy.arg("-p")
            .arg(&draft)
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
    fs::remove_file(draft).unwrap();
}

fn fake(
    script: &str,
    input: &[u8],
    timeout: Duration,
    stop: &AtomicBool,
    progress: impl FnMut(&str),
) -> Result<Value, String> {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("claude");
    program(&exe, &format!("#!/bin/sh\nset -eu\n{script}\n"));
    let turn = process::Turn {
        session: None,
        files: None,
        executable: exe.as_os_str(),
        system: "contract",
        input,
        schema: &json!({}),
        timeout,
    };
    process::invoke(turn, stop, progress)
}

#[test]
fn restricted_cli_streams_progress_and_only_accepts_a_final_structured_result() {
    let mut progress = String::new();
    let stop = AtomicBool::new(false);
    let result=fake(r#"
test "$PWD" = "$TMPDIR"
for opt in --safe-mode --restricted --strict-mcp-config --no-session-persistence --disable-slash-commands; do
    case " $* " in *" $opt "*) ;; *) exit 1 ;; esac
done
case "$*" in *PRIVATE*|*--max-budget-usd*) exit 2 ;; esac
while [ "$1" != --tools ]; do shift; done
test "$2" = ''
test "$(cat)" = PRIVATE
printf '%s\n' '{"type":"stream_event","event":{"delta":{"partial_json":"chunk"}}}'
printf '%s' '{"type":"result","subtype":"success","is_error":false,"structured_output":{"text":"ok"}}'
"#,b"PRIVATE",TIMEOUT,&stop,|s| progress.push_str(s)).unwrap();
    assert_eq!(result["text"], "ok");
    assert_eq!(progress, "chunk");
    for script in [
        "echo PRIVATE",
        "echo '{\"type\":\"assistant\"}'",
        "echo '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"structured_output\":{}}'",
    ] {
        assert!(
            !fake(script, b"data", TIMEOUT, &stop, |_| {})
                .unwrap_err()
                .contains("PRIVATE")
        );
    }
}

#[test]
fn cancellation_and_deadline_work_even_with_a_blocked_pipe() {
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let err = fake(
        "sleep 20",
        &vec![b'x'; 512 * 1024],
        Duration::from_millis(80),
        &stop,
        |_| {},
    )
    .unwrap_err();
    assert!(err.contains("timed out"));
    let err = fake(
        r#"
sleep 20 &
printf '%s\n' '{"type":"stream_event","event":{"delta":{"text":"ready"}}}'
wait
"#,
        b"data",
        Duration::from_secs(5),
        &stop,
        |_| stop.store(true, Ordering::Release),
    )
    .unwrap_err();
    assert!(err.contains("Cancelled"));
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn mcp_requires_an_exact_ask_key_and_reviewable_payload() {
    let mut input = fixture("Lead");
    let answer = |body: Value| json!({"text":"List tools","reads":[{"kind":"mcp:local","event":0,"body":body.to_string()}],"actions":[],"withdrawals":[],"archive":false,"tasks":[],"guidelines":[],"updates":[]});
    let list = answer(json!({"tool":"","arguments":{}}));
    for mode in [Policy::Never, Policy::Always, Policy::Countdown(1)] {
        input.settings.tools.insert("mcp:local".into(), mode);
        assert!(parse(&input, list.clone()).is_err());
        assert!(
            !String::from_utf8(context(&input, None, None).unwrap())
                .unwrap()
                .contains("mcp:local")
        );
    }
    input.settings.tools.insert("mcp:local".into(), Policy::Ask);
    assert!(parse(&input, list).is_ok());
    assert!(
        parse(
            &input,
            answer(json!({"tool":"","arguments":{"unsafe":"extra"}}))
        )
        .is_err()
    );
    assert!(
        parse(
            &input,
            answer(json!({"tool":"get","arguments":{},"command":"bad"}))
        )
        .is_err()
    );
    assert!(
        parse(
            &input,
            answer(json!({"tool":"get","arguments":{"query":"hello"}}))
        )
        .is_ok()
    );
}

#[test]
fn guideline_changes_must_cite_the_current_revision() {
    let mut input = fixture("Lead");
    input.guidelines.push(crate::domain::Guideline {
        scope: crate::domain::GuidelineScope::all(),
        id: 12,
        name: "Release rule".into(),
        revision: 3,
        text: "Old".into(),
    });
    let visible: Value = serde_json::from_slice(&context(&input, None, None).unwrap()).unwrap();
    assert_eq!(
        visible["guidelines"][0],
        json!({"id":12,"revision":3,"name":"Release rule","text":"Old"})
    );
    let answer = |updates: Value| {
        json!({"text":"Review","reads":[],"actions":[],"withdrawals":[],"archive":false,
        "tasks":[],"guidelines":[],"updates":updates})
    };
    let update = json!({"id":12,"revision":3,"text":"Revised"});
    assert!(parse(&input, answer(json!([update]))).is_ok());
    assert!(parse(&input, answer(json!([update, update]))).is_err());
    input.guidelines[0].revision += 1;
    assert!(parse(&input, answer(json!([update]))).is_err());
}

#[test]
fn reject_unexpected_runtime_tools_even_if_result_would_be_valid() {
    let error = fake(
        r#"
echo '{"type":"system","subtype":"init","tools":["StructuredOutput","Bash"],"mcp_servers":[]}'
echo '{"type":"result","subtype":"success","is_error":false,"structured_output":{"text":"ok"}}'
"#,
        b"{}",
        TIMEOUT,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap_err();
    assert!(error.contains("unexpected tools"));
}

#[test]
fn builtin_proposals_are_lead_only_and_require_individual_review() {
    let mut input = fixture("Lead");
    let answer = |kind: &str, body: &str| {
        json!({"text":"Review this request","reads":[{"event":0,"kind":kind,"body":body}],
        "actions":[],"withdrawals":[],"archive":false,"tasks":[],"guidelines":[],"updates":[]})
    };
    for (kind, body) in [
        ("WebSearch", "Rust test assertions"),
        ("WebFetch", "https://example.org/docs"),
        ("Bash", "wc -l lib.rs"),
    ] {
        let request = answer(kind, body);
        for mode in [Policy::Never, Policy::Always, Policy::Countdown(10)] {
            input.settings.tools.insert(kind.into(), mode);
            assert!(parse(&input, request.clone()).is_err());
        }
        input.settings.tools.insert(kind.into(), Policy::Ask);
        assert!(parse(&input, request.clone()).is_ok());
        let mut wrong = request.clone();
        wrong["reads"][0]["event"] = json!(1);
        assert!(parse(&input, wrong).is_err());
        input.role = "Subagent".into();
        assert!(parse(&input, request).is_err());
        input.role = "Lead".into();
    }
    for url in [
        "http://example.org",
        "https://localhost",
        "https://127.0.0.1",
        "https://user:password@example.org",
        "file:///etc/passwd",
    ] {
        assert!(parse(&input, answer("WebFetch", url)).is_err());
    }
}

#[test]
fn new_source_files_require_write_capability_and_permission() {
    let mut input = fixture("Subagent");
    input.capability = SubagentCapability::WriteFolders;
    input.settings.tools.insert("Edit".into(), Policy::Ask);
    input.files.insert("lib.rs".into(), "old".into());
    for mode in [
        Policy::Never,
        Policy::Always,
        Policy::Countdown(5),
        Policy::Ask,
    ] {
        input.settings.tools.insert("Write".into(), mode);
        let snapshot = files::Snapshot::prepare(&input).unwrap().unwrap();
        fs::write(snapshot.root.join("new.rs"), "fn sample() {}").unwrap();
        assert_eq!(snapshot.tools.contains(&"Write"), mode == Policy::Ask);
        assert_eq!(snapshot.changes(&input).is_ok(), mode == Policy::Ask);
    }
    for path in ["new.bin", ".git/config.rs", "dir/.hidden.rs"] {
        let snapshot = files::Snapshot::prepare(&input).unwrap().unwrap();
        let dest = snapshot.root.join(path);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(dest, "fn sample() {}").unwrap();
        assert!(snapshot.changes(&input).is_err());
    }
    let snapshot = files::Snapshot::prepare(&input).unwrap().unwrap();
    std::os::unix::fs::symlink("lib.rs", snapshot.root.join("new.rs")).unwrap();
    assert!(snapshot.changes(&input).is_err());
    input.files.clear();
    assert!(files::Snapshot::prepare(&input).unwrap().is_none());
}

#[test]
fn sorting_validates_group_keys_titles_and_visible_pending_revisions() {
    let mut input = fixture("Sort");
    input.events[0].revision = 7;
    input.events.push(Event {
        id: 3,
        ..Default::default()
    });
    input.pending_streams.push(crate::domain::PendingStream {
        key: "pending_42_2".into(),
        title: "Timeouts".into(),
        snippets: vec!["Sample".into()],
        ..Default::default()
    });
    let decision = |id: u64, key: &str, name: &str| json!({"event":id,"links":[],"proposal_key":key,"propose":name,"group":"","reason":"Timed out"});
    let run = |a: Value, b: Value| parse(&input, json!({"text":"","routing":[a,b]}));
    let first = decision(1, "new_1", "");
    let second = decision(3, "new_1", "Checkout");
    let result = run(first.clone(), second.clone()).unwrap();
    assert_eq!(result.routing[0].event_revision, 7);
    assert_eq!(result.routing[0].propose, "Checkout");
    assert!(run(decision(1, "pending_42_2", ""), second.clone()).is_ok());
    for bad in [
        decision(1, "new_1", "Different"),
        decision(1, "new_2", ""),
        decision(1, "pending_42_1", ""),
        decision(1, "pending_42_2", "Rename"),
        decision(1, "", "Missing key"),
        decision(1, "new_", "Invalid"),
    ] {
        assert!(run(bad, second.clone()).is_err());
    }
    let mut mixed = first;
    mixed["links"] = json!([2]);
    assert!(run(mixed, second).is_err());
    input.events[0].removed_links.push(2);
    let ctx = || serde_json::from_slice::<Value>(&context(&input, None, None).unwrap()).unwrap();
    assert_eq!(ctx()["pending_streams"][0]["snippets"][0], "Sample");
    assert_eq!(ctx()["events"][0]["removed_links"], json!([2]));
    input.role = "Lead".into();
    let other: Value = serde_json::from_slice(&context(&input, None, None).unwrap()).unwrap();
    assert!(
        other.get("pending_streams").is_none()
            && other.get("corrections").is_none()
            && other["events"][0].get("removed_links").is_none()
    );
}

#[test]
fn a_new_workstream_has_one_group_for_all_its_events() {
    let mut input = fixture("Sort");
    input.events.push(Event {
        id: 3,
        ..Default::default()
    });
    input.streams[0].group = "Payments".into();
    let decision = |id: u64, key: &str, name: &str, group: &str| json!({"event":id,"links":[],"proposal_key":key,"propose":name,"group":group,"reason":"Timed out"});
    let run = |a: Value, b: Value| parse(&input, json!({"text":"","routing":[a,b]}));

    // Given once, it counts for each event of the new workstream.
    let named = decision(3, "new_1", "Checkout", " Payments ");
    let result = run(decision(1, "new_1", "", ""), named.clone()).unwrap();
    let groups: Vec<_> = result.routing.iter().map(|r| r.group.as_str()).collect();
    assert_eq!(groups, ["Payments", "Payments"]);
    for bad in [
        decision(1, "new_1", "", "Billing"),
        decision(1, "", "", "Payments"),
        decision(1, "new_2", "Other", "Two\nlines"),
    ] {
        assert!(run(bad.clone(), named.clone()).is_err(), "{bad}");
    }
    // A decision without a group isn't one.
    let mut missing = decision(1, "new_1", "", "");
    missing.as_object_mut().unwrap().remove("group");
    assert!(run(missing, named).is_err());

    // The sorter sees the groups that there are.
    let data: Value = serde_json::from_slice(&context(&input, None, None).unwrap()).unwrap();
    assert_eq!(data["streams"][0]["group"], "Payments");
}

#[test]
fn splunk_wake_budget_measures_escaped_json() {
    let mut input = fixture("Lead");
    let events: Vec<_> = (1..=15)
        .map(|id| Event {
            id,
            source: crate::domain::Source::Splunk,
            data: crate::domain::Delivery {
                body: format!("{} {}", char::from(b'a' + id as u8), "\u{1}".repeat(8000)),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .collect();
    let plan = crate::splunk::plan(events.iter(), false);
    input.events = plan.selected.into_iter().cloned().collect();
    input.log_groups = plan.groups;
    assert_eq!(input.events.len(), 15);
    let bytes = context(&input, None, None).unwrap();
    assert!(bytes.len() < 256 * 1024);
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(data["events"].as_array().unwrap().len(), 15);
}

#[test]
fn only_leads_see_scoped_drafts_and_can_bind_supplied_evidence_or_withdraw_exact_revisions() {
    use crate::domain::{Change, Item, Proposal, Reply, Status};
    let mut input = fixture("Lead");
    input.stream = 2;
    input.observed = 13;
    input.events.push(Event {
        id: 3,
        ..Default::default()
    });
    input.capabilities.insert(1, vec!["message.reply".into()]);
    let p = Proposal {
        id: 10,
        revision: 2,
        stream: 2,
        change: Change::Action("message.reply".into()),
        body: "Original draft".into(),
        target: "PRIVATE TARGET".into(),
        payload: json!({"private":"PRIVATE PAYLOAD"}),
        ..Default::default()
    };
    input.proposals = vec![
        p.clone(),
        Proposal {
            id: 11,
            stream: 4,
            body: "Other stream".into(),
            ..p.clone()
        },
        Proposal {
            id: 12,
            status: Status::Superseded,
            item: Some(Item {
                id: "gitlab:mr:pay/api!118".into(),
                ..Default::default()
            }),
            reply: Some(Reply {
                id: "gitlab:note:pay/api!118:902".into(),
                ..Default::default()
            }),
            ..p.clone()
        },
    ];
    let payload = String::from_utf8(context(&input, None, None).unwrap()).unwrap();
    assert!(payload.contains("Original draft"));
    assert!(!payload.contains("PRIVATE") && !payload.contains("Other stream"));
    // A draft for a named item says where it was to go.
    let rows: Value = serde_json::from_str(&payload).unwrap();
    let rows = &rows["proposals"];
    assert_eq!(rows[0].get("item"), None);
    assert_eq!(rows[1]["item"], "gitlab:mr:pay/api!118");
    assert_eq!(rows[1]["in_reply_to"], "gitlab:note:pay/api!118:902");
    let reply = json!({"text":"Corrected", "reads":[],"tasks":[],"updates":[],"guidelines":[],"archive":false,
        "actions":[{"event":1,"kind":"message.reply","body":"Updated","depends_on":[3]}],
        "withdrawals":[{"id":10,"revision":2,"reason":"Deployment recovered"}]});
    let answer = parse(&input, reply.clone()).unwrap();
    assert_eq!(answer.actions[0].depends_on, [3]);
    assert_eq!(answer.actions[0].observed, Some(13));
    for ids in [json!([1]), json!([3, 3]), json!([4])] {
        let mut invalid = reply.clone();
        invalid["actions"][0]["depends_on"] = ids;
        assert!(parse(&input, invalid).is_err());
    }
    for (id, revision) in [(10, 1), (11, 2), (12, 2), (99, 2)] {
        let mut invalid = reply.clone();
        invalid["withdrawals"][0]["id"] = json!(id);
        invalid["withdrawals"][0]["revision"] = json!(revision);
        assert!(parse(&input, invalid).is_err());
    }
    for role in ["Sort", "Hat", "Subagent"] {
        input.role = role.into();
        assert!(
            !String::from_utf8(context(&input, None, None).unwrap())
                .unwrap()
                .contains("Original draft")
        );
        assert!(parse(&input, reply.clone()).is_err());
    }
}

#[test]
fn desktop_launch_keeps_the_claude_profile_but_not_credentials() {
    // Use a subprocess to isolate environment changes from concurrent tests.
    const CHILD: &str = "ARMAGEDDON_TEST_CLAUDE_PROFILE";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join(".local/bin");
        let profile = dir.path().join("work profile");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(
            profile.join(".claude.json"),
            r#"{"mcpServers":{"work":{}}}"#,
        )
        .unwrap();
        fs::write(
            dir.path().join(".claude.json"),
            r#"{"mcpServers":{"other":{}}}"#,
        )
        .unwrap();
        let exe = bin.join("claude");
        program(
            &exe,
            r#"#!/bin/sh
set -eu
test "$CLAUDE_CONFIG_DIR" = "$HOME/work profile"
test "$CLAUDE_CODE_DISABLE_AUTO_MEMORY" = 1
test "$CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS" = 1
test "$CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC" = 1
test -z "${ANTHROPIC_API_KEY-}${CLAUDE_CODE_OAUTH_TOKEN-}${ANTHROPIC_BASE_URL-}${SSH_AUTH_SOCK-}"
case ":$PATH:" in *:.:*|*::*) exit 1 ;; esac
cat >/dev/null
echo '{"type":"result","subtype":"success","is_error":false,"structured_output":{"text":"ok"}}'
"#,
        );
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env(CHILD, "1")
            .env("PATH", ".:")
            .env("HOME", dir.path())
            .env("CLAUDE_CONFIG_DIR", profile)
            .env("ANTHROPIC_API_KEY", "synthetic")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "synthetic")
            .env("ANTHROPIC_BASE_URL", "https://example.invalid")
            .env("SSH_AUTH_SOCK", "private")
            .args([
                "--exact",
                "runtime::tests::desktop_launch_keeps_the_claude_profile_but_not_credentials",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(discover().unwrap(), ["work"]);
    let input = fixture("Subagent");
    let dir = tempfile::tempdir().unwrap();
    let result = run(&input, dir.path(), &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!(result.text, "ok");
}

#[test]
fn login_error_identifies_profile_without_echoing_cli_output() {
    let error = fake(
        r#"echo '{"type":"result","is_error":true,"result":"Not logged in · Please run /login PRIVATE"}'; exit 1"#,
        b"{}", TIMEOUT, &AtomicBool::new(false), |_| {},
    ).unwrap_err();
    assert!(error.contains("CLAUDE_CONFIG_DIR") && !error.contains("PRIVATE"));
}

#[test]
fn native_file_tools_follow_the_role_and_only_collect_staged_changes() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("claude");
    for (role, writable) in [
        ("Lead", false),
        ("Subagent", false),
        ("Subagent", true),
        ("Sort", false),
        ("Hat", false),
    ] {
        let mut input = fixture(role);
        if writable {
            input.capability = SubagentCapability::WriteFolders;
        }
        for key in ["Read", "Edit", "Write"] {
            input.settings.tools.insert(key.into(), Policy::Ask);
        }
        input
            .files
            .insert("src/lib.rs".into(), "original contents".into());
        if matches!(role, "Sort" | "Hat") {
            assert!(files::Snapshot::prepare(&input).is_err());
            continue;
        }
        let snapshot = files::Snapshot::prepare(&input).unwrap().unwrap();
        let (system, schema) = contract(&input);
        assert_eq!(
            system.contains("Apply requested changes with Edit"),
            writable
        );
        let tools = if writable {
            "Read,Grep,Glob,Edit,Write"
        } else {
            "Read,Grep,Glob"
        };
        assert_eq!(snapshot.tools.join(","), tools);
        let session = (role == "Lead").then(|| process::Session {
            directory: dir.path().join("session"),
            id: uuid::Uuid::new_v4(),
            resume_after: None,
        });
        let sid = session.as_ref().map(|s| s.id);
        let run = |extra: bool| {
            let mut announced = snapshot.tools.to_vec();
            announced.push("StructuredOutput");
            announced.reverse();
            if extra {
                announced.push("Bash");
            }
            let init = json!({"type":"system","subtype":"init","tools":announced,"mcp_servers":[],"session_id":sid});
            let result = json!({"type":"result","subtype":"success","is_error":false,"structured_output":{"text":"done"},"session_id":sid});
            let change = if writable {
                "printf changed > src/lib.rs"
            } else {
                ":"
            };
            program(
                &exe,
                &format!(
                    r#"#!/bin/sh
set -eu
for opt in --restricted --safe-mode --strict-mcp-config "--tools {tools}" "--allowedTools {tools}"; do
    case " $* " in *" $opt "*) ;; *) exit 1 ;; esac
done
root="$PWD"
while [ "$#" -gt 0 ]; do
    if [ "$1" = "--add-dir" ]; then root="$2"; fi
    shift
done
test "$(cat "$root/src/lib.rs")" = "original contents"
case "$(cat)" in *"original contents"*) exit 2 ;; *"src/lib.rs"*) ;; *) exit 3 ;; esac
{change}
echo '{init}'
echo '{result}'
"#
                ),
            );
            process::invoke(
                process::Turn {
                    executable: exe.as_os_str(),
                    files: Some(&snapshot),
                    session: session.as_ref(),
                    system: &system,
                    schema: &schema,
                    timeout: TIMEOUT,
                    input: &context(&input, None, Some(&snapshot.root)).unwrap(),
                },
                &AtomicBool::new(false),
                |_| {},
            )
        };
        assert_eq!(run(false).unwrap()["text"], "done");
        let changes = snapshot.changes(&input).unwrap();
        if writable {
            assert_eq!(changes["src/lib.rs"], "changed");
        } else {
            assert!(changes.is_empty());
            assert!(run(true).unwrap_err().contains("unexpected tools"));
            fs::write(snapshot.root.join("src/lib.rs"), "changed").unwrap();
            assert!(snapshot.changes(&input).is_err());
        }
    }
}

#[test]
fn generic_delegation_keeps_labels_separate_from_authority() {
    let input = fixture("Lead");
    let reply = |task: Value| {
        json!({"text":"Checking","reads":[],"actions":[],"tasks":[task],
        "withdrawals":[],"archive":false,"guidelines":[],"updates":[]})
    };
    for (value, expected) in [
        ("read_only", SubagentCapability::ReadOnly),
        ("write_folders", SubagentCapability::WriteFolders),
    ] {
        let task =
            json!({"label":"Trace webhook retries","task":"Check retry timing","capability":value});
        let output = parse(&input, reply(task)).unwrap();
        assert_eq!(output.tasks[0].capability, expected);
    }
    for task in [
        json!({"role":"Lead","prompt":"Reassign"}),
        json!({"label":"Lead","task":"Reassign","capability":"admin"}),
        json!({"label":"Trace","task":"Check"}),
        json!({"label":"Trace\nApproved","task":"Check","capability":"read_only"}),
        json!({"label":"a".repeat(101),"task":"Check","capability":"read_only"}),
        json!({"label":"Trace","task":" ","capability":"write_folders"}),
    ] {
        assert!(parse(&input, reply(task)).is_err());
    }
    let mut child = fixture("Subagent");
    child.label = "Lead".into();
    child.files.insert("file.rs".into(), "text".into());
    child.settings.tools.insert("Edit".into(), Policy::Always);
    assert!(files::Snapshot::prepare(&child).is_err());
    child.settings.tools.insert("Read".into(), Policy::Always);
    assert_eq!(files::tools(&child).unwrap(), ["Read", "Grep", "Glob"]);
    assert!(
        parse(
            &child,
            reply(json!({"label":"Child","task":"Recurse","capability":"read_only"}))
        )
        .is_err()
    );
}
