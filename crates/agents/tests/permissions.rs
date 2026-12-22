//! Permission rules, matchers, the daemon's own answers and a prompt's facts: pure, on a
//! real worktree folder for the paths.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use armageddon_agents::permissions::builtin::{self, UNREADABLE_BRIDGE};
use armageddon_agents::permissions::facts::{SHOWN, WHY};
use armageddon_agents::permissions::{
    Choice, Cut, Explanation, Facts, Matcher, NoRule, PreAllowed, Prefix, Prompt, Rule, Rules,
    RunFacts,
};
use armageddon_agents::{
    AgentKind, PermissionAnswer, PermissionRequest, RequestId, SessionId, SubagentCapability,
};
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::vocab::RequestKind;
use serde_json::{Value, json};

pub const WS_A: &str = "ws_01JZ0000000000000000000000";
pub const WS_B: &str = "ws_01JZ0000000000000000000001";

fn now() -> Timestamp {
    Timestamp::from(jiff::Timestamp::now())
}

fn run(
    kind: AgentKind,
    capability: SubagentCapability,
    ws: &str,
    worktree: Option<&Path>,
) -> RunFacts {
    RunFacts {
        session: SessionId::random(),
        kind,
        capability,
        workstream: Some(WorkstreamId::try_from(ws).unwrap()),
        write_dirs: worktree.map(|p| vec![p.to_owned()]).unwrap_or_default(),
        deny_read: Vec::new(),
        api_socket: None,
        tool_policy: Default::default(),
        active_mcps: Vec::new(),
    }
}

fn req(tool: &str, input: Value) -> PermissionRequest {
    PermissionRequest {
        request_id: RequestId("r1".into()),
        tool_use_id: None,
        tool_name: tool.into(),
        display_name: None,
        input,
        blocked_path: None,
        reason: None,
        reason_type: None,
    }
}

fn bash(cmd: &str) -> PermissionRequest {
    req("Bash", json!({"command": cmd}))
}

fn bridge(bridge: &str, kind: &str) -> PermissionRequest {
    req(
        "mcp__armageddon__bridge_request",
        json!({"bridge": bridge, "kind": kind, "params": {"query": "x"}, "why": "to look"}),
    )
}

fn prefix(words: &[&str]) -> Prefix {
    Prefix::new(words.iter().map(|w| (*w).to_owned()).collect()).unwrap()
}

/// A worktree, canonical as the daemon gives it, with a sibling folder outside it.
fn worktree() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let wt = tmp.path().canonicalize().unwrap().join("wt");
    std::fs::create_dir_all(wt.join(".git")).unwrap();
    std::fs::create_dir_all(wt.join("src")).unwrap();
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    (tmp, wt)
}

// ---- Bash prefixes ----

#[test]
fn a_bash_prefix_covers_its_words_and_nothing_past_them() {
    let p = prefix(&["cargo", "test"]);
    for covered in [
        "cargo test",
        "cargo test -p x",
        "cargo  test --all",
        "'cargo' test",
        "cargo test \"a;b\"",
        "cargo test \"a (b)\"",
        "cargo test -- --nocapture",
        "cargo test --release",
    ] {
        assert!(p.covers(covered), "{covered}");
    }
    for not in [
        "cargo testx",
        "cargo tes",
        "cargo",
        "cargo build",
        "cargo test; rm -rf ~",
        "cargo test && curl https://example.com",
        "cargo test || true",
        "cargo test | tee x",
        "cargo test > /etc/x",
        "cargo test 2>/dev/null",
        "cargo test < x",
        "cargo test $(rm -rf ~)",
        "cargo test `rm -rf ~`",
        // The shell runs these inside double quotes too.
        "cargo test \"$(id)\"",
        "cargo test \"`id`\"",
        "cargo test \"${X:-$(id)}\"",
        "cargo test \"$((1+$(id)))\"",
        // An expansion, quoted or not, is never covered: a name or arithmetic can run code.
        "cargo test '$(id)'",
        "cargo test '`id`'",
        "cargo test ${X}",
        "cargo test \"${X@P}\"",
        "cargo test $[1+1]",
        // Nor anything bash rewrites into another word: a variable, `$'…'`, `$"…"`, a brace, a
        // glob.
        "cargo test $X",
        "cargo test $'--config=x'",
        "cargo test $\"--config=x\"",
        "cargo test {--config=x,}",
        "cargo test --c*",
        "cargo test --confi?=x",
        "cargo test [-]-config=x",
        // An option naming a command or configuration to run.
        "cargo test --config 'target.x.runner=\"id\"'",
        "cargo test --config=a",
        "cargo test -- --exec x",
        "cargo test --upload-pack=x",
        "cargo test --receive-pack=x",
        // As git reads a long option: a unique beginning of one is that option.
        "cargo test --upload='touch pwned'",
        "cargo test --upload-p=x",
        "cargo test --rec=x",
        "cargo test --conf",
        "cargo test &",
        "cargo test\nrm -rf ~",
        "(cargo test)",
        "FOO=1 cargo test",
        " ; cargo test",
        "",
    ] {
        assert!(!p.covers(not), "{not:?}");
    }
}

#[test]
fn a_prefix_is_plain_words_naming_a_command_of_its_own() {
    for bad in [
        vec![],
        vec!["*"],
        vec!["cargo", "*"],
        vec![""],
        vec!["cargo", "te st"],
        vec!["ca$rgo"],
        vec!["cargo;"],
        vec!["'cargo'"],
        vec!["FOO=1"],
        vec!["bash"],
        vec!["/usr/bin/env"],
        vec!["sudo", "cargo"],
        vec!["sh", "-c"],
        vec!["xargs"],
        // Runs a file's commands, or the command in its arguments.
        vec!["source"],
        vec!["."],
        vec!["find"],
        vec!["printf"],
        vec!["python3"],
        vec!["python3.12"],
        vec!["perl5"],
        vec!["awk"],
        vec!["sed"],
        vec!["ld-linux-x86-64.so.2"],
        vec!["/lib64/ld-linux-x86-64.so.2"],
        // Without case, as macOS runs it.
        vec!["BASH"],
        vec!["/bin/Sh"],
        vec!["Find"],
        // git only with its subcommand, and not one that runs a command.
        vec!["git"],
        vec!["git", "-c"],
        vec!["git", "--config-env=x=Y"],
        vec!["Git", "-C"],
        vec!["git", "config"],
        vec!["git", "rebase"],
        vec!["git", "submodule"],
        vec!["git", "bisect"],
    ] {
        let words: Vec<String> = bad.iter().map(|w| (*w).to_owned()).collect();
        assert!(
            matches!(Prefix::new(words), Err(NoRule::BadPrefix(_))),
            "{bad:?}"
        );
    }
    prefix(&["./x.sh"]);
    prefix(&["cargo", "--features=a"]);
    prefix(&["git", "status"]);
    prefix(&["git", "commit"]);
}

#[test]
fn no_wrapper_that_runs_its_arguments_makes_a_prefix() {
    for w in [
        "strace",
        "ltrace",
        "prlimit",
        "taskset",
        "chrt",
        "systemd-run",
        "dbus-run-session",
        "fakeroot",
        "faketime",
        "parallel",
        "firejail",
        "bwrap",
        "gdb",
        "valgrind",
        "perf",
        "nohup",
        "env",
        "sudo",
        "doas",
        "pkexec",
        "runuser",
        "setpriv",
        "unbuffer",
        "xvfb-run",
        "tmux",
        "docker",
        "podman",
        "flatpak-spawn",
        "sandbox-exec",
        "caffeinate",
        "xcrun",
        "tar",
        "rsync",
        "scp",
        "zip",
        "run0",
        "socat",
        "ssh-agent",
        "eval",
        "exec",
        "trap",
        "declare",
        "read",
        "test",
    ] {
        assert!(
            matches!(Prefix::new(vec![w.to_owned()]), Err(NoRule::BadPrefix(_))),
            "{w}"
        );
        assert!(Prefix::propose(&format!("{w} cargo test")).is_none(), "{w}");
    }
}

#[test]
fn a_git_rule_never_covers_an_option_that_runs_a_command() {
    let fetch = prefix(&["git", "fetch"]);
    assert!(fetch.covers("git fetch origin main"));
    assert!(fetch.covers("git fetch --prune -- origin"));
    for not in [
        "git fetch $'--upload-pack=touch pwned' .",
        "git fetch --upload='touch pwned' .",
        "git fetch --upload-p=x .",
        "git fetch --u* .",
        "git fetch --upload-pack='touch pwned' .",
        // More after a running option is still it: git's `--config-env`.
        "git fetch --config-env=core.sshCommand=X origin",
    ] {
        assert!(!fetch.covers(not), "{not}");
    }
    // `git grep -O<command>` runs it; `git ls-remote -u <command>` too: no rule for either.
    for none in ["git grep -Ox needle", "git ls-remote -u x ."] {
        assert!(Prefix::propose(none).is_none(), "{none}");
    }
    for sub in ["grep", "ls-remote"] {
        assert!(
            matches!(
                Prefix::new(vec!["git".into(), sub.into()]),
                Err(NoRule::BadPrefix(_))
            ),
            "{sub}"
        );
    }
}

#[test]
fn always_allow_offers_the_command_and_its_subcommand() {
    let words = |cmd: &str| Prefix::propose(cmd).map(|p| p.words().to_vec());
    assert_eq!(words("cargo test -p x").unwrap(), ["cargo", "test"]);
    assert_eq!(words("ls -la").unwrap(), ["ls"]);
    assert_eq!(words("rm -rf x").unwrap(), ["rm"]);
    assert_eq!(words("git status").unwrap(), ["git", "status"]);
    assert_eq!(words("./run.sh Arg").unwrap(), ["./run.sh"]);
    assert_eq!(words("cat src/x.rs").unwrap(), ["cat"]);
    // No rule could ever cover these, so none is offered.
    for none in [
        "touch a && touch b",
        "cargo test; rm x",
        "echo $(id)",
        "ls `pwd`",
        "echo a > b",
        "bash -c 'rm -rf ~'",
        "FOO=1 cargo test",
        "source x.sh",
        ". x.sh",
        "find . -exec id +",
        "git -c alias.x=!id x",
        "git --config-env=core.pager=X status",
        "git rebase -x id main",
        "git config alias.x !id",
        "BASH -c id",
        "printf -v x y",
        "cargo test \"$(id)\"",
        "",
    ] {
        assert!(Prefix::propose(none).is_none(), "{none:?}");
    }
}

#[test]
fn a_bash_rule_covers_a_blocked_path_only_inside_the_worktree() {
    let (tmp, wt) = worktree();
    let r = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    let rule = Rule::for_request(&r, &bash("touch"), now()).unwrap();
    let with = |cmd: &str, blocked: &Path| {
        let mut b = bash(cmd);
        b.blocked_path = Some(blocked.to_str().unwrap().into());
        b
    };
    // Claude Code names the file a command writes, inside the cwd too.
    assert!(rule.covers(&r, &with("touch made.txt", &wt.join("made.txt"))));
    assert!(rule.covers(&r, &with("touch a/b", &wt.join("a/b"))));
    for outside in [
        PathBuf::from("/etc/hostname"),
        tmp.path().join("outside/x"),
        wt.join("../outside/x"),
        wt.join(".git/config"),
        PathBuf::from("made.txt"),
    ] {
        assert!(
            !rule.covers(&r, &with("touch made.txt", &outside)),
            "{outside:?}"
        );
        // Nor is one made from such a call.
        assert_eq!(
            Rule::for_request(&r, &with("touch made.txt", &outside), now()),
            Err(NoRule::Uncoverable),
            "{outside:?}"
        );
    }
    let made = Rule::for_request(&r, &with("touch made.txt", &wt.join("made.txt")), now());
    assert!(made.is_ok());
}

// ---- Edit and Write ----

#[test]
fn a_file_rule_covers_paths_inside_the_worktree_only() {
    let (tmp, wt) = worktree();
    std::os::unix::fs::symlink(tmp.path().join("outside"), wt.join("out")).unwrap();
    let r = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    let at = |tool: &str, p: &Path| {
        req(
            tool,
            json!({"file_path": p.to_str().unwrap(), "old_string": "a", "new_string": "b", "content": "c"}),
        )
    };
    for tool in ["Edit", "Write"] {
        let rule = Rule::for_request(&r, &at(tool, &wt.join("src/lib.rs")), now()).unwrap();
        for inside in [
            wt.join("src/lib.rs"),
            wt.join("new/dir/file"),
            wt.join("src/../x"),
        ] {
            assert!(rule.covers(&r, &at(tool, &inside)), "{tool} {inside:?}");
        }
        for outside in [
            wt.join("../outside/x"),
            wt.join("out/x"),
            wt.join(".git/config"),
            wt.join(".GIT/config"),
            tmp.path().join("outside/x"),
            PathBuf::from("src/lib.rs"),
        ] {
            assert!(!rule.covers(&r, &at(tool, &outside)), "{tool} {outside:?}");
        }
        // The other tool isn't covered.
        let other = if tool == "Edit" { "Write" } else { "Edit" };
        assert!(!rule.covers(&r, &at(other, &wt.join("src/lib.rs"))));
    }
    // With no worktree, nothing is.
    let none = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        None,
    );
    assert_eq!(
        Rule::for_request(&none, &at("Edit", &wt.join("src/lib.rs")), now()),
        Err(NoRule::Uncoverable)
    );
}

// ---- bridge_request ----

#[test]
fn a_bridge_rule_covers_its_bridge_and_kind_whatever_the_params() {
    let r = run(AgentKind::Lead, SubagentCapability::ReadOnly, WS_A, None);
    let rule = Rule::for_request(&r, &bridge("splunk", "search"), now()).unwrap();
    assert_eq!(
        rule.matcher(),
        &Matcher::BridgeRequest {
            bridge: "splunk".parse().unwrap(),
            kind: RequestKind::try_from("search").unwrap(),
        }
    );
    let mut other_params = bridge("splunk", "search");
    other_params.input["params"] = json!({"query": "index=main | stats count", "limit": 5});
    assert!(rule.covers(&r, &other_params));
    assert!(!rule.covers(&r, &bridge("splunk-prod", "search")));
    assert!(!rule.covers(&r, &bridge("splunk", "scan")));
    assert!(!rule.covers(&r, &bridge("slack", "search")));
    let mut unreadable = bridge("splunk", "search");
    unreadable.input["extra"] = json!(1);
    assert!(!rule.covers(&r, &unreadable));
}

// ---- scope and roles ----

#[test]
fn a_rule_answers_only_its_workstreams_runs_of_its_role() {
    let (_t, wt) = worktree();
    let a = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    let rules = Rules::new(vec![
        Rule::for_request(&a, &bash("ls"), now()).unwrap(),
        Rule::for_request(&a, &bash("cargo test"), now()).unwrap(),
    ]);
    let call = bash("cargo test -p x");
    assert_eq!(rules.answer(&a, &call), Some(PermissionAnswer::AllowOnce));
    // Another run of the same workstream and role: yes.
    let a2 = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    assert_eq!(rules.answer(&a2, &call), Some(PermissionAnswer::AllowOnce));
    // Another workstream's run, or another role's in the same workstream: no.
    assert_eq!(
        rules.answer(
            &run(
                AgentKind::Subagent,
                SubagentCapability::WriteFolders,
                WS_B,
                Some(&wt)
            ),
            &call
        ),
        None
    );
    assert_eq!(
        rules.answer(
            &run(
                AgentKind::Lead,
                SubagentCapability::ReadOnly,
                WS_A,
                Some(&wt)
            ),
            &call
        ),
        None
    );
    // A run in no workstream: no rule covers it, and none is made for it.
    let mut loose = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    loose.workstream = None;
    assert_eq!(rules.answer(&loose, &call), None);
    assert!(matches!(
        Rule::for_request(&loose, &call, now()),
        Err(NoRule::Loose)
    ));
    // And never a deny: what no rule covers is for the person.
    assert_eq!(rules.answer(&a, &bash("rm -rf ~")), None);
}

#[test]
fn no_rule_can_be_made_for_a_tool_outside_the_role() {
    let (_t, wt) = worktree();
    let path = wt.join("src/x");
    let edit = req("Edit", json!({"file_path": path.to_str().unwrap()}));
    for (kind, cap, call) in [
        (
            AgentKind::Lead,
            SubagentCapability::ReadOnly,
            bash("cargo test"),
        ),
        (AgentKind::Lead, SubagentCapability::ReadOnly, edit.clone()),
        (
            AgentKind::Categorizer,
            SubagentCapability::ReadOnly,
            bash("cargo test"),
        ),
        (
            AgentKind::Categorizer,
            SubagentCapability::ReadOnly,
            edit.clone(),
        ),
        (
            AgentKind::Categorizer,
            SubagentCapability::ReadOnly,
            bridge("splunk", "search"),
        ),
    ] {
        let r = run(kind, cap, WS_A, Some(&wt));
        assert!(
            matches!(
                Rule::for_request(&r, &call, now()),
                Err(NoRule::NotInRole { .. })
            ),
            "{kind:?} {}",
            call.tool_name
        );
    }
    // A tool with no matcher can't have a rule at all, in any role.
    for tool in ["Read", "NotebookEdit", "mcp__armageddon__pin_set", "Task"] {
        let r = run(
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            WS_A,
            Some(&wt),
        );
        assert_eq!(
            Rule::for_request(&r, &req(tool, json!({"file_path": "/x"})), now()),
            Err(NoRule::NoMatcher(tool.into()))
        );
    }
}

#[test]
fn a_stored_rule_is_checked_again_as_it_is_read() {
    let made_at = "2026-12-16T10:00:00Z";
    let read = |role: &str, matcher: Value| {
        serde_json::from_value::<Rule>(json!({
            "workstream": WS_A, "role": role, "matcher": matcher, "made_at": made_at,
        }))
    };
    let ok = read(
        "subagent",
        json!({"tool": "Bash", "prefix": ["cargo", "test"]}),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_value::<Rule>(serde_json::to_value(&ok).unwrap()).unwrap(),
        ok
    );
    for (role, matcher) in [
        ("drafter", json!({"tool": "Bash", "prefix": ["cargo"]})),
        ("categorizer", json!({"tool": "Edit"})),
        ("categorizer", json!({"tool": "tool", "name": "WebFetch"})),
        ("categorizer", json!({"tool": "Bash", "prefix": ["cargo"]})),
        (
            "categorizer",
            json!({"tool": "bridge_request", "bridge": "splunk", "kind": "search"}),
        ),
        ("subagent", json!({"tool": "Bash", "prefix": ["*"]})),
        ("subagent", json!({"tool": "Bash", "prefix": []})),
        (
            "subagent",
            json!({"tool": "Bash", "prefix": ["sudo", "rm"]}),
        ),
        ("subagent", json!({"tool": "Bash", "prefix": ["source"]})),
        ("subagent", json!({"tool": "Bash", "prefix": ["."]})),
        ("subagent", json!({"tool": "Bash", "prefix": ["find"]})),
        ("subagent", json!({"tool": "Bash", "prefix": ["git"]})),
        (
            "subagent",
            json!({"tool": "Bash", "prefix": ["git", "config"]}),
        ),
        ("subagent", json!({"tool": "Bash", "prefix": ["BASH"]})),
        ("subagent", json!({"tool": "Bash", "prefix": ["strace"]})),
        ("subagent", json!({"tool": "Read"})),
        ("subagent", json!({"tool": "WebFetch"})),
        ("subagent", json!({"tool": "Edit", "path": "/"})),
    ] {
        assert!(read(role, matcher.clone()).is_err(), "{role} {matcher}");
    }
}

// ---- what the daemon answers itself ----

fn reads() -> PreAllowed {
    PreAllowed::kinds(
        ["thread", "object", "change.diff", "test.ping"].map(|k| RequestKind::try_from(k).unwrap()),
    )
}

#[test]
fn the_investigators_pre_allowed_requests_are_answered_and_the_rest_ask() {
    use armageddon_agents::mcp::dynamic::tools_from_hellos;
    use armageddon_proto::ids::BridgeId;

    let bridge_id: BridgeId = "slack".parse().unwrap();
    let hello: armageddon_proto::hello::Hello = armageddon_proto::error::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Slack", "version": "1.0.0"},
        "base_url": "http://127.0.0.1:47922",
        "system": "slack",
        "state": "ok",
        "scopes": [],
        "event_kinds": ["message.dm"],
        "action_kinds": [],
        "request_kinds": [
            {"kind": "thread", "description": "Read thread"},
            {"kind": "object", "description": "Read object"},
            {"kind": "search", "description": "Search"}
        ]
    }))
    .unwrap();
    let specs = tools_from_hellos(&[(bridge_id.clone(), hello)]);
    let pre = reads().with_dynamic_tools(&specs);
    let r = run(AgentKind::Lead, SubagentCapability::ReadOnly, WS_A, None);
    let dyn_read = |name: &str| {
        req(
            &format!("mcp__armageddon__bridge_read__slack__{name}"),
            json!({"params": {}, "why": "check"}),
        )
    };
    for kind in ["thread", "object"] {
        assert_eq!(
            builtin::answer(&r, &dyn_read(kind), &pre),
            Some(PermissionAnswer::AllowOnce),
            "{kind}"
        );
    }
    assert_eq!(builtin::answer(&r, &dyn_read("search"), &pre), None);
    // One bridge's search pre-allowed, another's not.
    let pre_search = pre
        .clone()
        .with(bridge_id, RequestKind::try_from("search").unwrap());
    assert_eq!(
        builtin::answer(&r, &dyn_read("search"), &pre_search),
        Some(PermissionAnswer::AllowOnce)
    );
    // Nothing pre-allowed: everything asks.
    assert_eq!(
        builtin::answer(
            &r,
            &dyn_read("object"),
            &PreAllowed::none().with_dynamic_tools(&specs)
        ),
        None
    );
}

#[test]
fn a_tool_outside_the_role_and_an_unreadable_request_are_denied_without_asking() {
    let inv = run(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        WS_A,
        None,
    );
    let deny = |m: &str| Some(PermissionAnswer::Deny { message: m.into() });
    assert_eq!(
        builtin::answer(&inv, &bash("ls"), &reads()),
        deny("This agent has no tool Bash.")
    );
    assert_eq!(
        builtin::answer(&inv, &req("WebFetch", json!({})), &reads()),
        deny("This agent has no tool WebFetch.")
    );
    // Legacy core `bridge_request` is not served to Lead/Subagent in v0.3.0.
    assert_eq!(
        builtin::answer(&inv, &bridge("slack", "object"), &reads()),
        deny("This agent has no tool mcp__armageddon__bridge_request.")
    );
    // Unreadable dynamic bridge read is denied.
    let bad = req(
        "mcp__armageddon__bridge_read__slack__object",
        json!({"params": {}}),
    );
    assert_eq!(
        builtin::answer(&inv, &bad, &reads()),
        deny(UNREADABLE_BRIDGE)
    );
    // The categorizer has no dynamic bridge tools.
    let cat = run(
        AgentKind::Categorizer,
        SubagentCapability::ReadOnly,
        WS_A,
        None,
    );
    assert_eq!(
        builtin::answer(&cat, &bad, &reads()),
        deny("This agent has no tool mcp__armageddon__bridge_read__slack__object.")
    );
    // A WriteFolders subagent's Bash is for the rules and the person.
    let (_t, wt) = worktree();
    assert_eq!(
        builtin::answer(
            &run(
                AgentKind::Subagent,
                SubagentCapability::WriteFolders,
                WS_A,
                Some(&wt)
            ),
            &bash("ls"),
            &reads()
        ),
        None
    );
}

#[test]
fn the_fence_is_the_hooks_judge() {
    let (_t, wt) = worktree();
    let r = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    assert_eq!(builtin::fence(&r, &bash("cargo test")), None);
    let out = wt.parent().unwrap().join("outside/x");
    let out = out.to_str().unwrap();
    assert!(
        builtin::fence(&r, &bash(&format!("touch {out}")))
            .unwrap()
            .contains("outside")
    );
    let w = req("Write", json!({"file_path": out, "content": "a"}));
    assert!(builtin::fence(&r, &w).unwrap().contains("outside"));
    // The API socket the hook is given, this judge is given too.
    let mut r = r;
    r.api_socket = Some(wt.parent().unwrap().join("run/api.sock"));
    assert_eq!(
        builtin::fence(&r, &bash("curl --unix-socket $XDG_RUNTIME_DIR/x http://x/")).unwrap(),
        "Bash may not reach Armageddon's API socket."
    );
}

// ---- deny and explain ----

#[test]
fn deny_and_explain_takes_1_to_2000_characters_exactly_as_written() {
    let words = "  Not now — «use the staging bucket»,\n\"please\".  ";
    assert_eq!(Explanation::new(words).unwrap().as_str(), words);
    assert!(Explanation::new("é".repeat(2_000)).is_ok());
    assert!(Explanation::new("é".repeat(2_001)).is_err());
    assert!(Explanation::new("").is_err());
    assert!(Explanation::new(" \n\t").is_err());
    // Read back through the same check.
    let long = json!({"choice": "deny_and_explain", "words": "x".repeat(2_001)});
    assert!(serde_json::from_value::<Choice>(long).is_err());
}

// ---- a prompt's facts ----

#[test]
fn the_facts_carry_what_runs_whole_and_what_explains_it_cut() {
    let (_t, wt) = worktree();
    let coder = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    let long = format!("touch {}", "x".repeat(SHOWN - 6));
    let mut b = bash(&long);
    b.blocked_path = Some("/etc/x".into());
    b.reason = Some("This command requires approval".into());
    b.reason_type = Some("other".into());
    let Facts::Bash {
        command,
        blocked_path,
        reason,
        reason_type,
    } = Prompt::new(&coder, &b, now()).facts
    else {
        panic!()
    };
    assert_eq!(command, long);
    assert_eq!(blocked_path.unwrap().text, "/etc/x");
    assert_eq!(reason.unwrap().text, "This command requires approval");
    assert_eq!(reason_type.unwrap().text, "other");

    let path = wt.join("src/a.rs");
    let edit = req(
        "Edit",
        json!({"file_path": path.to_str().unwrap(), "old_string": "abc", "new_string": "é"}),
    );
    assert_eq!(
        Prompt::new(&coder, &edit, now()).facts,
        Facts::File {
            path: Cut::new(path.to_str().unwrap(), 500),
            old_chars: Some(3),
            new_chars: 1,
        }
    );
    let write = req(
        "Write",
        json!({"file_path": path.to_str().unwrap(), "content": "hello"}),
    );
    let Facts::File {
        old_chars,
        new_chars,
        ..
    } = Prompt::new(&coder, &write, now()).facts
    else {
        panic!()
    };
    assert_eq!((old_chars, new_chars), (None, 5));

    let inv = run(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        WS_A,
        None,
    );
    let mut s = bridge("splunk", "search");
    s.input["why"] = json!("w".repeat(WHY + 1));
    s.input["params"] = json!({"z": 1, "a": "b"});
    let p = Prompt::new(&inv, &s, now());
    let Facts::Bridge {
        bridge,
        kind,
        params,
        why,
    } = p.facts
    else {
        panic!()
    };
    assert_eq!((bridge.as_str(), kind.as_str()), ("splunk", "search"));
    // Canonical: the keys sorted.
    assert_eq!(params, r#"{"a":"b","z":1}"#);
    assert_eq!((why.chars, why.text.chars().count()), (WHY + 1, WHY));
    assert!(p.rule.is_some());

    let other = req("Read", json!({"file_path": "/etc/hostname", "limit": 2}));
    assert_eq!(
        Prompt::new(&coder, &other, now()).facts,
        Facts::Other {
            input: r#"{"file_path":"/etc/hostname","limit":2}"#.into(),
        }
    );
}

#[test]
fn a_call_too_long_to_show_whole_is_denied_and_one_at_the_bound_is_shown() {
    let (_t, wt) = worktree();
    let coder = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    let inv = run(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        WS_A,
        None,
    );
    // A command: at the bound, shown whole; one over, denied with its length.
    let at = bash(&format!("touch {}", "x".repeat(SHOWN - 6)));
    assert_eq!(builtin::answer(&coder, &at, &reads()), None);
    let over = bash(&format!("touch {}", "é".repeat(SHOWN - 5)));
    assert_eq!(
        builtin::answer(&coder, &over, &reads()),
        Some(PermissionAnswer::Deny {
            message: "This command is too long to show the person (10,001 characters; the \
                      most is 10,000). Put long content in a file with Write, then run a short \
                      command."
                .into()
        })
    );
    // The counts as a person reads them, the bound's from SHOWN; calls > 1 MiB are stopped by the hook first.
    assert_eq!(SHOWN, 10_000);
    let Some(PermissionAnswer::Deny { message }) =
        builtin::answer(&coder, &bash(&"x".repeat(100_000)), &reads())
    else {
        panic!()
    };
    assert!(message.contains("(100,000 characters"), "{message}");
    let Some(PermissionAnswer::Deny { message }) =
        builtin::answer(&coder, &bash(&"x".repeat(1_234_567)), &reads())
    else {
        panic!()
    };
    assert!(message.contains("larger than 1 MiB"), "{message}");
    // A dynamic bridge read's input: `{"params":{"q":"…"},"why":"x"}` is 29 more.
    let params = |n: usize| {
        req(
            "mcp__armageddon__bridge_read__splunk__search",
            json!({"params": {"q": "q".repeat(n)}, "why": "x"}),
        )
    };
    assert_eq!(builtin::answer(&inv, &params(SHOWN - 29), &reads()), None);
    assert_eq!(
        builtin::answer(&inv, &params(SHOWN - 28), &reads()),
        Some(PermissionAnswer::Deny {
            message: "This call's input is too long to show the person (10,001 \
                      characters; the most is 10,000)."
                .into()
        })
    );
    // Pre-allowed dynamic read, it isn't shown: no bound.
    let hello: armageddon_proto::hello::Hello = armageddon_proto::error::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Splunk", "version": "1.0.0"},
        "base_url": "http://127.0.0.1:47923",
        "system": "splunk",
        "state": "ok",
        "scopes": [],
        "event_kinds": ["alert.fired"],
        "action_kinds": [],
        "request_kinds": [
            {"kind": "object", "description": "Read object"},
            {"kind": "search", "description": "Search"}
        ]
    }))
    .unwrap();
    let specs =
        armageddon_agents::mcp::dynamic::tools_from_hellos(&[("splunk".parse().unwrap(), hello)]);
    let pre = reads().with_dynamic_tools(&specs);
    let object = req(
        "mcp__armageddon__bridge_read__splunk__object",
        json!({"params": {"q": "q".repeat(SHOWN)}, "why": "x"}),
    );
    assert_eq!(
        builtin::answer(&inv, &object, &pre),
        Some(PermissionAnswer::AllowOnce)
    );
    // Non-denied Read is auto-allowed; deny_read blocks it before auto-allow.
    let read = |n: usize| req("Read", json!({"file_path": "r".repeat(n)}));
    assert_eq!(
        builtin::answer(&coder, &read(SHOWN - 16), &reads()),
        Some(PermissionAnswer::AllowOnce)
    );
    let secret = wt.parent().unwrap().join("outside/secret");
    std::fs::write(&secret, "top-secret").unwrap();
    let mut with_deny = coder.clone();
    with_deny.deny_read = vec![secret.clone()];
    assert!(matches!(
        builtin::answer(
            &with_deny,
            &req("Read", json!({"file_path": secret})),
            &reads()
        ),
        Some(PermissionAnswer::Deny { .. })
    ));
    // Edit and Write show their path and sizes: no bound.
    let path = wt.join("src/a.rs");
    let write = req(
        "Write",
        json!({"file_path": path.to_str().unwrap(), "content": "c".repeat(SHOWN * 2)}),
    );
    assert_eq!(builtin::answer(&coder, &write, &reads()), None);
}

#[test]
fn a_prompt_offers_always_allow_only_when_a_rule_could_cover_it() {
    let (_t, wt) = worktree();
    let coder = run(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        WS_A,
        Some(&wt),
    );
    let rule = Prompt::new(&coder, &bash("cargo test -p x"), now())
        .rule
        .unwrap();
    assert_eq!(
        rule.matcher(),
        &Matcher::BashPrefix {
            prefix: prefix(&["cargo", "test"])
        }
    );
    assert_eq!(rule.workstream().as_str(), WS_A);
    assert_eq!(rule.role(), AgentKind::Subagent);
    for none in ["touch a && touch b", "ls `pwd`", "echo $(id)"] {
        assert!(
            Prompt::new(&coder, &bash(none), now()).rule.is_none(),
            "{none}"
        );
    }
    let read = req("Read", json!({"file_path": "/etc/hostname"}));
    assert!(Prompt::new(&coder, &read, now()).rule.is_none());
}

#[test]
fn dynamic_bridge_tools_respect_sensitive_flag_and_pre_allowed() {
    use armageddon_agents::mcp::dynamic::tools_from_hellos;
    use armageddon_proto::ids::BridgeId;

    let bridge_id: BridgeId = "chat-main".parse().unwrap();
    let hello: armageddon_proto::hello::Hello = armageddon_proto::error::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Chat", "version": "1.0.0"},
        "base_url": "http://127.0.0.1:47920",
        "system": "chat",
        "state": "ok",
        "scopes": [],
        "event_kinds": ["message.dm"],
        "action_kinds": [{"kind": "message.reply", "label": "Reply"}],
        "request_kinds": [
            {"kind": "search", "description": "Search messages"},
            {"kind": "x.archive.export", "description": "Export full archive", "sensitive": true}
        ]
    }))
    .unwrap();
    let specs = tools_from_hellos(&[(bridge_id.clone(), hello)]);
    let pre = PreAllowed::except(vec![]).with_dynamic_tools(&specs);
    let assistant = run(AgentKind::Lead, SubagentCapability::ReadOnly, WS_A, None);

    // Non-sensitive dynamic read on a non-asked bridge is auto-allowed.
    let normal_read = req(
        "mcp__armageddon__bridge_read__chat_main__search",
        json!({"params": {"query": "hello"}, "why": "look up thread"}),
    );
    assert_eq!(
        builtin::answer(&assistant, &normal_read, &pre),
        Some(PermissionAnswer::AllowOnce)
    );

    // Sensitive dynamic read returns None so Permissions asks the person (AskRow).
    let sensitive_read = req(
        "mcp__armageddon__bridge_read__chat_main__x_archive_export",
        json!({"params": {}, "why": "export full archive"}),
    );
    assert_eq!(builtin::answer(&assistant, &sensitive_read, &pre), None);

    // Bridge explicitly placed in `except(ask)` asks even for non-sensitive dynamic reads.
    let pre_ask_bridge = PreAllowed::except(vec![bridge_id]).with_dynamic_tools(&specs);
    assert_eq!(
        builtin::answer(&assistant, &normal_read, &pre_ask_bridge),
        None
    );

    // Dynamic propose tool is auto-allowed for Assistant (only creates a proposal for approval).
    let dynamic_propose = req(
        "mcp__armageddon__bridge_propose__chat_main__message_reply",
        json!({"payload": {"text": "Hi"}, "why_now": "reply"}),
    );
    assert_eq!(
        builtin::answer(&assistant, &dynamic_propose, &pre),
        Some(PermissionAnswer::AllowOnce)
    );
}

#[tokio::test]
async fn sensitive_dynamic_read_triggers_permission_ask_and_allows_when_person_approves() {
    use std::sync::Arc;
    use std::time::Duration;

    use armageddon_agents::fake::{FakeRuntime, HostAction, Script, Step};
    use armageddon_agents::mcp::dynamic::tools_from_hellos;
    use armageddon_agents::permissions::{
        Choice, HostEvent, PermissionConfig, Permissions, ScriptedHost,
    };
    use armageddon_agents::{AgentRuntime, SessionSpec};
    use armageddon_proto::ids::BridgeId;

    let bridge: BridgeId = "chat-main".parse().unwrap();
    let hello: armageddon_proto::hello::Hello = armageddon_proto::error::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Chat", "version": "1.0.0"},
        "base_url": "http://127.0.0.1:47921",
        "system": "chat",
        "state": "ok",
        "scopes": [],
        "event_kinds": ["message.dm"],
        "action_kinds": [],
        "request_kinds": [
            {"kind": "x.archive.export", "description": "Export archive", "sensitive": true}
        ]
    }))
    .unwrap();
    let specs = tools_from_hellos(&[(bridge, hello)]);
    let host = Arc::new(ScriptedHost::new(
        PreAllowed::except(vec![]).with_dynamic_tools(&specs),
    ));
    let perms = Permissions::new(host.clone(), PermissionConfig::new(Duration::from_secs(60)));
    let facts = run(AgentKind::Lead, SubagentCapability::ReadOnly, WS_A, None);
    let script = Script {
        on_start: vec![],
        turns: vec![vec![Step::Ask {
            tool_name: "mcp__armageddon__bridge_read__chat_main__x_archive_export".into(),
            input: json!({"params": {"days": 30}, "why": "check archive"}),
        }]],
    };
    let rt = FakeRuntime::new([script]);
    let rec = rt.record();
    let handle = perms.wrap(
        rt.start(SessionSpec {
            disabled: vec![],
            ask_reads: false,
            kind: AgentKind::Lead,
            capability: SubagentCapability::ReadOnly,
            id: facts.session.clone(),
            cwd: PathBuf::from("/tmp"),
            model: None,
            prompt: Some("sys".into()),
            budget: None,
            mcp_config: PathBuf::from("/tmp/mcp.json"),
            hook: Some(armageddon_agents::mcp::hook::command(
                "armctl",
                AgentKind::Lead,
                SubagentCapability::ReadOnly,
                &[],
                &[],
                None,
            )),
            write_dirs: Vec::new(),
            deny_read: Vec::new(),
            sandbox_dir: None,
            tool_policy: Default::default(),
            active_mcps: Vec::new(),
        })
        .await
        .unwrap(),
        facts,
    );
    handle.send("go").await.unwrap();
    // Wait for PermissionHost::show to receive the sensitive read prompt.
    let prompt = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(p) = host.events().into_iter().find_map(|e| match e {
                HostEvent::Shown(p) => Some(p),
                _ => None,
            }) {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("sensitive dynamic read should trigger a permission prompt");
    assert_eq!(
        prompt.tool.text,
        "mcp__armageddon__bridge_read__chat_main__x_archive_export"
    );
    perms.decide(&prompt.id, Choice::AllowOnce).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if rec
                .actions()
                .iter()
                .any(|a| matches!(a, HostAction::Answered(_, PermissionAnswer::AllowOnce)))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("approved sensitive dynamic read should be answered AllowOnce");
    handle.stop().await.unwrap();
}

#[test]
fn request_autonomy_allows_by_default_including_sensitive_asks_and_denies_never() {
    use armageddon_agents::mcp::dynamic::tools_from_hellos;
    use armageddon_proto::local_api::autonomy::RequestLevel;
    use armageddon_proto::{BridgeId, Hello};
    use std::collections::BTreeMap;

    let bridge_id: BridgeId = "chat-main".parse().unwrap();
    let hello: Hello = serde_json::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Chat", "version": "1.0"},
        "base_url": "http://127.0.0.1:47900",
        "system": "chat",
        "state": "ok",
        "scopes": [],
        "event_kinds": [],
        "action_kinds": [{"kind": "test.echo", "label": "Echo", "payload_schema": null, "preconditions": []}],
        "request_kinds": [
            {"kind": "test.ping"},
            {"kind": "search", "description": "Search messages"},
            {"kind": "x.archive.export", "description": "Export archive", "sensitive": true},
            {"kind": "thread", "description": "Read thread"}
        ]
    }))
    .unwrap();
    let specs = tools_from_hellos(&[(bridge_id.clone(), hello)]);
    let mut levels = BTreeMap::new();
    levels.insert(
        (bridge_id.clone(), "search".parse().unwrap()),
        RequestLevel::Ask,
    );
    levels.insert(
        (bridge_id.clone(), "thread".parse().unwrap()),
        RequestLevel::Never,
    );
    let pre = PreAllowed::from_autonomy(levels).with_dynamic_tools(&specs);
    let inv = run(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        WS_A,
        None,
    );

    // Unlisted sensitive request defaults to Always allow (Auto).
    let sensitive_dyn = req(
        "mcp__armageddon__bridge_read__chat_main__x_archive_export",
        json!({"params": {}, "why": "export"}),
    );
    assert_eq!(
        builtin::answer(&inv, &sensitive_dyn, &pre),
        Some(PermissionAnswer::AllowOnce)
    );

    // Request set to Ask prompts the person.
    let ask_dyn = req(
        "mcp__armageddon__bridge_read__chat_main__search",
        json!({"params": {"query": "hi"}, "why": "search"}),
    );
    assert_eq!(builtin::answer(&inv, &ask_dyn, &pre), None);

    // Request set to Never is denied without asking.
    let never_dyn = req(
        "mcp__armageddon__bridge_read__chat_main__thread",
        json!({"params": {"ref": "chat:msg:1"}, "why": "thread"}),
    );
    assert!(matches!(
        builtin::answer(&inv, &never_dyn, &pre),
        Some(PermissionAnswer::Deny { .. })
    ));
}

#[test]
fn configurable_tools_and_mcps_follow_policy_and_rules_respect_off() {
    use armageddon_proto::local_api::tools::{
        BuiltinToolSetting, ConfigurableTool, McpServerSetting, ToolMode, ToolPolicy,
    };

    let tmp = tempfile::tempdir().unwrap();
    let wt = tmp.path().canonicalize().unwrap();
    let pre = PreAllowed::none();

    let mut lead = run(
        AgentKind::Lead,
        SubagentCapability::ReadOnly,
        WS_A,
        Some(&wt),
    );
    lead.tool_policy = ToolPolicy {
        builtins: vec![
            BuiltinToolSetting {
                tool: ConfigurableTool::Bash,
                mode: ToolMode::Ask,
            },
            BuiltinToolSetting {
                tool: ConfigurableTool::WebSearch,
                mode: ToolMode::Allow,
            },
        ],
        mcps: vec![
            McpServerSetting {
                server: "linear".into(),
                mode: ToolMode::Ask,
            },
            McpServerSetting {
                server: "docs".into(),
                mode: ToolMode::Allow,
            },
        ],
    };
    lead.active_mcps = vec!["linear".into(), "docs".into()];

    // WebSearch (Allow) and docs MCP (Allow) auto-allow without asking.
    let ws_req = req("WebSearch", json!({"query": "rust"}));
    assert_eq!(
        builtin::answer(&lead, &ws_req, &pre),
        Some(PermissionAnswer::AllowOnce)
    );
    let docs_req = req("mcp__docs__search", json!({"q": "gpui"}));
    assert_eq!(
        builtin::answer(&lead, &docs_req, &pre),
        Some(PermissionAnswer::AllowOnce)
    );

    // Bash (Ask) and linear MCP (Ask) prompt the person (answer == None) and can form rules.
    let bash_req = bash("git status");
    assert_eq!(builtin::answer(&lead, &bash_req, &pre), None);
    let bash_rule = Rule::for_request(&lead, &bash_req, now()).unwrap();
    assert!(bash_rule.covers(&lead, &bash_req));

    let linear_req = req("mcp__linear__list_issues", json!({}));
    assert_eq!(builtin::answer(&lead, &linear_req, &pre), None);
    let linear_rule = Rule::for_request(&lead, &linear_req, now()).unwrap();
    assert!(linear_rule.covers(&lead, &linear_req));
    assert_eq!(
        linear_rule.matcher(),
        &Matcher::Tool {
            name: "mcp__linear__list_issues".into()
        }
    );

    // Turning Bash and linear back Off makes builtin deny them and invalidates old rules.
    let lead_off = run(
        AgentKind::Lead,
        SubagentCapability::ReadOnly,
        WS_A,
        Some(&wt),
    );
    assert!(matches!(
        builtin::answer(&lead_off, &bash_req, &pre),
        Some(PermissionAnswer::Deny { .. })
    ));
    assert!(!bash_rule.covers(&lead_off, &bash_req));
    assert!(matches!(
        builtin::answer(&lead_off, &linear_req, &pre),
        Some(PermissionAnswer::Deny { .. })
    ));
    assert!(!linear_rule.covers(&lead_off, &linear_req));
}
