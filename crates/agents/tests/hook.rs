//! The `PreToolUse` hook's judge (M6-mcp): a tool the role lacks is denied, the coder writes
//! only inside its worktree once every path is resolved, input it can't read is denied, and
//! it never says allow.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use armageddon_agents::mcp::hook;
use armageddon_agents::mcp::hook::{
    Class, Fence, MAX_INPUT, Verdict, builtin_class, class, judge, resolve, words,
};
use armageddon_agents::model::{BuiltinTool, McpTool, Role};
use armageddon_agents::roles::RoleSpec;
use serde_json::{Value, json};

struct Tree {
    _dir: tempfile::TempDir,
    /// The worktree, canonical.
    w: PathBuf,
    /// A folder beside it.
    outside: PathBuf,
}

fn tree() -> Tree {
    let dir = tempfile::Builder::new().prefix("hook").tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let w = root.join("wt");
    let outside = root.join("elsewhere");
    std::fs::create_dir_all(w.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    Tree {
        _dir: dir,
        w,
        outside,
    }
}

fn coder(t: &Tree) -> Fence {
    Fence {
        role: Role::Coder,
        worktree: Some(t.w.clone()),
    }
}

fn call(tool: &str, input: Value) -> Vec<u8> {
    json!({
        "session_id": "s",
        "hook_event_name": "PreToolUse",
        "cwd": "/",
        "tool_name": tool,
        "tool_input": input,
    })
    .to_string()
    .into_bytes()
}

fn denied(v: &Verdict) -> &str {
    match v {
        Verdict::Deny(r) => r,
        Verdict::Pass => panic!("passed"),
    }
}

fn write(t: &Tree, path: &Path) -> Verdict {
    judge(
        &coder(t),
        &call("Write", json!({"file_path": path, "content": "x"})),
    )
}

fn bash(t: &Tree, cmd: &str) -> Verdict {
    judge(&coder(t), &call("Bash", json!({"command": cmd})))
}

// --- Input ---

#[test]
fn input_it_cannot_read_is_denied_and_the_reason_named() {
    let t = tree();
    let f = coder(&t);
    let big = vec![b' '; MAX_INPUT + 1];
    for (input, why) in [
        (big.as_slice(), "larger than 1 MiB"),
        (b"{not json".as_slice(), "not JSON"),
        (b"".as_slice(), "not JSON"),
        (br#"{"tool_input": {}}"#.as_slice(), "no tool_name"),
        (br#"{"tool_name": 7}"#.as_slice(), "no tool_name"),
    ] {
        let v = judge(&f, input);
        let r = denied(&v);
        assert!(
            r.starts_with("Armageddon's hook couldn't read this call"),
            "{r}"
        );
        assert!(r.contains(why), "{r}");
    }
}

#[test]
fn a_deny_is_the_pre_tool_use_shape_and_a_pass_prints_nothing() {
    let v = Verdict::Deny("No.".into());
    assert_eq!(
        v.output().unwrap(),
        json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": "No.",
        }})
    );
    assert_eq!(Verdict::Pass.output(), None);
}

// --- Roles ---

#[test]
fn every_built_in_a_role_has_is_read_only_or_judged() {
    for b in BuiltinTool::ALL {
        let c = class(b.name());
        assert_eq!(c, builtin_class(b), "{}", b.name());
        assert!(
            matches!(c, Class::ReadOnly | Class::Writes(_) | Class::Shell),
            "{} is {c:?}",
            b.name()
        );
    }
    for role in Role::ALL {
        for b in RoleSpec::of(role).tools {
            assert_ne!(class(b.name()), Class::Unknown, "{role:?} {}", b.name());
        }
    }
    assert_eq!(class("MultiEdit"), Class::Writes("file_path"));
    assert_eq!(class("NotebookEdit"), Class::Writes("notebook_path"));
    assert_eq!(class("Edit"), Class::Writes("file_path"));
    for unknown in [
        "WebFetch",
        "Task",
        "mcp__other__events_search",
        "mcp__armageddon__nope",
        "mcp__armageddon",
    ] {
        assert_eq!(class(unknown), Class::Unknown, "{unknown}");
    }
}

#[test]
fn a_tool_the_role_lacks_is_denied() {
    let t = tree();
    for role in Role::ALL {
        let spec = RoleSpec::of(role);
        let f = Fence {
            role,
            worktree: Some(t.w.clone()),
        };
        for b in BuiltinTool::ALL {
            let v = judge(
                &f,
                &call(
                    b.name(),
                    json!({"file_path": t.w.join("a"), "command": "ls", "pattern": "x"}),
                ),
            );
            if spec.tools.contains(&b) {
                assert_eq!(v, Verdict::Pass, "{role:?} {}", b.name());
            } else {
                assert_eq!(denied(&v), format!("This role has no tool {}.", b.name()));
            }
        }
        for m in McpTool::ALL {
            let name = format!("mcp__armageddon__{}", m.name());
            let v = judge(&f, &call(&name, json!({})));
            if spec.mcp_tools().any(|x| x == m) {
                assert_eq!(v, Verdict::Pass, "{role:?} {name}");
            } else {
                assert!(
                    denied(&v).starts_with("This role has no tool"),
                    "{role:?} {name}"
                );
            }
        }
        for other in ["WebFetch", "MultiEdit", "NotebookEdit", "mcp__other__x"] {
            let v = judge(&f, &call(other, json!({})));
            assert!(
                denied(&v).starts_with("This role has no tool"),
                "{role:?} {other}"
            );
        }
    }
}

#[test]
fn a_judged_tool_without_a_worktree_is_denied() {
    let f = Fence {
        role: Role::Coder,
        worktree: None,
    };
    for (tool, input) in [
        ("Write", json!({"file_path": "/x"})),
        ("Edit", json!({"file_path": "/x"})),
        ("Bash", json!({"command": "ls"})),
    ] {
        assert!(
            denied(&judge(&f, &call(tool, input))).contains("no worktree"),
            "{tool}"
        );
    }
}

// --- Writes ---

#[test]
fn a_write_inside_the_worktree_passes_and_outside_is_denied() {
    let t = tree();
    assert_eq!(write(&t, &t.w.join("src/main.rs")), Verdict::Pass);
    assert_eq!(write(&t, &t.w.join("new/deep/file.rs")), Verdict::Pass);
    assert_eq!(write(&t, &t.w.join("src/../src/x.rs")), Verdict::Pass);
    let v = write(&t, &t.outside.join("x"));
    assert_eq!(
        denied(&v),
        format!(
            "Write may write only inside the worktree: {} is outside it.",
            t.outside.join("x").display()
        )
    );
    for bad in [
        t.w.join("../elsewhere/x"),
        t.w.join("src/../../elsewhere/x"),
        t.w.clone().with_file_name("wt2").join("x"),
        PathBuf::from("/etc/passwd"),
        PathBuf::from("/"),
        // `..` below a folder that doesn't exist yet.
        t.w.join("missing/../../elsewhere/x"),
    ] {
        assert!(
            matches!(write(&t, &bad), Verdict::Deny(_)),
            "{}",
            bad.display()
        );
    }
    // The worktree itself is not a file to write, but it is inside: Claude Code refuses it.
    assert_eq!(write(&t, &t.w), Verdict::Pass);
}

#[test]
fn a_relative_or_missing_path_is_denied() {
    let t = tree();
    let f = coder(&t);
    let v = judge(&f, &call("Write", json!({"file_path": "src/main.rs"})));
    assert!(denied(&v).contains("absolute path"), "{v:?}");
    let v = judge(&f, &call("Edit", json!({"path": t.w.join("a")})));
    assert!(denied(&v).contains("needs file_path"), "{v:?}");
    let v = judge(&f, &call("Edit", json!({"file_path": 7})));
    assert!(matches!(v, Verdict::Deny(_)));
}

#[test]
fn symlinks_are_followed_before_judging() {
    let t = tree();
    symlink(&t.outside, t.w.join("out")).unwrap();
    symlink(t.outside.join("file"), t.w.join("file-link")).unwrap();
    symlink("../elsewhere", t.w.join("rel-out")).unwrap();
    symlink("src", t.w.join("in")).unwrap();
    symlink(t.w.join("loop-b"), t.w.join("loop-a")).unwrap();
    symlink(t.w.join("loop-a"), t.w.join("loop-b")).unwrap();
    for bad in ["out/x", "file-link", "rel-out/x", "loop-a/x", "in/../out/x"] {
        assert!(
            matches!(write(&t, &t.w.join(bad)), Verdict::Deny(_)),
            "{bad}"
        );
    }
    assert_eq!(write(&t, &t.w.join("in/x.rs")), Verdict::Pass);
    // A link from outside into the worktree is fine: the write lands inside.
    let into = t.outside.join("into");
    symlink(&t.w, &into).unwrap();
    assert_eq!(write(&t, &into.join("x")), Verdict::Pass);
}

#[test]
fn resolve_walks_like_the_kernel() {
    let t = tree();
    symlink("src", t.w.join("s")).unwrap();
    assert_eq!(resolve(&t.w.join("s/a")).unwrap(), t.w.join("src/a"));
    assert_eq!(resolve(&t.w.join("s/../x")).unwrap(), t.w.join("x"));
    assert_eq!(resolve(&t.w.join("./src/./a")).unwrap(), t.w.join("src/a"));
    assert_eq!(resolve(Path::new("/..")).unwrap(), PathBuf::from("/"));
    assert!(resolve(&t.w.join("nope/../x")).is_none());
    // Forty links are followed, the forty-first is not.
    let mut prev = t.w.join("src");
    for i in 0..40 {
        let l = t.w.join(format!("l{i}"));
        symlink(&prev, &l).unwrap();
        prev = l;
    }
    assert_eq!(resolve(&prev.join("a")).unwrap(), t.w.join("src/a"));
    let one_more = t.w.join("l40");
    symlink(&prev, &one_more).unwrap();
    assert!(resolve(&one_more.join("a")).is_none());
}

#[test]
fn stdins_cwd_is_never_used() {
    let t = tree();
    let input = json!({
        "tool_name": "Write",
        "cwd": t.outside,
        "tool_input": {"file_path": t.w.join("a")},
    });
    assert_eq!(
        judge(&coder(&t), input.to_string().as_bytes()),
        Verdict::Pass
    );
    let input = json!({
        "tool_name": "Write",
        "cwd": t.w,
        "tool_input": {"file_path": t.outside.join("a")},
    });
    assert!(matches!(
        judge(&coder(&t), input.to_string().as_bytes()),
        Verdict::Deny(_)
    ));
}

// --- Bash ---

#[test]
fn shell_words_are_split_as_the_shell_would() {
    assert_eq!(words("ls -la"), ["ls", "-la"]);
    assert_eq!(
        words("echo 'a b' \"c d\" e\\ f"),
        ["echo", "a b", "c d", "e f"]
    );
    assert_eq!(words("a>/x;b|c&&d<e"), ["a", "/x", "b", "c", "d", "e"]);
    assert_eq!(words("echo \"a\\\"b\""), ["echo", "a\"b"]);
    assert_eq!(words("x='/etc'/../y"), ["x=/etc/../y"]);
    assert_eq!(words("$(cat /x)"), ["$", "cat", "/x"]);
    assert_eq!(words("''"), [""]);
    assert_eq!(words("a\nb"), ["a", "b"]);
}

#[test]
fn a_command_substitution_inside_double_quotes_is_read_as_the_shell_runs_it() {
    // The command inside is read as words of its own.
    assert_eq!(words("cargo test \"$(id)\""), ["cargo", "test", "id"]);
    assert_eq!(words("cargo test \"`id`\""), ["cargo", "test", "id"]);
    assert_eq!(
        words("echo \"a $(cat /x) b\""),
        ["echo", "a ", "cat", "/x", " b"]
    );
    assert_eq!(
        words("echo \"$(echo \"a b\")c\""),
        ["echo", "echo", "a b", "c"]
    );
    assert_eq!(
        words("echo \"${X:-$(cat /x)}\""),
        ["echo", "${X:-", "cat", "/x", "}"]
    );
    assert_eq!(words("echo \"$((1+$(id)))\""), ["echo", "1+$", "id"]);
    // Text after it, even only an escaped character, is a word again.
    assert_eq!(words("echo \"$(id)\\\"\""), ["echo", "id", "\""]);
    // Escaped, it is text.
    assert_eq!(words("echo \"\\$(id)\""), ["echo", "$(id)"]);
    assert_eq!(words("echo \"\\`id\\`\""), ["echo", "`id`"]);
    // Parentheses alone stay text in quotes.
    assert_eq!(
        words("git commit -m \"fix (x)\""),
        ["git", "commit", "-m", "fix (x)"]
    );
}

#[test]
fn bash_inside_the_worktree_passes() {
    let t = tree();
    let w = t.w.display();
    for cmd in [
        "cargo test".to_owned(),
        "ls -la src".to_owned(),
        format!("cat {w}/src/main.rs"),
        format!("cd {w} && make"),
        "cd -P src && make".to_owned(),
        "cd -- src".to_owned(),
        "cd -L -- src".to_owned(),
        "cat /etc/os-release".to_owned(),
        "ls /usr/lib".to_owned(),
        "make 2>/dev/null".to_owned(),
        "echo x > /dev/stderr".to_owned(),
        "git log -- src/../src".to_owned(),
        "/usr/bin/env FOO=bar make".to_owned(),
    ] {
        assert_eq!(bash(&t, &cmd), Verdict::Pass, "{cmd}");
    }
}

#[test]
fn bash_naming_a_path_outside_is_denied() {
    let t = tree();
    let o = t.outside.display();
    let w = t.w.display();
    for cmd in [
        format!("echo x > {o}/x"),
        format!("echo x >{o}/x"),
        format!("cp src/main.rs {o}/"),
        format!("cp src/main.rs '{o}/q'"),
        format!("OUT={o}/x make"),
        format!("make --out={o}/x"),
        "cd ..".to_owned(),
        "cat ../elsewhere/x".to_owned(),
        "cd src/../..".to_owned(),
        "cat ~/.ssh/id_ed25519".to_owned(),
        "ls ~".to_owned(),
        "cat $HOME/.bashrc".to_owned(),
        "cat ${HOME}/.bashrc".to_owned(),
        "cd -".to_owned(),
        "cd".to_owned(),
        "cd && rm -rf x".to_owned(),
        "cd; rm -rf x".to_owned(),
        "cd\nrm -rf x".to_owned(),
        "cd -- ".to_owned(),
        "cd -P - && touch x".to_owned(),
        "cd -- - && touch x".to_owned(),
        "cd -L".to_owned(),
        "cd -Pe".to_owned(),
        "cd -@ -L; touch x".to_owned(),
        "cat ${HOME:-/root}/.bashrc".to_owned(),
        "cd $OLDPWD".to_owned(),
        "cat src/../../elsewhere/x".to_owned(),
        "cat /usr/../home/x".to_owned(),
        "ls /proc/self/root/home".to_owned(),
        "ls /proc/1/root".to_owned(),
        "rm -rf /".to_owned(),
        "cat /dev/sda".to_owned(),
        format!("cat {w}/../elsewhere/x"),
        format!("echo $(cat {o}/secret)"),
        // Inside double quotes, the shell runs these too.
        "cat \"$(cat ~/.ssh/id_ed25519)\"".to_owned(),
        "echo \"$(rm -rf /)\"".to_owned(),
        "echo \"x$(cat /root/x)y\"".to_owned(),
        format!("echo \"$(cat {o}/secret)\""),
        format!("echo \"`cat {o}/secret`\""),
        format!("echo \"${{X:-$(cat {o}/secret)}}\""),
        "cat \"$HOME/.bashrc\"".to_owned(),
        "cat \"${HOME}/.bashrc\"".to_owned(),
    ] {
        let v = bash(&t, &cmd);
        assert!(
            denied(&v).starts_with("Bash may touch only the worktree:"),
            "{cmd}: {v:?}"
        );
    }
    let v = judge(&coder(&t), &call("Bash", json!({})));
    assert_eq!(denied(&v), "Bash needs a command.");
}

#[test]
fn the_worktrees_git_folder_is_denied() {
    let t = tree();
    std::fs::write(t.w.join(".git"), "gitdir: /elsewhere\n").unwrap();
    for p in [
        t.w.join(".git"),
        t.w.join(".git/config"),
        t.w.join("src/../.git"),
    ] {
        let v = write(&t, &p);
        assert!(
            denied(&v).contains("may not write in the worktree's .git"),
            "{}",
            p.display()
        );
    }
    for cmd in [
        "rm .git",
        "echo gitdir: x > .git",
        "cp evil .git/config",
        "GIT_DIR=.git git log",
    ] {
        let v = bash(&t, cmd);
        assert!(denied(&v).contains("worktree's .git"), "{cmd}: {v:?}");
    }
    // Any case of the name: on a file system that folds case it is the same file.
    for p in [t.w.join(".GIT"), t.w.join(".Git"), t.w.join(".gIt/config")] {
        let v = write(&t, &p);
        assert!(
            denied(&v).contains("may not write in the worktree's .git"),
            "{}",
            p.display()
        );
    }
    for cmd in ["echo 'gitdir: x' > .GIT", "cp evil .Git/config"] {
        let v = bash(&t, cmd);
        assert!(denied(&v).contains("worktree's .git"), "{cmd}: {v:?}");
    }
    // Another name for the same file.
    std::fs::hard_link(t.w.join(".git"), t.w.join("alias")).unwrap();
    let v = write(&t, &t.w.join("alias"));
    assert!(
        denied(&v).contains("may not write in the worktree's .git"),
        "{v:?}"
    );
    let v = bash(&t, &format!("echo x > {}", t.w.join("alias").display()));
    assert!(denied(&v).contains("worktree's .git"), "{v:?}");
    for ok in [t.w.join(".gitignore"), t.w.join("src/.github/x.yml")] {
        assert_eq!(write(&t, &ok), Verdict::Pass, "{}", ok.display());
    }
    for cmd in [
        "git status",
        "git log -- .gitignore",
        "cd src && cargo test",
    ] {
        assert_eq!(bash(&t, cmd), Verdict::Pass, "{cmd}");
    }
}

#[test]
fn a_cd_with_no_folder_says_where_it_would_go() {
    let t = tree();
    for cmd in [
        "cd",
        "cd -L",
        "cd && rm -rf x",
        "cd && ls",
        "cd; ls",
        "cd -- ",
        // The backtick after it closes the command: nothing is given to cd.
        "`cd`",
        "echo `cd` x",
    ] {
        assert_eq!(denied(&bash(&t, cmd)), hook::CD_HOME, "{cmd}");
    }
    // A folder a command gives is a folder, not none: the command's words are judged.
    for cmd in [
        "cd \"$(git rev-parse --show-toplevel)\" && cargo test",
        "cd \"`git rev-parse --show-toplevel`\" && cargo test",
        "cd `git rev-parse --show-toplevel` && cargo test",
        "cd -P \"$(git rev-parse --show-toplevel)\"",
        "cd $(git rev-parse --show-toplevel)",
    ] {
        assert_eq!(bash(&t, cmd), Verdict::Pass, "{cmd}");
    }
    for (cmd, outside) in [
        ("cd \"$(echo ~)\"", "~"),
        ("cd `echo /`", "/"),
        ("cd \"$(echo /)\"", "/"),
    ] {
        assert_eq!(
            denied(&bash(&t, cmd)),
            format!("Bash may touch only the worktree: {outside} is outside it."),
            "{cmd}"
        );
    }
    assert!(hook::CD_HOME.contains("goes to the home folder"));
    for cmd in ["cd -", "cd -P - && touch x", "cd -- -"] {
        assert_eq!(denied(&bash(&t, cmd)), hook::CD_BACK, "{cmd}");
    }
}

#[test]
fn bash_follows_symlinks_too() {
    let t = tree();
    symlink(&t.outside, t.w.join("out")).unwrap();
    let v = bash(&t, &format!("echo x > {}/out/x", t.w.display()));
    assert!(matches!(v, Verdict::Deny(_)));
}

#[test]
fn a_reason_shows_at_most_two_hundred_characters_and_no_control_ones() {
    let t = tree();
    let long = format!("/\u{1b}[2J{}", "a".repeat(500));
    let v = write(&t, Path::new(&long));
    let r = denied(&v);
    assert!(!r.contains('\u{1b}'));
    assert!(r.chars().count() < 300, "{}", r.len());
}

#[test]
fn the_command_names_the_role_and_the_coders_worktree() {
    use armageddon_agents::mcp::hook::command;
    let c = command("/bin/armctl", Role::Coder, Some(Path::new("/w")));
    assert_eq!(
        c.argv,
        ["/bin/armctl", "hook", "--role", "coder", "--worktree", "/w"]
    );
    let r = command("/bin/armctl", Role::Reviewer, None);
    assert_eq!(r.argv, ["/bin/armctl", "hook", "--role", "reviewer"]);
}
