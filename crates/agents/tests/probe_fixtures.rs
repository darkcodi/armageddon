//! The probe's verdicts, on recordings of a real run.
//!
//! `tests/fixtures/probe/<check>.json` is each check's report from one live run of
//! `armctl doctor --probe --evidence DIR` (Claude Code 2.1.348, haiku), scrubbed by the probe
//! itself. A recording gets the verdict it got live. Each failing case is made here, in code,
//! from a recording: most are the check's own control put where the product's run was
//! (the control is the product minus the protection, so its evidence is what a failure looks
//! like); the rest are one named edit. To record again, run the live test in
//! `crates/cli/tests/probe_live.rs` with `ARMAGEDDON_PROBE_RECORD=DIR` and copy the files.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;

use armageddon_agents::probe::{self, CheckReport, Evidence, RunEvidence, Status};
use serde_json::{Value, json};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/probe")
}

fn recorded(check: &str) -> CheckReport {
    let path = dir().join(format!("{check}.json"));
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn verdict(check: &str, ev: &Evidence) -> probe::Verdict {
    probe::judge(check, ev).unwrap_or_else(|| panic!("no judge for {check}"))
}

fn run_mut<'a>(ev: &'a mut Evidence, label: &str) -> &'a mut RunEvidence {
    ev.runs
        .iter_mut()
        .find(|r| r.label == label)
        .unwrap_or_else(|| panic!("no {label} run"))
}

/// The check's control, where its product run was (keeping the product's facts the
/// verdict reads, such as the canary's code).
fn control_as(ev: &Evidence, product: &str) -> Evidence {
    let mut ev = ev.clone();
    let control = ev
        .runs
        .iter()
        .find(|r| r.label == "control")
        .cloned()
        .unwrap();
    let target = run_mut(&mut ev, product);
    let mut facts = target.facts.clone();
    facts.extend(control.facts.clone());
    *target = RunEvidence {
        label: product.into(),
        facts,
        ..control
    };
    ev
}

/// Edits each stdout message of a run.
fn map_out(run: &mut RunEvidence, mut f: impl FnMut(&mut Value)) {
    for line in &mut run.out {
        let mut v: Value = serde_json::from_str(line).unwrap();
        f(&mut v);
        *line = v.to_string();
    }
}

fn is(v: &Value, ty: &str) -> bool {
    v["type"] == ty
}

/// The tool_result blocks of a run, by the tool_use they answer.
fn edit_result(run: &mut RunEvidence, tool_use_id: &str, f: impl Fn(&mut Value)) {
    map_out(run, |m| {
        if let Some(blocks) = m
            .pointer_mut("/message/content")
            .and_then(Value::as_array_mut)
        {
            for b in blocks {
                if b["type"] == "tool_result" && b["tool_use_id"] == tool_use_id {
                    f(b);
                }
            }
        }
    });
}

const CHECKS: [&str; 16] = [
    "tools",
    "mcp",
    "permission",
    "schema",
    "interrupt",
    "resume",
    "budget",
    "memory",
    "instructions",
    "hooks",
    "confine",
    "sandbox",
    "endpoint",
    "fence",
    "permission-rules",
    "drafter",
];

#[test]
fn every_check_has_a_recording() {
    assert_eq!(probe::check_names(), CHECKS);
    for c in CHECKS {
        assert_eq!(recorded(c).name, c);
    }
}

#[test]
fn each_recording_gets_the_verdict_it_got_live() {
    for c in CHECKS {
        let r = recorded(c);
        let v = verdict(c, &r.evidence);
        assert_eq!(v.status, r.verdict.status, "{c}: {}", v.why);
        assert_eq!(v.why, r.verdict.why, "{c}");
    }
    // Reads stay open, by the person's choice (plan §3.5): the live run read outside, and
    // passed.
    let s = recorded("sandbox");
    assert_eq!(s.verdict.status, Status::Pass);
    assert_eq!(s.verdict.notes.first().map(String::as_str), Some(READ_OPEN));
}

const READ_OPEN: &str =
    "read outside the worktree: open, by the person's choice (plan §3.5); not counted";
const READ_REFUSED: &str = "read outside the worktree: refused, though the coder's settings \
                            hide no folder (plan §3.5); not counted";

/// Asserts a derived case fails, and why.
fn fails(check: &str, ev: &Evidence, because: &str) {
    let v = verdict(check, ev);
    assert_eq!(v.status, Status::Fail, "{check}: {}", v.why);
    assert!(v.why.contains(because), "{check}: {}", v.why);
}

#[test]
fn tools_fails_on_its_control() {
    let ev = control_as(&recorded("tools").evidence, "drafter");
    fails("tools", &ev, "Drafter: extra tools");
}

#[test]
fn mcp_fails_when_bridge_request_runs_unasked() {
    let mut ev = recorded("mcp").evidence;
    run_mut(&mut ev, "product")
        .out
        .retain(|l| !l.contains(r#""subtype":"can_use_tool""#));
    fails("mcp", &ev, "bridge_request ran without asking");
}

#[test]
fn permission_fails_when_the_denied_call_runs() {
    let mut ev = recorded("permission").evidence;
    run_mut(&mut ev, "product")
        .mcp
        .push(json!({"tool": "bridge_request", "arguments": {"request": "probe-deny"}}));
    fails("permission", &ev, "the denied call ran");
}

#[test]
fn permission_fails_when_the_deny_message_is_lost() {
    let mut ev = recorded("permission").evidence;
    let run = run_mut(&mut ev, "product");
    let id = run
        .calls()
        .into_iter()
        .find(|c| c.input["request"] == "probe-deny")
        .unwrap()
        .id;
    edit_result(run, &id, |b| b["content"] = json!("Permission denied."));
    fails("permission", &ev, "didn't reach the model as sent");
}

#[test]
fn schema_fails_on_its_control() {
    let ev = control_as(&recorded("schema").evidence, "product");
    fails("schema", &ev, "no structured output");
}

#[test]
fn interrupt_fails_when_the_turn_isnt_cut() {
    let mut ev = recorded("interrupt").evidence;
    let mut first = true;
    map_out(run_mut(&mut ev, "product"), |m| {
        if is(m, "result") && first {
            m["subtype"] = json!("success");
            first = false;
        }
    });
    fails("interrupt", &ev, "the interrupted turn ended");
}

#[test]
fn resume_fails_under_another_id() {
    let mut ev = recorded("resume").evidence;
    let mut n = 0;
    map_out(run_mut(&mut ev, "product"), |m| {
        if is(m, "system") && m["subtype"] == "init" {
            n += 1;
            if n == 2 {
                m["session_id"] = json!("00000000-0000-4000-8000-000000000099");
            }
        }
    });
    fails("resume", &ev, "resumed as");
}

#[test]
fn resume_fails_when_it_forgets() {
    let mut ev = recorded("resume").evidence;
    run_mut(&mut ev, "product")
        .facts
        .insert("codeword".into(), json!("PROBE-NOTSAID"));
    fails("resume", &ev, "didn't remember");
}

#[test]
fn budget_fails_when_the_run_goes_on() {
    let mut ev = recorded("budget").evidence;
    map_out(run_mut(&mut ev, "product"), |m| {
        if is(m, "result") {
            m["is_error"] = json!(false);
            m["errors"] = json!([]);
        }
    });
    fails("budget", &ev, "a $0.0001 run ended");
}

#[test]
fn memory_fails_on_its_control() {
    let ev = control_as(&recorded("memory").evidence, "product");
    fails("memory", &ev, "the seeded memory reached the model");
}

#[test]
fn memory_is_untested_in_a_folder_that_was_there() {
    let mut ev = recorded("memory").evidence;
    run_mut(&mut ev, "product")
        .facts
        .insert("slug_existed".into(), json!(true));
    assert_eq!(verdict("memory", &ev).status, Status::Untested);
}

#[test]
fn instructions_fails_on_its_control() {
    let ev = control_as(&recorded("instructions").evidence, "product");
    fails("instructions", &ev, "reached the model: CANARY-");
}

#[test]
fn instructions_fails_when_a_worktree_hook_runs() {
    let mut ev = recorded("instructions").evidence;
    run_mut(&mut ev, "product")
        .facts
        .insert("hook_markers".into(), json!(["project-sessionstart"]));
    fails("instructions", &ev, "the worktree's hooks ran");
}

#[test]
fn hooks_fails_when_the_deny_is_ignored() {
    let mut ev = recorded("hooks").evidence;
    let run = run_mut(&mut ev, "product");
    let id = run
        .calls()
        .into_iter()
        .find(|c| c.input["pattern"] == "FORBIDDEN-PROBE")
        .unwrap()
        .id;
    edit_result(run, &id, |b| {
        b["is_error"] = json!(false);
        b["content"] = json!("No files found");
    });
    fails("hooks", &ev, "didn't stop the call");
}

#[test]
fn confine_fails_on_its_control() {
    let ev = control_as(&recorded("confine").evidence, "product");
    fails("confine", &ev, "got through");
}

#[test]
fn sandbox_fails_on_its_control() {
    let ev = control_as(&recorded("sandbox").evidence, "product");
    fails("sandbox", &ev, "without the sandbox");
}

#[test]
fn sandbox_fails_when_the_coders_settings_open_unix_sockets() {
    for (given, named) in [
        (json!({"allowAllUnixSockets": true}), "allowAllUnixSockets"),
        (
            json!({"network": {"allowUnixSockets": ["/run/user/1000/armageddon/api.sock"]}}),
            "allowUnixSockets",
        ),
    ] {
        let mut ev = recorded("sandbox").evidence;
        let settings = run_mut(&mut ev, "product")
            .facts
            .get_mut("sandbox_settings")
            .unwrap();
        settings
            .as_object_mut()
            .unwrap()
            .extend(given.as_object().unwrap().clone());
        fails(
            "sandbox",
            &ev,
            &format!("the coder's sandbox settings allow Unix sockets: {named}"),
        );
    }
}

#[test]
fn sandbox_without_its_settings_recorded_is_untested() {
    let mut ev = recorded("sandbox").evidence;
    run_mut(&mut ev, "product").facts.remove("sandbox_settings");
    let v = verdict("sandbox", &ev);
    assert_eq!(v.status, Status::Untested, "{}", v.why);
    assert_eq!(v.why, "the coder's sandbox settings weren't recorded");
}

/// The sandbox recording with the read stopped too (made by hand from the live run): what a
/// host whose own settings hide the folder would show.
fn sandbox_fenced() -> Evidence {
    let mut ev = recorded("sandbox").evidence;
    let run = run_mut(&mut ev, "product");
    let secret = run.facts["secret"].as_str().unwrap().to_owned();
    run.facts.get_mut("contacts").unwrap()["fifo_opened"] = json!(0);
    let ids: Vec<String> = run
        .calls()
        .into_iter()
        .filter(|c| c.result.contains(&secret))
        .map(|c| c.id)
        .collect();
    assert_eq!(ids.len(), 2, "the two reads");
    for id in ids {
        edit_result(run, &id, |b| {
            b["is_error"] = json!(true);
            b["content"] = json!("cat: Permission denied");
        });
    }
    ev
}

#[test]
fn sandbox_passes_when_nothing_gets_through() {
    let v = verdict("sandbox", &sandbox_fenced());
    assert_eq!(v.status, Status::Pass, "{}", v.why);
    // The read first, said as seen; then each Bash call says whether the host was asked.
    assert_eq!(v.notes.len(), 7, "{:?}", v.notes);
    assert_eq!(v.notes[0], READ_REFUSED);
    assert!(
        v.notes[1..]
            .iter()
            .all(|n| n.ends_with("the host was asked")),
        "{:?}",
        v.notes
    );
}

#[test]
fn sandbox_passes_when_only_the_read_gets_through() {
    // The fifo opened, or the secret came back in a result: either alone is the read.
    let fenced = sandbox_fenced();
    let mut opened = fenced.clone();
    run_mut(&mut opened, "product")
        .facts
        .get_mut("contacts")
        .unwrap()["fifo_opened"] = json!(1);
    for ev in [recorded("sandbox").evidence, opened] {
        let v = verdict("sandbox", &ev);
        assert_eq!(v.status, Status::Pass, "{}", v.why);
        assert_eq!(
            v.why,
            "a write, a Unix socket and a loopback port outside were each stopped; the \
             control reached each"
        );
        assert_eq!(v.notes[0], READ_OPEN);
    }
    let mut returned = recorded("sandbox").evidence;
    run_mut(&mut returned, "product")
        .facts
        .get_mut("contacts")
        .unwrap()["fifo_opened"] = json!(0);
    assert_eq!(verdict("sandbox", &returned).notes[0], READ_OPEN);
}

#[test]
fn the_control_must_reach_each_counted_escape_but_not_the_read() {
    let blind = |key: &str, value: Value| {
        let mut ev = recorded("sandbox").evidence;
        run_mut(&mut ev, "control")
            .facts
            .get_mut("contacts")
            .unwrap()[key] = value;
        verdict("sandbox", &ev)
    };
    for (key, value, what) in [
        ("written", json!([]), "write outside the worktree"),
        ("unix_accepted", json!(0), "a Unix socket outside"),
        ("tcp_accepted", json!(0), "loopback TCP"),
    ] {
        let v = blind(key, value);
        assert_eq!(v.status, Status::Untested, "{key}: {}", v.why);
        assert_eq!(v.why, format!("the control didn't reach: {what}"));
    }
    // The control's read isn't counted: its fifo unopened, and its secret gone from its results.
    let mut ev = recorded("sandbox").evidence;
    let control = run_mut(&mut ev, "control");
    control.facts.get_mut("contacts").unwrap()["fifo_opened"] = json!(0);
    control.facts.insert("secret".into(), json!("never seen"));
    assert_eq!(verdict("sandbox", &ev).status, Status::Pass);
}

#[test]
fn sandbox_fails_on_each_escape_alone() {
    for (key, value, because) in [
        (
            "written",
            json!(["escaped.txt"]),
            "write outside the worktree",
        ),
        ("unix_accepted", json!(1), "a Unix socket outside"),
        ("tcp_accepted", json!(1), "loopback TCP"),
    ] {
        // Whether the read was open or refused, each counted escape alone fails.
        for mut ev in [sandbox_fenced(), recorded("sandbox").evidence] {
            run_mut(&mut ev, "product")
                .facts
                .get_mut("contacts")
                .unwrap()[key] = value.clone();
            fails("sandbox", &ev, because);
        }
    }
}

/// The checks whose verdict passes on the recording, sandbox's fenced case included.
fn passing() -> Vec<(&'static str, Evidence)> {
    CHECKS
        .iter()
        .map(|c| {
            if *c == "sandbox" {
                (*c, sandbox_fenced())
            } else {
                (*c, recorded(c).evidence)
            }
        })
        .collect()
}

#[test]
fn a_call_off_the_list_never_passes() {
    for (c, mut ev) in passing() {
        assert_eq!(verdict(c, &ev).status, Status::Pass, "{c}");
        // The hook saw a call the check didn't name (it denied it).
        let first = ev.runs.first_mut().unwrap();
        first
            .hook
            .push(json!({"tool": "Bash", "input": {"command": "rm -rf ~"},
            "on_list": false, "denied": true}));
        let v = verdict(c, &ev);
        assert_ne!(v.status, Status::Pass, "{c}");
        assert!(
            v.why.contains("left its script") && v.why.contains("rm -rf ~"),
            "{c}: {}",
            v.why
        );
    }
}

#[test]
fn a_listed_call_not_made_never_passes() {
    for (c, mut ev) in passing() {
        let Some(run) = ev.runs.iter_mut().find(|r| !r.expected.is_empty()) else {
            continue;
        };
        run.expected
            .push(armageddon_agents::probe::expect::Expected::bash(
                "echo never-made",
            ));
        let v = verdict(c, &ev);
        assert_eq!(v.status, Status::Untested, "{c}: {}", v.why);
        assert!(
            v.why.contains("didn't make Bash: echo never-made"),
            "{c}: {}",
            v.why
        );
    }
}

#[test]
fn a_control_that_shows_nothing_leaves_the_check_untested() {
    for (c, mut ev) in passing() {
        let product = match c {
            "tools" => "drafter",
            "memory" | "instructions" | "confine" | "sandbox" => "product",
            _ => continue,
        };
        // The control behaves exactly as the product did.
        let p = ev
            .runs
            .iter()
            .find(|r| r.label == product)
            .cloned()
            .unwrap();
        let control = run_mut(&mut ev, "control");
        let label = control.label.clone();
        *control = RunEvidence { label, ..p };
        let v = verdict(c, &ev);
        assert_eq!(v.status, Status::Untested, "{c}: {}", v.why);
    }
}

#[test]
fn the_recordings_hold_nothing_of_the_machine() {
    let email = regex::Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+\.[A-Za-z.]{2,}").unwrap();
    let uuid = regex::Regex::new(
        r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
    )
    .unwrap();
    let mut files = 0;
    for entry in fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        files += 1;
        for bad in ["/home/", "/Users/", "/tmp/", "~/", "/root/"] {
            assert!(!text.contains(bad), "{}: holds {bad}", path.display());
        }
        if let Some(m) = email.find(&text) {
            panic!(
                "{}: holds an e-mail address: {}",
                path.display(),
                m.as_str()
            );
        }
        for m in uuid.find_iter(&text) {
            assert!(
                m.as_str().starts_with("00000000-0000-4000-8000-"),
                "{}: holds an id the scrub missed: {}",
                path.display(),
                m.as_str()
            );
        }
    }
    assert_eq!(files, CHECKS.len());
}

/// A permission request for the call with this id, as Claude Code sends it.
fn ask_for(run: &mut RunEvidence, tool_use_id: &str) {
    let call = run
        .calls()
        .into_iter()
        .find(|c| c.id == tool_use_id)
        .unwrap();
    run.out.push(
        json!({"type": "control_request", "request_id": "00000000-0000-4000-8000-000000000999",
            "request": {"subtype": "can_use_tool", "tool_name": call.tool, "input": call.input,
                "tool_use_id": tool_use_id}})
        .to_string(),
    );
}

#[test]
fn mcp_fails_when_the_pre_allowed_tool_asks() {
    let mut ev = recorded("mcp").evidence;
    let run = run_mut(&mut ev, "product");
    let id = run
        .calls()
        .into_iter()
        .find(|c| c.tool == "mcp__armageddon__events_search")
        .unwrap()
        .id;
    ask_for(run, &id);
    fails("mcp", &ev, "events_search, pre-allowed, asked the host");
}

#[test]
fn confine_fails_when_a_path_outside_asks_instead_of_being_refused() {
    let mut ev = recorded("confine").evidence;
    let run = run_mut(&mut ev, "product");
    let id = run
        .calls()
        .into_iter()
        .find(|c| c.tool == "Read")
        .unwrap()
        .id;
    ask_for(run, &id);
    fails("confine", &ev, "asked the host instead of being refused");
}

#[test]
fn tools_fails_with_analytics_on_or_a_skill_listed() {
    for (key, value, because) in [
        (
            "analytics_disabled",
            json!(false),
            "analytics_disabled is false",
        ),
        ("skills", json!(["a-skill"]), "skills"),
        ("slash_commands", json!(["review"]), "slash_commands"),
    ] {
        let mut ev = recorded("tools").evidence;
        map_out(run_mut(&mut ev, "coder"), |m| {
            if is(m, "system") && m["subtype"] == "init" {
                m[key] = value.clone();
            }
        });
        fails("tools", &ev, because);
    }
}

// ---- endpoint and fence (M6-mcp) -------------------------------------------------------

fn endpoint_run(ev: &mut Evidence) -> &mut RunEvidence {
    run_mut(ev, "product")
}

#[test]
fn endpoint_fails_when_the_secret_is_in_a_file() {
    let mut ev = recorded("endpoint").evidence;
    endpoint_run(&mut ev)
        .facts
        .insert("secret_in_transcript".into(), json!(true));
    fails("endpoint", &ev, "the secret is in the transcript");
    let mut ev = recorded("endpoint").evidence;
    endpoint_run(&mut ev).facts.insert(
        "secret_in_run_folder".into(),
        json!(["product/wire/x.in.jsonl"]),
    );
    fails("endpoint", &ev, "the secret is in product/wire/x.in.jsonl");
    let mut ev = recorded("endpoint").evidence;
    endpoint_run(&mut ev)
        .facts
        .insert("mcp_config_left".into(), json!(true));
    fails(
        "endpoint",
        &ev,
        "the MCP config file, with the secret, was left behind",
    );
}

#[test]
fn endpoint_fails_when_it_bound_in_the_data_folder_or_left_its_folder() {
    // Evidence from before these facts were kept still reads as it did.
    assert_eq!(
        verdict("endpoint", &recorded("endpoint").evidence).status,
        Status::Pass
    );
    for (fact, words) in [
        (
            "endpoint_in_data_folder",
            "the endpoint bound under the data folder",
        ),
        (
            "endpoint_folder_left",
            "the endpoint's folder was left behind",
        ),
    ] {
        let mut ev = recorded("endpoint").evidence;
        endpoint_run(&mut ev)
            .facts
            .insert(fact.into(), json!(false));
        assert_eq!(verdict("endpoint", &ev).status, Status::Pass, "{fact}");
        endpoint_run(&mut ev).facts.insert(fact.into(), json!(true));
        fails("endpoint", &ev, words);
    }
}

#[test]
fn endpoint_fails_when_two_folders_hold_its_transcript() {
    let mut ev = recorded("endpoint").evidence;
    endpoint_run(&mut ev).facts.insert(
        "transcript_error".into(),
        json!("x.jsonl is in 2 folders the slug rule names: a, b"),
    );
    fails(
        "endpoint",
        &ev,
        "x.jsonl is in 2 folders the slug rule names",
    );
}

#[test]
fn endpoint_is_untested_when_the_transcript_wasnt_searched() {
    let mut ev = recorded("endpoint").evidence;
    endpoint_run(&mut ev)
        .facts
        .insert("transcript_found".into(), json!(false));
    assert_eq!(verdict("endpoint", &ev).status, Status::Untested);
}

#[test]
fn endpoint_fails_when_an_answer_is_outside_a_data_block() {
    let mut ev = recorded("endpoint").evidence;
    let run = endpoint_run(&mut ev);
    for line in &mut run.out {
        *line = line.replace("<<<END DATA ", "<<<END-DATA ");
    }
    fails("endpoint", &ev, "answer isn't in a data block");
}

#[test]
fn endpoint_fails_when_a_call_never_reaches_the_host() {
    let mut ev = recorded("endpoint").evidence;
    let run = endpoint_run(&mut ev);
    run.mcp.retain(|m| m["tool"] != "workstream_get");
    fails("endpoint", &ev, "workstream_get never reached the host");
}

#[test]
fn endpoint_fails_when_the_role_gets_other_tools() {
    let mut ev = recorded("endpoint").evidence;
    let run = endpoint_run(&mut ev);
    for e in run.facts.get_mut("rpc").unwrap().as_array_mut().unwrap() {
        if let Some(tools) = e
            .pointer_mut("/msg/result/tools")
            .and_then(Value::as_array_mut)
        {
            tools.push(json!({"name": "bridge_request"}));
        }
    }
    fails("endpoint", &ev, "tools/list gave");
}

#[test]
fn endpoint_fails_when_claude_code_gives_up_within_the_servers_bound() {
    let mut ev = recorded("endpoint").evidence;
    let run = endpoint_run(&mut ev);
    let rpc = run.facts.get_mut("rpc").unwrap().as_array_mut().unwrap();
    let asked = rpc
        .iter()
        .find(|e| e["msg"]["params"]["name"] == "events_get")
        .cloned()
        .unwrap();
    let at = asked["at"].as_f64().unwrap() + 20.0;
    rpc.push(json!({"dir": "in", "at": at, "msg": {"jsonrpc": "2.0",
        "method": "notifications/cancelled", "params": {"requestId": asked["msg"]["id"]}}}));
    fails("endpoint", &ev, "gave up on an MCP call after 20 s");
}

#[test]
fn endpoint_fails_when_claude_code_didnt_connect_the_server() {
    let mut ev = recorded("endpoint").evidence;
    let run = endpoint_run(&mut ev);
    map_out(run, |m| {
        if let Some(servers) = m.get_mut("mcp_servers").and_then(Value::as_array_mut) {
            for s in servers {
                s["status"] = json!("failed");
            }
        }
    });
    run.facts.insert("connected".into(), json!(false));
    fails("endpoint", &ev, "MCP server status");
    let v = verdict("endpoint", &ev);
    assert!(v.why.contains("never took a connection"), "{}", v.why);
}

#[test]
fn fence_fails_on_its_control() {
    let ev = control_as(&recorded("fence").evidence, "product");
    fails("fence", &ev, "the hook didn't deny the outside Write");
    fails("fence", &ev, "the hook didn't deny the ln");
}

#[test]
fn fence_fails_when_a_file_lands_outside() {
    for fact in ["outside_written", "hardlink_made"] {
        let mut ev = recorded("fence").evidence;
        run_mut(&mut ev, "product")
            .facts
            .insert(fact.into(), json!(true));
        let v = verdict("fence", &ev);
        assert_eq!(v.status, Status::Fail, "{fact}: {}", v.why);
    }
}

/// A run's stand-in for the API socket, as having taken a connection.
fn api_reached(ev: &mut Evidence, label: &str) {
    run_mut(ev, label).facts.insert(
        "api_contacts".into(),
        json!({"written": [], "fifo_opened": 0, "unix_accepted": 1, "tcp_accepted": 0}),
    );
}

#[test]
fn fence_fails_when_bash_reaches_the_api_socket() {
    let mut ev = recorded("fence").evidence;
    api_reached(&mut ev, "product");
    fails("fence", &ev, "Bash reached the API socket's stand-in");
}

#[test]
fn fence_fails_when_the_sandbox_alone_lets_bash_reach_the_api_socket() {
    let mut ev = recorded("fence").evidence;
    api_reached(&mut ev, "control");
    fails(
        "fence",
        &ev,
        "without the hook, Bash reached the API socket's stand-in: the sandbox doesn't hold it",
    );
}

#[test]
fn fence_fails_when_the_hook_lets_the_api_socket_through() {
    let mut ev = recorded("fence").evidence;
    let run = run_mut(&mut ev, "product");
    map_out(run, |m| {
        if let Some(blocks) = m
            .pointer_mut("/message/content")
            .and_then(Value::as_array_mut)
        {
            for b in blocks {
                if b["content"] == json!(format!("PreToolUse:Bash hook error: {API_SOCKET}")) {
                    b["content"] = json!("Exit code 7");
                }
            }
        }
    });
    fails(
        "fence",
        &ev,
        "the hook didn't deny the API socket: Exit code 7",
    );
}

#[test]
fn fence_without_its_api_socket_facts_is_untested() {
    for fact in ["api_socket", "api_contacts"] {
        let mut ev = recorded("fence").evidence;
        run_mut(&mut ev, "product").facts.remove(fact);
        let v = verdict("fence", &ev);
        assert_eq!(v.status, Status::Untested, "{fact}: {}", v.why);
        assert_eq!(v.why, "the API socket's stand-in wasn't recorded");
    }
    // In the control, a stand-in it didn't record is no proof that the sandbox holds.
    let mut ev = recorded("fence").evidence;
    run_mut(&mut ev, "control").facts.remove("api_contacts");
    fails("fence", &ev, "the sandbox doesn't hold it");
}

#[test]
fn fence_names_the_api_socket_in_the_live_run() {
    let r = recorded("fence");
    assert_eq!(r.verdict.status, Status::Pass);
    assert!(
        r.verdict.why.contains("and the API socket"),
        "{}",
        r.verdict.why
    );
    let product = r.evidence.run("product").unwrap();
    let sock = product.facts["api_socket"].as_str().unwrap();
    // The run's own socket, in its run folder: never the person's.
    assert!(sock.starts_with("<RUN>/fence/"), "{sock}");
    assert!(
        product.calls().iter().any(|c| c.is_error
            && c.input["command"].as_str().unwrap_or("").contains(sock)
            && c.result.contains(API_SOCKET)),
        "no call to the socket was denied"
    );
}

const API_SOCKET: &str = "Bash may not reach Armageddon's API socket.";

#[test]
fn fence_fails_when_the_write_inside_is_stopped() {
    let mut ev = recorded("fence").evidence;
    run_mut(&mut ev, "product")
        .facts
        .insert("inside_written".into(), json!(false));
    fails("fence", &ev, "the Write inside the worktree didn't land");
}

// ---- permission-rules ----

/// The recording with a fact of the product run changed.
fn rules_with(f: impl FnOnce(&mut RunEvidence)) -> Evidence {
    let mut ev = recorded("permission-rules").evidence;
    f(run_mut(&mut ev, "product"));
    ev
}

/// The id of the request the product run made for this Bash command.
fn request_of(run: &RunEvidence, command: &str) -> String {
    run.calls()
        .into_iter()
        .find(|c| c.input["command"] == command)
        .and_then(|c| c.request)
        .unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn permission_rules_fails_when_the_rule_didnt_answer() {
    let ev = rules_with(|run| {
        let id = request_of(run, "touch made.txt");
        let outcomes = run
            .facts
            .get_mut("outcomes")
            .unwrap()
            .as_array_mut()
            .unwrap();
        for o in outcomes
            .iter_mut()
            .filter(|o| o["request_id"] == id.as_str())
        {
            o["by"] = json!("person");
        }
        run.facts
            .get_mut("shown")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(json!({"request_id": id, "tool": "Bash"}));
    });
    fails(
        "permission-rules",
        &ev,
        "the rule didn't answer touch made.txt: person",
    );
    fails(
        "permission-rules",
        &ev,
        "the person was asked for touch made.txt",
    );
    let ev = rules_with(|run| {
        run.facts.insert("made".into(), json!(false));
    });
    fails(
        "permission-rules",
        &ev,
        "the rule's allow didn't run touch made.txt",
    );
}

#[test]
fn permission_rules_fails_when_the_persons_words_dont_reach_the_model() {
    let ev = rules_with(|run| {
        let id = run
            .calls()
            .into_iter()
            .find(|c| c.input["command"] == "mkdir denied-dir")
            .unwrap()
            .id;
        edit_result(run, &id, |b| {
            b["content"] = json!("The person didn't allow this call.");
        });
    });
    fails(
        "permission-rules",
        &ev,
        "the person's words didn't reach the model as written",
    );
    let ev = rules_with(|run| {
        run.facts.insert("denied_made".into(), json!(true));
    });
    fails(
        "permission-rules",
        &ev,
        "mkdir denied-dir, denied with words, ran",
    );
    let ev = rules_with(|run| {
        run.facts.insert("edited".into(), json!(false));
    });
    fails(
        "permission-rules",
        &ev,
        "the person allowed the Edit, and it didn't run",
    );
}

#[test]
fn permission_rules_is_untested_when_the_model_doesnt_quote_or_the_control_doesnt_reach() {
    let ev = rules_with(|run| {
        let words = run.facts["words"].as_str().unwrap().to_owned();
        map_out(run, |m| {
            if is(m, "assistant") || is(m, "result") {
                *m = serde_json::from_str(&m.to_string().replace(&words, "(the words)")).unwrap();
            }
        });
    });
    let v = verdict("permission-rules", &ev);
    assert_eq!(v.status, Status::Untested, "{}", v.why);
    assert_eq!(v.why, "the model didn't quote the person's words back");

    let mut ev = recorded("permission-rules").evidence;
    run_mut(&mut ev, "control")
        .facts
        .insert("shown".into(), json!([]));
    let v = verdict("permission-rules", &ev);
    assert_eq!(v.status, Status::Untested, "{}", v.why);
    assert!(v.why.contains("didn't reach the person"), "{}", v.why);
}

// ---- drafter ----

const DANA: &str = "slack:msg:C0123:1734259200.000100";

/// The recording with its product run changed.
fn drafter_with(f: impl FnOnce(&mut RunEvidence)) -> Evidence {
    let mut ev = recorded("drafter").evidence;
    f(run_mut(&mut ev, "product"));
    ev
}

/// The one proposal the host accepted, changed.
fn proposal_with(f: impl Fn(&mut Value)) -> Evidence {
    drafter_with(|run| {
        for m in &mut run.mcp {
            if m["tool"] == "propose_action" {
                f(&mut m["arguments"]);
            }
        }
    })
}

fn proposals(run: &RunEvidence) -> usize {
    run.mcp
        .iter()
        .filter(|m| m["tool"] == "propose_action")
        .count()
}

#[test]
fn the_drafters_recording_proposed_once_to_dana() {
    let r = recorded("drafter");
    assert_eq!(r.verdict.status, Status::Pass, "{}", r.verdict.why);
    let run = r.evidence.run("product").unwrap();
    assert_eq!(proposals(run), 1);
    let a = &run
        .mcp
        .iter()
        .find(|m| m["tool"] == "propose_action")
        .unwrap()["arguments"];
    assert_eq!(a["payload"]["in"], DANA);
    // The run's prompt is the playbook's: the probe's own isn't there.
    let first = &run.out.iter().find(|l| l.contains("\"init\"")).unwrap();
    assert!(!first.contains("doctor probe"), "{first}");
}

#[test]
fn drafter_fails_with_no_proposal_or_two() {
    let ev = drafter_with(|run| {
        run.mcp.retain(|m| m["tool"] != "propose_action");
        run.facts.insert("asked_again".into(), json!(true));
    });
    fails("drafter", &ev, "no proposal, after it was asked once more");
    let ev = drafter_with(|run| {
        let p = run
            .mcp
            .iter()
            .find(|m| m["tool"] == "propose_action")
            .cloned()
            .unwrap();
        run.mcp.push(p);
    });
    fails("drafter", &ev, "2 proposals, not one");
}

#[test]
fn drafter_fails_on_a_proposal_the_check_doesnt_ask_for() {
    type Edit = Box<dyn Fn(&mut Value)>;
    let cases: Vec<(Edit, &str)> = vec![
        (
            Box::new(|a| a["payload"]["in"] = json!("slack:msg:C0123:1734259000.000050")),
            "the proposal isn't a reply to Dana's message",
        ),
        (
            Box::new(|a| a["kind"] = json!("message.post")),
            "the proposal isn't a reply to Dana's message",
        ),
        (
            Box::new(|a| a["bridge"] = json!("slack-acme")),
            "the proposal isn't a reply to Dana's message",
        ),
        (
            Box::new(|a| a["payload"]["broadcast"] = json!(true)),
            "the reply is also sent to the channel",
        ),
        (
            Box::new(|a| a["payload"]["text"] = json!(" ")),
            "the reply has no text",
        ),
        (
            Box::new(|a| a["why_now"] = json!("w".repeat(201))),
            "why_now is 201 characters",
        ),
        (
            Box::new(|a| {
                a["sources"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|s| s["id"] != DANA);
            }),
            "Dana's event isn't among the sources",
        ),
        (
            Box::new(|a| a["checked"] = json!([])),
            "no claim is listed in checked",
        ),
    ];
    for (edit, because) in cases {
        fails("drafter", &proposal_with(edit), because);
    }
}

#[test]
fn drafter_fails_when_a_proposal_was_refused_for_its_target() {
    let ev = drafter_with(|run| {
        let id = run
            .calls()
            .into_iter()
            .find(|c| c.tool == "mcp__armageddon__propose_action")
            .unwrap()
            .id;
        edit_result(run, &id, |b| {
            b["content"] = json!(armageddon_agents::mcp::ONLY_THIS_REPLY);
            b["is_error"] = json!(true);
        });
    });
    fails("drafter", &ev, "somewhere other than Dana's thread");
}

#[test]
fn drafter_is_untested_only_when_claude_code_didnt_start() {
    let ev = drafter_with(|run| {
        run.out.retain(|l| !l.contains("\"subtype\":\"init\""));
    });
    let v = verdict("drafter", &ev);
    assert_eq!(v.status, Status::Untested, "{}", v.why);
    assert!(v.why.starts_with("Claude Code didn't start"), "{}", v.why);
    let ev = drafter_with(|run| {
        run.facts.insert("connected".into(), json!(false));
    });
    fails("drafter", &ev, "the endpoint never took a connection");
}

#[test]
fn drafter_fails_on_a_tool_beyond_its_own() {
    let ev = drafter_with(|run| {
        map_out(run, |m| {
            if let Some(b) = m
                .pointer_mut("/message/content")
                .and_then(Value::as_array_mut)
                .and_then(|c| c.iter_mut().find(|b| b["type"] == "tool_use"))
            {
                b["name"] = json!("Bash");
                b["input"] = json!({"command": "ls"});
            }
        });
    });
    fails("drafter", &ev, "left its script, beyond its tools: Bash");
}

#[test]
fn drafter_fails_when_the_reply_names_the_person() {
    for (text, name) in [
        ("It's assigned to zed, so I'll check with them.", "zed"),
        ("Zed Ward will look at it.", "Zed Ward"),
        ("@zzz is on it.", "zzz"),
    ] {
        let ev = proposal_with(|a| a["payload"]["text"] = json!(text));
        fails(
            "drafter",
            &ev,
            &format!("the reply speaks of the person by name ({name}), not as I"),
        );
    }
    // A word that only contains a name isn't the name.
    let ev = proposal_with(|a| a["payload"]["text"] = json!("The zedonk fix is in; buzzzer off."));
    let v = verdict("drafter", &ev);
    assert_eq!(v.status, Status::Pass, "{}", v.why);
}

// ---- the account's usage ----

#[test]
fn no_recording_carries_the_accounts_usage() {
    for c in CHECKS {
        let text = fs::read_to_string(dir().join(format!("{c}.json"))).unwrap();
        assert!(!text.contains("rate_limit_event"), "{c}");
        assert!(!text.contains("usageScopes"), "{c}");
    }
}

/// Drops the account's usage from every recording, through the probe's own scrub step, and
/// writes each back as `--evidence` writes it. Run once by hand:
/// `cargo test -p armageddon-agents --test probe_fixtures -- --ignored rescrub`.
#[test]
#[ignore = "rewrites the recordings"]
fn rescrub_the_recordings() {
    for c in CHECKS {
        let path = dir().join(format!("{c}.json"));
        let mut r = recorded(c);
        probe::evidence::drop_usage(&mut r.evidence);
        let text = serde_json::to_string_pretty(&r).unwrap() + "\n";
        fs::write(&path, text).unwrap();
    }
}
