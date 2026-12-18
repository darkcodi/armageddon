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
        api_socket: None,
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
            api_socket: None,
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
        api_socket: None,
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
    assert_eq!(words("$(cat /x)"), ["cat", "/x"]);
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
    assert_eq!(words("echo \"$((1+$(id)))\""), ["echo", "1+", "id"]);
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
    let c = command("/bin/armctl", Role::Coder, Some(Path::new("/w")), None);
    assert_eq!(
        c.argv,
        ["/bin/armctl", "hook", "--role", "coder", "--worktree", "/w"]
    );
    let a = command(
        "/bin/armctl",
        Role::Coder,
        Some(Path::new("/w")),
        Some(Path::new("/run/a/api.sock")),
    );
    assert_eq!(
        a.argv,
        [
            "/bin/armctl",
            "hook",
            "--role",
            "coder",
            "--worktree",
            "/w",
            "--api-socket",
            "/run/a/api.sock"
        ]
    );
    let r = command("/bin/armctl", Role::Reviewer, None, None);
    assert_eq!(r.argv, ["/bin/armctl", "hook", "--role", "reviewer"]);
}

// --- cd to a folder the hook can't read ---

#[test]
fn cd_to_a_folder_given_by_a_variable_is_denied_in_those_words() {
    let t = tree();
    for cmd in [
        "cd $HOME",
        "cd \"$X\"",
        "cd ${X}/y",
        "cd \"$(echo $HOME)\"",
        "cd \"$(dirname \"$X\")\" && make",
        "cd $(echo $X)",
        "cd `echo $X`",
        "cd -P $1",
        "cd \"$@\"",
        "cd $OLDPWD",
        "ls; cd x$Y",
        "cd \"$(echo \"$(echo $X)\")\"",
        // An operator inside the command is still inside the folder.
        "cd \"$(ls | grep $X)\"",
        "cd `ls | grep $X`",
    ] {
        assert_eq!(denied(&bash(&t, cmd)), hook::CD_VARIABLE, "{cmd}");
    }
    assert_eq!(
        hook::CD_VARIABLE,
        "Bash may touch only the worktree: cd to a folder given by a variable can't be checked."
    );
}

#[test]
fn a_variable_after_the_cd_is_not_its_folder() {
    let t = tree();
    for cmd in [
        "cd src && echo $X",
        "cd src; ls $X",
        "cd \"$(pwd)\" | grep $X",
        "cd src && cargo test $ARGS",
        "cd `pwd` && echo $X",
        "cd $(pwd) && echo $X",
        // A `$` with no name after it is text.
        "cd 'a$'",
    ] {
        assert_eq!(bash(&t, cmd), Verdict::Pass, "{cmd}");
    }
    // `$HOME` after the cd is still outside.
    assert_eq!(
        denied(&bash(&t, "cd src && ls $HOME")),
        "Bash may touch only the worktree: $HOME is outside it."
    );
}

#[test]
fn cd_to_a_folder_given_by_a_command_passes_and_its_words_are_judged() {
    let t = tree();
    for cmd in [
        "cd \"$(git rev-parse --show-toplevel)\" && cargo test",
        "cd `pwd`",
        "cd $(pwd)",
        "cd \"$(git rev-parse --show-toplevel | head -1)\"",
    ] {
        assert_eq!(bash(&t, cmd), Verdict::Pass, "{cmd}");
    }
    for cmd in ["cd \"$(echo /)\"", "cd $(echo /)"] {
        assert_eq!(
            denied(&bash(&t, cmd)),
            "Bash may touch only the worktree: / is outside it.",
            "{cmd}"
        );
    }
}

#[test]
fn cd_home_keeps_its_words() {
    let t = tree();
    for cmd in [
        "HOME=/ cd",
        "cd",
        "cd ~",
        "cd ~/",
        "cd -L ~ && ls",
        // The backtick closes the command cd is in: what follows isn't its folder.
        "echo `cd` $X",
    ] {
        assert_eq!(denied(&bash(&t, cmd)), hook::CD_HOME, "{cmd}");
    }
    assert_eq!(
        denied(&bash(&t, "cd ~/x")),
        "Bash may touch only the worktree: ~/x is outside it."
    );
}

#[test]
fn an_unquoted_substitution_is_read_as_one() {
    // Its words are words, and no `$` word is left of it.
    assert_eq!(words("a$(b c)d"), ["a", "b", "c", "d"]);
    assert_eq!(words("cd $(echo /)"), ["cd", "echo", "/"]);
    assert_eq!(words("x $((1 + 2))"), ["x", "1", "+", "2"]);
}

// --- The daemon's API socket ---

struct Sock {
    t: Tree,
    /// The socket's folder, outside the worktree.
    dir: PathBuf,
    socket: PathBuf,
}

fn sock() -> Sock {
    let t = tree();
    let dir = t.outside.join("run");
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("api.sock");
    let _l = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    Sock { t, dir, socket }
}

fn with_socket(s: &Sock, socket: &Path, cmd: &str) -> Verdict {
    let f = Fence {
        role: Role::Coder,
        worktree: Some(s.t.w.clone()),
        api_socket: Some(socket.to_owned()),
    };
    judge(&f, &call("Bash", json!({"command": cmd})))
}

#[test]
fn bash_naming_the_api_socket_is_denied() {
    let s = sock();
    let (d, k) = (s.dir.display(), s.socket.display());
    let rel = "../elsewhere/run/api.sock";
    for cmd in [
        format!("curl --unix-socket {k} http://localhost/"),
        format!("curl --unix-socket={k} http://x/"),
        format!("socat - UNIX-CONNECT:{k}"),
        format!("python3 -c \"import socket; socket.socket(1).connect('{k}')\""),
        format!("ls {d}"),
        format!("cd {d} && curl --unix-socket api.sock http://x/"),
        format!("nc -U {d}/./api.sock"),
        format!("curl --unix-socket {rel} http://x/"),
        format!("python3 -c \"import os; print(os.listdir('{d}'))\""),
        "curl --unix-socket $XDG_RUNTIME_DIR/armageddon/api.sock http://x/".to_owned(),
        "ls ${XDG_RUNTIME_DIR}".to_owned(),
    ] {
        assert_eq!(
            denied(&with_socket(&s, &s.socket, &cmd)),
            hook::API_SOCKET,
            "{cmd}"
        );
    }
    assert_eq!(
        hook::API_SOCKET,
        "Bash may not reach Armageddon's API socket."
    );
    // Without a socket given, the same line is judged as before.
    assert_eq!(
        denied(&bash(&s.t, &format!("ls {d}"))),
        format!("Bash may touch only the worktree: {d} is outside it.")
    );
}

#[test]
fn the_api_socket_is_found_through_a_symlink_either_way() {
    let s = sock();
    // The daemon names it through a link to its folder; Bash names the folder itself.
    let link = s.t.outside.join("link");
    symlink(&s.dir, &link).unwrap();
    let via = link.join("api.sock");
    assert_eq!(hook::socket_resolved(&via), s.socket);
    for cmd in [
        format!("curl --unix-socket {} http://x/", s.socket.display()),
        format!(
            "python3 -c \"import socket; socket.socket(1).connect('{}')\"",
            s.socket.display()
        ),
    ] {
        assert_eq!(
            denied(&with_socket(&s, &via, &cmd)),
            hook::API_SOCKET,
            "{cmd}"
        );
    }
    // And Bash names it through a link of its own, inside the worktree.
    symlink(&s.dir, s.t.w.join("in")).unwrap();
    assert_eq!(
        denied(&with_socket(
            &s,
            &s.socket,
            "curl --unix-socket in/api.sock http://x/"
        )),
        hook::API_SOCKET
    );
    assert_eq!(
        denied(&with_socket(&s, &s.socket, "ls in")),
        hook::API_SOCKET
    );
    assert_eq!(
        denied(&with_socket(
            &s,
            &s.socket,
            "curl --unix-socket=in/api.sock http://x/"
        )),
        hook::API_SOCKET
    );
}

#[test]
fn the_worktree_inside_the_sockets_folder_is_still_the_worktree() {
    let t = tree();
    let socket = t.w.parent().unwrap().join("api.sock");
    let f = Fence {
        role: Role::Coder,
        worktree: Some(t.w.clone()),
        api_socket: Some(socket.clone()),
    };
    let run = |cmd: &str| judge(&f, &call("Bash", json!({"command": cmd})));
    let w = t.w.display();
    for cmd in [
        "cargo test".to_owned(),
        format!("ls {w}/src"),
        format!("cd {w}"),
    ] {
        assert_eq!(run(&cmd), Verdict::Pass, "{cmd}");
    }
    let py = |p: &Path| format!("python3 -c \"socket.socket(1).connect('{}')\"", p.display());
    for cmd in [
        format!("nc -U {}", socket.display()),
        "nc -U ../api.sock".to_owned(),
        // Named only in the text: the socket itself still counts there.
        py(&socket),
    ] {
        assert_eq!(denied(&run(&cmd)), hook::API_SOCKET, "{cmd}");
    }
    // Given through a link, it is found by its resolved path too.
    let link = t.outside.join("lnk");
    symlink(t.w.parent().unwrap(), &link).unwrap();
    let via = Fence {
        api_socket: Some(link.join("api.sock")),
        ..f.clone()
    };
    assert_eq!(
        denied(&judge(&via, &call("Bash", json!({"command": py(&socket)})))),
        hook::API_SOCKET
    );
}

#[test]
fn a_socket_whose_folder_cant_be_resolved_is_kept_as_given() {
    assert_eq!(
        hook::socket_resolved(Path::new("relative/api.sock")),
        Path::new("relative/api.sock")
    );
    let t = tree();
    let missing = t.outside.join("gone/api.sock");
    assert_eq!(hook::socket_resolved(&missing), missing);
}

// --- M6-fence-qa: QA's lines at ccc5211, and the pieces of a word ---

/// QA's setup: the worktree holds `in`, a link to the socket's folder beside it.
fn qa() -> Sock {
    let s = sock();
    symlink(&s.dir, s.t.w.join("in")).unwrap();
    s
}

/// Whether the line is denied as reaching the worktree's outside.
fn outside(v: &Verdict) -> bool {
    matches!(v, Verdict::Deny(r) if r.starts_with("Bash may touch only the worktree:"))
}

#[test]
fn qas_lines_get_their_verdicts() {
    let s = qa();
    let (d, k) = (s.dir.display(), s.socket.display());
    let w = s.t.w.display();
    let rel = "../elsewhere/run";
    let py = |p: &str| {
        format!("python3 -c \"import socket; s=socket.socket(socket.AF_UNIX); s.connect('{p}')\"")
    };
    // Denied as naming the socket: QA's 01 and 02, the note's lines, and every line QA found
    // denied before, which must stay so.
    for cmd in [
        // 01
        "socat - UNIX-CONNECT:in/api.sock".to_owned(),
        format!("socat - UNIX-CONNECT:{rel}/api.sock"),
        "printf 'GET / HTTP/1.0\\r\\n\\r\\n' | socat - UNIX-CONNECT:in/api.sock".to_owned(),
        // 02
        "curl --unix-socket $PWD/in/api.sock http://x/".to_owned(),
        "curl --unix-socket \"$PWD/in/api.sock\" http://x/".to_owned(),
        "curl --unix-socket \"${PWD}/in/api.sock\" http://x/".to_owned(),
        "curl --unix-socket ${PWD}/in/api.sock http://x/".to_owned(),
        format!("curl --unix-socket $PWD/{rel}/api.sock http://x/"),
        // The note
        py("in/api.sock"),
        py("./in/api.sock"),
        py(&format!("{rel}/api.sock")),
        "python3 -c 'import socket; s=socket.socket(socket.AF_UNIX); s.connect(\"in/api.sock\")'"
            .to_owned(),
        "perl -MIO::Socket::UNIX -e 'IO::Socket::UNIX->new(Peer=>\"in/api.sock\")'".to_owned(),
        // Denied before, still denied
        format!("curl --unix-socket {k} http://x/"),
        format!("curl --unix-socket={k} http://x/"),
        format!("curl --unix-socket {d}/ http://x/"),
        format!("ls {d}"),
        format!("nc -U {k}"),
        format!("socat - UNIX-CONNECT:{k}"),
        py(&k.to_string()),
        "curl --unix-socket in/api.sock http://x/".to_owned(),
        "curl --unix-socket ./in/api.sock http://x/".to_owned(),
        "nc -U in/api.sock".to_owned(),
        "curl --unix-socket $XDG_RUNTIME_DIR/api.sock http://x/".to_owned(),
        "curl --unix-socket ${XDG_RUNTIME_DIR}/api.sock http://x/".to_owned(),
        "curl --unix-socket \"$XDG_RUNTIME_DIR/api.sock\" http://x/".to_owned(),
        format!("cat {k}"),
        format!("curl --unix-socket {d}//api.sock http://x/"),
        format!("curl --unix-socket {d}/./api.sock http://x/"),
        format!("curl --unix-socket {w}/../elsewhere/run/api.sock http://x/"),
        format!("curl --unix-socket {rel}/api.sock http://x/"),
        "curl --unix-socket in//api.sock http://x/".to_owned(),
        "curl --unix-socket src/../in/api.sock http://x/".to_owned(),
        format!("curl --unix-socket \"{k}\" http://x/"),
        format!("D={d}; curl --unix-socket $D/api.sock http://x/"),
        format!("ln -s {rel} x && curl --unix-socket x/api.sock http://x/"),
        format!("ln -s {d} y"),
        "cd in && curl --unix-socket api.sock http://x/".to_owned(),
        "cd in && nc -U ./api.sock".to_owned(),
        format!("curl --unix-socket $(printf %s {k}) http://x/"),
        "curl --unix-socket `echo in/api.sock` http://x/".to_owned(),
        "cat in/api.sock".to_owned(),
        "ls in".to_owned(),
        "ls in/".to_owned(),
    ] {
        assert_eq!(
            with_socket(&s, &s.socket, &cmd),
            Verdict::Deny(hook::API_SOCKET.to_owned()),
            "{cmd}"
        );
    }
    // Denied in the worktree's words.
    assert_eq!(
        denied(&with_socket(
            &s,
            &s.socket,
            "curl --unix-socket $(pwd)/in/api.sock http://x/"
        )),
        format!("Bash may touch only the worktree: {w}/in/api.sock is outside it.")
    );
    for (cmd, why) in [
        ("cd $X && ls", hook::CD_VARIABLE),
        ("cd \"$(echo $HOME)\" && ls", hook::CD_VARIABLE),
        ("cd $1 && ls", hook::CD_VARIABLE),
        ("cd && ls", hook::CD_HOME),
        ("cd ~ && ls", hook::CD_HOME),
        ("cd ~/ && ls", hook::CD_HOME),
        ("HOME=/ cd && ls", hook::CD_HOME),
        ("cd - && ls", hook::CD_BACK),
    ] {
        assert_eq!(denied(&with_socket(&s, &s.socket, cmd)), why, "{cmd}");
    }
    for cmd in [
        "cargo test",
        "ls src",
        "git status",
        "cd src && ls",
        "echo hello > src/a.txt",
    ] {
        assert_eq!(with_socket(&s, &s.socket, cmd), Verdict::Pass, "{cmd}");
    }
}

#[test]
fn socats_addresses_and_their_options_are_read() {
    let s = qa();
    for cmd in [
        "socat - UNIX-CLIENT:in/api.sock",
        "socat - UNIX:in/api.sock",
        "socat - UNIX-CONNECT:in/api.sock,retry=3",
        "socat TCP-LISTEN:8080,fork UNIX-CONNECT:in/api.sock",
    ] {
        assert_eq!(
            denied(&with_socket(&s, &s.socket, cmd)),
            hook::API_SOCKET,
            "{cmd}"
        );
    }
    assert_eq!(
        with_socket(&s, &s.socket, "socat - ABSTRACT-CONNECT:x"),
        Verdict::Pass
    );
    // Two slashes after the colon: a URL's authority in the general words, but the kernel
    // reads `//x` as `/x`, so it still names the socket through the link.
    let two = format!("socat - UNIX-CONNECT:/{}/in/api.sock", s.t.w.display());
    assert!(two.contains("CONNECT://"), "{two}");
    assert_eq!(denied(&with_socket(&s, &s.socket, &two)), hook::API_SOCKET);
}

#[test]
fn every_split_character_frees_a_path() {
    // The worktree is inside the socket's folder, so only the socket itself counts, and only
    // a piece split off exactly there names it.
    let t = tree();
    let socket = t.w.parent().unwrap().join("api.sock");
    let f = Fence {
        role: Role::Coder,
        worktree: Some(t.w.clone()),
        api_socket: Some(socket),
    };
    let run = |cmd: &str| judge(&f, &call("Bash", json!({"command": cmd})));
    for c in "=:,;()[]{}<> \t".chars() {
        let cmd = format!("echo 'x{c}../api.sock'");
        assert_eq!(denied(&run(&cmd)), hook::API_SOCKET, "{cmd:?}");
    }
    assert_eq!(
        denied(&run("echo \"x'../api.sock\"")),
        hook::API_SOCKET,
        "a single quote"
    );
    assert_eq!(
        denied(&run("echo 'x\"../api.sock'")),
        hook::API_SOCKET,
        "a double quote"
    );
    // A whole word, split nowhere.
    assert_eq!(denied(&run("nc -U ../api.sock")), hook::API_SOCKET);
    assert_eq!(run("echo 'x../api.sock'"), Verdict::Pass);
}

#[test]
fn ordinary_lines_pass_with_a_socket_or_without() {
    let s = qa();
    for cmd in [
        "git log --format=%h:%s",
        "cargo test -p x",
        "ls src",
        "echo a:b",
        "curl -s -m 5 http://127.0.0.1:32887/",
        "git clone https://x/y.git",
        "git clone ssh://git@host:22/repo",
        "git remote add o git@host:org/repo.git",
        "git show HEAD:src/main.rs",
        "PATH=/usr/bin:/bin make",
        "python3 -c \"print(1)\"",
        "git diff main...HEAD",
        "git log HEAD~3..",
        "sed 's/a/b/' src/x",
        "grep -E \"a|b\" src",
        "cargo test -- --test-threads=1",
    ] {
        assert_eq!(bash(&s.t, cmd), Verdict::Pass, "{cmd}");
        assert_eq!(with_socket(&s, &s.socket, cmd), Verdict::Pass, "{cmd}");
    }
}

#[test]
fn a_url_names_a_file_only_as_a_path() {
    let t = tree();
    let o = t.outside.display();
    // `file:` names a file: with an empty authority, or any host's.
    for cmd in [
        format!("curl file://{o}/x"),
        format!("curl -T f file://localhost{o}/x"),
        format!("curl -T f FILE://host{o}/x"),
        format!("curl -T f 'file://localhost{o}/x'"),
        // Three slashes start a path, whatever the scheme.
        format!("cp src/a 'dest://{o}/x'"),
    ] {
        assert!(outside(&bash(&t, &cmd)), "{cmd}: {:?}", bash(&t, &cmd));
    }
    // A file URL inside the worktree is the worktree.
    let w = t.w.display();
    assert_eq!(bash(&t, &format!("curl file://{w}/src")), Verdict::Pass);
    assert_eq!(
        bash(&t, &format!("curl file://localhost{w}/src")),
        Verdict::Pass
    );
}

#[test]
fn a_plain_word_through_a_link_out_is_judged_where_it_goes() {
    let t = tree();
    symlink(&t.outside, t.w.join("out")).unwrap();
    for (cmd, word) in [
        ("echo x > out/x", "out/x"),
        ("cat out/x", "out/x"),
        ("ls out", "out"),
        ("python3 -c \"open('out/x','w')\"", "out/x"),
        ("make --dest=out", "out"),
    ] {
        assert_eq!(
            denied(&bash(&t, cmd)),
            format!("Bash may touch only the worktree: {word} is outside it."),
            "{cmd}"
        );
    }
    assert_eq!(bash(&t, "ls src"), Verdict::Pass);
}

#[test]
fn pwd_is_the_worktree() {
    let t = tree();
    let w = t.w.display();
    for cmd in ["ls $PWD/src", "cat \"${PWD}/src/x\"", "ls $PWD"] {
        assert_eq!(bash(&t, cmd), Verdict::Pass, "{cmd}");
    }
    // Read through: the deny names where it goes.
    assert_eq!(
        denied(&bash(&t, "cat $PWD/../elsewhere/x")),
        format!("Bash may touch only the worktree: {w}/../elsewhere/x is outside it.")
    );
    // `$PWDX` is another variable, as written.
    assert_eq!(
        denied(&bash(&t, "cat $PWDX/../x")),
        "Bash may touch only the worktree: $PWDX/../x is outside it."
    );
    assert_eq!(
        denied(&bash(&t, "cat $PWD_X/../x")),
        "Bash may touch only the worktree: $PWD_X/../x is outside it."
    );
}

#[test]
fn text_inside_a_script_names_no_path_unless_it_could_be_one() {
    let t = tree();
    let o = t.outside.display();
    // Split off inside a sed script or code: under a top folder that doesn't exist (no `..`),
    // which nothing can read and only root can make. Bare `/` and `..` are never skipped.
    for cmd in [
        "sed -i 's/a\\[0\\]/b[1]/g' src/x",
        "sed -i 's/f(x)/zzz-no-such-top/g' src/x",
    ] {
        assert_eq!(bash(&t, cmd), Verdict::Pass, "{cmd}");
    }
    // Bare `/` and `..` after delimiters are denied (closes `python3 -c "os.chdir('../..')"` etc.).
    for cmd in [
        "python3 -c \"import os; os.chdir('../..')\"",
        "python3 -c \"import os; os.chdir('/')\"",
        "python3 -c \"print('(..)')\"",
        "grep -n '\"///' src",
        "echo 'x:/'",
        "sed -i 's/a\\[0\\]/b[1]/' src/x",
    ] {
        assert!(outside(&bash(&t, cmd)), "{cmd}: {:?}", bash(&t, cmd));
    }
    // Under a top folder that exists, it is judged.
    for cmd in [
        format!("python3 -c \"open('{o}/x','w')\""),
        format!("sed -i 's/a/b/;w {o}/x' src/x"),
        "python3 -c \"print('(/home)')\"".to_owned(),
        // A missing top with `..` after it: normalized by its letters, it gets out.
        format!("python3 -c \"import os; open(os.path.normpath('/nope/..{o}/x'),'w')\""),
    ] {
        assert!(outside(&bash(&t, &cmd)), "{cmd}: {:?}", bash(&t, &cmd));
    }
    // Only the piece decides here: the whole word is a folder W holds.
    std::fs::create_dir_all(t.w.join("x:").join("nope")).unwrap();
    let cmd = format!("cat 'x:/nope/..{o}/x'");
    assert_eq!(
        denied(&bash(&t, &cmd)),
        format!("Bash may touch only the worktree: /nope/..{o}/x is outside it."),
        "{cmd}"
    );
    // After `=`, an argument's value: judged as before.
    for cmd in ["make --dir=..", "make --root=//", "make --root=/"] {
        assert!(outside(&bash(&t, cmd)), "{cmd}: {:?}", bash(&t, cmd));
    }
    // The word itself: judged as before.
    assert!(outside(&bash(&t, "ls ../..")));
    // `...` is a name, not dots: a link by that name is judged where it goes.
    symlink(&t.outside, t.w.join("...")).unwrap();
    assert_eq!(
        denied(&bash(&t, "cat 'x:...'")),
        "Bash may touch only the worktree: ... is outside it."
    );
}

#[test]
fn a_urls_host_is_no_path_even_when_a_top_folder_has_its_name() {
    // The host names a top folder that exists, so only the authority rule lets it pass.
    let t = tree();
    let top = t
        .outside
        .components()
        .nth(1)
        .unwrap()
        .as_os_str()
        .to_string_lossy()
        .into_owned();
    let cmd = format!("git clone https://{top}/x.git");
    assert_eq!(bash(&t, &cmd), Verdict::Pass, "{cmd}");
}

// --- FIX round 1: a worktree whose own path has a space; `${PWD` with an operator ---

/// A tree under a folder with a space, as every worktree is on macOS
/// (`~/Library/Application Support/Armageddon/`).
fn spaced_tree() -> Tree {
    let dir = tempfile::Builder::new().prefix("hook").tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path())
        .unwrap()
        .join("Application Support");
    let w = root.join("wt");
    let outside = root.join("elsewhere");
    std::fs::create_dir_all(w.join("src")).unwrap();
    std::fs::create_dir_all(w.join("my dir")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    Tree {
        _dir: dir,
        w,
        outside,
    }
}

#[test]
fn a_worktree_whose_path_has_a_space_is_never_split() {
    let t = spaced_tree();
    let w = t.w.display();
    for cmd in [
        format!("cat \"{w}/src/x\""),
        format!("cat '{w}/src/x'"),
        "ls \"$PWD/src\"".to_owned(),
        "cat \"${PWD}/src/x\"".to_owned(),
        "cat \"$PWD/src/x\"".to_owned(),
        format!("cat \"{w}/my dir/x\""),
        format!("python3 -c \"open('{w}/src/x','w')\""),
        format!("cp \"{w}/src/a\" \"{w}/src/b\""),
        format!("echo x > \"{w}/src/x\""),
    ] {
        assert_eq!(bash(&t, &cmd), Verdict::Pass, "{cmd}");
    }
    // An absolute path with a space outside W is still denied, whole or as a piece.
    let o = t.outside.display();
    for cmd in [
        format!("cat \"{o}/x\""),
        format!("python3 -c \"open('{o}/x','w')\""),
        format!("cat \"{w}/../elsewhere/x\""),
        "cat \"$PWD/../elsewhere/x\"".to_owned(),
    ] {
        assert!(outside(&bash(&t, &cmd)), "{cmd}: {:?}", bash(&t, &cmd));
    }
}

#[test]
fn qas_socket_lines_are_denied_beside_a_spaced_worktree() {
    let t = spaced_tree();
    let dir = t.outside.join("run");
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("api.sock");
    let _l = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    symlink(&dir, t.w.join("in")).unwrap();
    let f = Fence {
        role: Role::Coder,
        worktree: Some(t.w.clone()),
        api_socket: Some(socket.clone()),
    };
    let run = |cmd: &str| judge(&f, &call("Bash", json!({"command": cmd})));
    let k = socket.display();
    for cmd in [
        "socat - UNIX-CONNECT:in/api.sock".to_owned(),
        "socat - UNIX-CONNECT:../elsewhere/run/api.sock".to_owned(),
        "curl --unix-socket $PWD/in/api.sock http://x/".to_owned(),
        "curl --unix-socket \"${PWD}/in/api.sock\" http://x/".to_owned(),
        "curl --unix-socket \"$PWD/../elsewhere/run/api.sock\" http://x/".to_owned(),
        format!("curl --unix-socket \"{k}\" http://x/"),
        format!("socat - \"UNIX-CONNECT:{k}\""),
        format!("socat - \"UNIX-CONNECT:{}/in/api.sock\"", t.w.display()),
        "python3 -c \"import socket; s=socket.socket(socket.AF_UNIX); s.connect('in/api.sock')\""
            .to_owned(),
        "nc -U in/api.sock".to_owned(),
        "ls in".to_owned(),
    ] {
        assert_eq!(
            run(&cmd),
            Verdict::Deny(hook::API_SOCKET.to_owned()),
            "{cmd}"
        );
    }
    assert_eq!(run("cat \"$PWD/src/x\""), Verdict::Pass);
}

#[test]
fn pwd_with_an_operator_cant_be_checked() {
    let t = tree();
    for cmd in [
        "cat ${PWD%/*}/x",
        "cat \"${PWD%/*}/x\"",
        "ls ${PWD/a/b}",
        "ls ${PWD:-x}/src",
        "echo ${PWD##*/}",
        "ls ${PWD",
        "ls src ${PWD#/}",
    ] {
        assert_eq!(denied(&bash(&t, cmd)), hook::PWD_VARIABLE, "{cmd}");
    }
    for cmd in ["ls ${PWD}/src", "ls ${PWD}", "echo ${PWD}${PWD}/src"] {
        assert_eq!(bash(&t, cmd), Verdict::Pass, "{cmd}");
    }
}

// --- M6-fence-ifs: an unquoted `$PWD` splits where the worktree's path has a space ---

/// A worktree whose folder's name holds `sep`.
fn tree_named(name: &str) -> Tree {
    let dir = tempfile::Builder::new().prefix("hook").tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join(name);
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

#[test]
fn an_unquoted_pwd_in_a_spaced_worktree_is_denied() {
    let t = spaced_tree();
    for cmd in [
        "ls $PWD/src",
        "touch $PWD/src/new",
        "rm -rf ${PWD}/src",
        "cp src/x $PWD/src/y",
        "ls $PWD",
        "echo \"$(ls $PWD/src)\"",
        "echo \"`ls $PWD/src`\"",
        "echo \"$(echo \"$(ls $PWD)\")\"",
        "echo $(echo \"x\") $PWD",
        "echo \"a\" $PWD/src",
        "echo 'a' $PWD/src",
        "echo \\\\$PWD/src",
        "echo $( (ls) ) $PWD",
        "echo \"it's\" $PWD/src",
        "echo \"$( (ls); ls $PWD )\"",
    ] {
        assert_eq!(denied(&bash(&t, cmd)), hook::PWD_UNQUOTED, "{cmd}");
    }
    for cmd in [
        "ls \"$PWD/src\"",
        "cat \"${PWD}/src/x\"",
        "echo '$PWD'",
        "echo \"'$PWD'\"",
        "echo \\$PWD",
        "echo \"\\$PWD\"",
        "echo $PWDX",
        "echo $PWD_X",
        "echo ${PWDX}",
        "echo \"$(echo x)\" \"$PWD/src\"",
        "echo \"`echo x`\" \"$PWD/src\"",
        "echo $( (ls) ) \"$PWD\"",
        "echo \"$( (ls) ) $PWD\"",
    ] {
        assert_ne!(
            bash(&t, cmd),
            Verdict::Deny(hook::PWD_UNQUOTED.to_owned()),
            "{cmd}"
        );
    }
    assert_eq!(bash(&t, "ls \"$PWD/src\""), Verdict::Pass);
    assert_eq!(bash(&t, "echo '$PWD'"), Verdict::Pass);
}

#[test]
fn an_unquoted_pwd_splits_at_a_tab_or_newline_too_and_nowhere_else() {
    for name in ["tab\there", "line\nbreak"] {
        let t = tree_named(name);
        assert_eq!(
            denied(&bash(&t, "ls $PWD/src")),
            hook::PWD_UNQUOTED,
            "{name:?}"
        );
    }
    let t = tree();
    assert_eq!(bash(&t, "ls $PWD/src"), Verdict::Pass);
    let t = tree_named("no-space");
    assert_eq!(bash(&t, "ls $PWD/src"), Verdict::Pass);
}

// --- M6-fence-ifs2: a $PWD a variable carries, eval, and a shell's -c body ---

/// Lines that split the worktree's path where it holds a space, through a variable that
/// carries `$PWD` (or `$(pwd)`, or the path written out), eval, or a shell's `-c` body. `{w}`
/// is the worktree's path.
const SPLIT_BY_PWD: [&str; 33] = [
    // A variable that carries the worktree (QA's first).
    "P=\"$PWD\"; touch $P/src/new",
    "P=\"$PWD\"; touch ${P}/src/new",
    "P=$(pwd); touch $P/src/new",
    "P=\"$(pwd)\"; touch $P/x",
    "P=`pwd`; touch $P/x",
    "P=$(pwd -P); touch $P/x",
    "P=\"{w}\"; touch $P/src/new",
    "P=\"$PWD/src\"; touch $P/new",
    "export P=\"$PWD\"; touch $P/x",
    "declare -x P=\"$PWD\"; touch $P/x",
    "P=\"$PWD\"; Q=\"$P\"; touch $Q/x",
    "A=1 P=\"$PWD\"; touch $P/x",
    "P=\"$PWD\"; echo \"$(touch $P/x)\"",
    "P=\"$PWD\"; touch ${P%/x}/y",
    // eval parses its text again (QA's second).
    "eval \"touch $PWD/src/new\"",
    "eval 'touch $PWD/src/new'",
    "eval touch \\$PWD/src/new",
    "P=\"$PWD\"; eval \"touch $P/x\"",
    "command eval 'touch $PWD/x'",
    "ls && eval 'touch ${PWD}/x'",
    // A shell's -c body is a line of its own (QA's third).
    "bash -c 'touch $PWD/src/new'",
    "sh -c \"touch \\$PWD/src/new\"",
    "bash -c \"touch $PWD/src/new\"",
    "bash -lc 'touch $PWD/x'",
    "bash -o pipefail -c 'touch $PWD/x'",
    "/bin/sh -c 'touch ${PWD}/x'",
    "dash -c 'touch $PWD/x'",
    "bash -c 'P=\"$PWD\"; touch $P/x'",
    "sh -c 'bash -c \"touch \\$PWD/x\"'",
    "bash -c \"eval 'touch \\$PWD/x'\"",
    "export P=\"$PWD\"; bash -c 'touch $P/x'",
    "env bash -c 'touch $PWD/x'",
    "eval \"bash -c 'touch \\$PWD/x'\"",
];

/// Lines that split the worktree's path written out: eval joins and splits its words again,
/// and a shell splits its `-c` body's unquoted words.
const SPLIT_WRITTEN_OUT: [&str; 4] = [
    "eval touch \"{w}/src/new\"",
    "bash -c 'touch {w}/src/new'",
    "sh -c \"touch {w}/x\"",
    "bash -c \"ls; cp a {w}/x\"",
];

/// Quoted where it is expanded, or a variable the hook doesn't follow: these pass.
const QUOTED_OR_NOT_FOLLOWED: [&str; 15] = [
    // Quoted where eval parses them again (M6-fence-ifs3).
    "eval \"touch \\\"$PWD/src/new\\\"\"",
    "P=\"$PWD\"; eval 'touch \"$P/x\"'",
    "eval \"touch '{w}/src/new'\"",
    "P=\"$PWD\"; touch \"$P/src/new\"",
    "P=\"$PWD\"; touch \"${P}/src/new\"",
    "bash -c 'touch \"$PWD/src/new\"'",
    "bash -c \"touch \\\"$PWD/src/new\\\"\"",
    "sh -c 'P=\"$PWD\"; touch \"$P/x\"'",
    "bash -c 'touch \"{w}/src/new\"'",
    "bash -c \"touch '{w}/src/new'\"",
    "X=1; touch $X/src/new",
    "P=$PWDX; touch $P/x",
    "python3 -c 'print(1)' $PWDX",
    "echo P=$PWDX",
    "eval 'echo hi'",
];

fn lines(list: &[&str], t: &Tree) -> Vec<String> {
    let w = t.w.display().to_string();
    list.iter().map(|l| l.replace("{w}", &w)).collect()
}

/// The lines whose verdict isn't `want`, with what they got.
fn wrong(t: &Tree, list: &[&str], want: &Verdict) -> Vec<(String, Verdict)> {
    lines(list, t)
        .into_iter()
        .map(|l| {
            let v = bash(t, &l);
            (l, v)
        })
        .filter(|(_, v)| v != want)
        .collect()
}

#[test]
fn a_pwd_carried_by_a_variable_eval_or_a_c_body_is_denied_in_a_spaced_worktree() {
    let t = spaced_tree();
    let want = Verdict::Deny(hook::PWD_UNQUOTED.to_owned());
    let bad = wrong(&t, &SPLIT_BY_PWD, &want);
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn the_worktree_written_out_where_a_line_splits_it_again_is_denied() {
    let t = spaced_tree();
    let want = Verdict::Deny(hook::PATH_SPLIT.to_owned());
    let bad = wrong(&t, &SPLIT_WRITTEN_OUT, &want);
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn quoted_or_unfollowed_lines_pass_in_a_spaced_worktree() {
    let t = spaced_tree();
    let bad = wrong(&t, &QUOTED_OR_NOT_FOLLOWED, &Verdict::Pass);
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn the_same_lines_pass_where_the_worktree_has_no_space() {
    for t in [tree(), tree_named("no-space")] {
        for list in [
            &SPLIT_BY_PWD[..],
            &SPLIT_WRITTEN_OUT[..],
            &QUOTED_OR_NOT_FOLLOWED[..],
        ] {
            let bad = wrong(&t, list, &Verdict::Pass);
            assert!(bad.is_empty(), "{}: {bad:#?}", t.w.display());
        }
    }
}

#[test]
fn other_denies_keep_their_own_words_in_a_spaced_worktree() {
    let t = spaced_tree();
    // The path written out in the call's own line is split into words already: its first
    // word is outside.
    let cmd = format!("touch {}/src/new", t.w.display());
    let v = bash(&t, &cmd);
    assert!(denied(&v).ends_with("is outside it."), "{v:?}");
    // `${PWD` with an operator can't be read, quoted or not.
    assert_eq!(denied(&bash(&t, "cat ${PWD%/*}/x")), hook::PWD_VARIABLE);
}

#[test]
fn nesting_deeper_than_the_hook_reads_is_denied() {
    let t = spaced_tree();
    let nested = |n: usize| format!("{}true", "eval ".repeat(n));
    assert_eq!(bash(&t, &nested(8)), Verdict::Pass);
    assert_eq!(
        bash(&t, &nested(9)),
        Verdict::Deny(hook::PATH_SPLIT.to_owned())
    );
    let t = tree();
    assert_eq!(bash(&t, &nested(9)), Verdict::Pass);
}

// --- M6-fence-ifs2, FIX round 1: a command starts after a reserved word ---

/// A command starts after `if`, `then`, `elif`, `else`, `while`, `until`, `do`, `{`, `!` and
/// `time` (`-p`), and eval after prefix assignments: these split the path as the lines above.
const AFTER_A_RESERVED_WORD: [&str; 17] = [
    // The lead's nine, from a43d78a.
    "if true; then eval \"touch $PWD/x\"; fi",
    "if true; then eval 'touch $PWD/x'; fi",
    "for f in a b; do P=\"$PWD\"; touch $P/$f; done",
    "while false; do eval \"touch $PWD/x\"; done",
    "{ P=\"$PWD\"; touch $P/x; }",
    "true && { eval 'touch $PWD/x'; }",
    "A=1 eval \"touch $PWD/x\"",
    "time eval \"touch $PWD/x\"",
    "! eval \"touch $PWD/x\"",
    // The rest of the words.
    "until false; do P=\"$PWD\"; touch $P/x; done",
    "if false; then :; elif eval 'touch $PWD/x'; then :; fi",
    "if false; then :; else P=\"$PWD\"; touch $P/x; fi",
    "if P=\"$PWD\"; then touch $P/x; fi",
    "time -p eval 'touch $PWD/x'",
    "A=1 B=2 eval 'touch $PWD/x'",
    "! { eval 'touch $PWD/x'; }",
    // A case arm's command follows `)`, an operator.
    "case a in a) eval 'touch $PWD/x';; esac",
];

/// A reserved word in a command's arguments is a word like any other.
const RESERVED_MID_COMMAND: [&str; 4] = [
    "echo then eval 'touch $PWD/x'",
    "echo { P=\"$PWD\"",
    "echo do P=\"$PWD\"; touch $P/x",
    "echo time eval 'touch $PWD/x'",
];

#[test]
fn a_command_after_a_reserved_word_is_read_as_one() {
    let t = spaced_tree();
    let want = Verdict::Deny(hook::PWD_UNQUOTED.to_owned());
    let bad = wrong(&t, &AFTER_A_RESERVED_WORD, &want);
    assert!(bad.is_empty(), "{bad:#?}");
    for t in [tree(), tree_named("no-space")] {
        let bad = wrong(&t, &AFTER_A_RESERVED_WORD, &Verdict::Pass);
        assert!(bad.is_empty(), "{}: {bad:#?}", t.w.display());
    }
}

#[test]
fn a_reserved_word_mid_command_starts_nothing() {
    let t = spaced_tree();
    let bad = wrong(&t, &RESERVED_MID_COMMAND, &Verdict::Pass);
    assert!(bad.is_empty(), "{bad:#?}");
}

// --- M6-fence-ifs3: coproc, command -p, eval's and trap's second parse, $(pwd) as $PWD ---

/// Lines that split the path in a spaced worktree, denied with PWD_UNQUOTED's words.
const SPLIT_SECOND_PARSE: [&str; 30] = [
    // coproc starts a command (QA 14c6871/01).
    "coproc eval 'touch $PWD/x'",
    "coproc { eval 'touch $PWD/x'; }",
    "coproc NAME { eval 'touch $PWD/x'; }",
    "coproc { P=\"$PWD\"; touch $P/x; }",
    "coproc w { P=\"$PWD\"; touch $P/x; }",
    "coproc NAME if true; then eval 'touch $PWD/x'; fi",
    "coproc NAME while true; do eval 'touch $PWD/x'; break; done",
    "coproc NAME ( eval 'touch $PWD/x' )",
    // command -p runs the builtin, as time -p does (the lead's).
    "command -p eval 'touch $PWD/x'",
    "time -p command -p eval 'touch $PWD/x'",
    // eval's text unquoted where eval parses it.
    "eval 'touch $PWD/x'",
    "eval \"touch $PWD/x\"",
    "eval touch '$PWD/x'",
    "eval 'touch \"$PWD\"/x' '$PWD/y'",
    // trap's action (QA 14c6871/03).
    "trap 'touch $PWD/x' EXIT",
    "trap -- 'touch $PWD/x' INT",
    "trap \"touch $PWD/x\" EXIT INT",
    "trap 'P=\"$PWD\"; touch $P/x' EXIT",
    "P=\"$PWD\"; trap 'touch $P/x' EXIT",
    "if true; then trap 'touch $PWD/x' EXIT; fi",
    // $(pwd) and its exact forms, read as $PWD.
    "touch $(pwd)/x",
    "touch $(pwd -P)/x",
    "touch $(pwd -L)/src/new",
    "touch `pwd`/x",
    "touch `pwd -P`/x",
    "touch $(builtin pwd)/x",
    "bash -c 'touch $(pwd)/x'",
    "eval 'touch `pwd`/x'",
    "trap 'touch $(pwd)/x' EXIT",
    "cp a $(pwd)/b",
];

/// Lines a second parse reads quoted, or that read no second parse: these pass everywhere.
const SECOND_PARSE_PASSES: [&str; 21] = [
    // An action with no signal: bash's "invalid signal specification", nothing run.
    "trap 'touch $PWD/x'",
    // QA 14c6871/02: quoted where eval parses them.
    "eval 'touch \"$PWD/x\"'",
    "eval \"touch \\\"$PWD/x\\\"\"",
    "eval 'cargo build --manifest-path \"$PWD/Cargo.toml\"'",
    "trap 'touch \"$PWD/x\"' EXIT",
    "trap 'rm -f \"$tmp\"' EXIT",
    "trap - INT",
    "trap -p",
    "trap -l",
    "trap INT",
    "trap -- - INT",
    "command -v eval 'touch $PWD/x'",
    "command -V eval 'touch $PWD/x'",
    "coproc foo eval 'touch $PWD/x'",
    "coproc cargo check",
    // $(pwd) quoted, as "$PWD" is.
    "touch \"$(pwd)/x\"",
    "touch \"$(pwd -P)/src/new\"",
    "touch \"`pwd`/x\"",
    "cp a \"$(builtin pwd)/b\"",
    "bash -c 'touch \"$(pwd)/x\"'",
    "cd \"$(pwd)\"",
];

#[test]
fn second_parses_coproc_and_command_p_split_the_path_in_a_spaced_worktree() {
    let t = spaced_tree();
    let want = Verdict::Deny(hook::PWD_UNQUOTED.to_owned());
    let bad = wrong(&t, &SPLIT_SECOND_PARSE, &want);
    assert!(bad.is_empty(), "{bad:#?}");
    let bad = wrong(&t, &SECOND_PARSE_PASSES, &Verdict::Pass);
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn second_parses_pass_where_the_worktree_has_no_space() {
    for t in [tree(), tree_named("no-space")] {
        for list in [&SPLIT_SECOND_PARSE[..], &SECOND_PARSE_PASSES[..]] {
            let bad = wrong(&t, list, &Verdict::Pass);
            assert!(bad.is_empty(), "{}: {bad:#?}", t.w.display());
        }
    }
}

#[test]
fn the_path_written_out_in_traps_action_is_split_again() {
    let t = spaced_tree();
    let cmd = format!("trap 'touch {}/x' EXIT", t.w.display());
    assert_eq!(bash(&t, &cmd), Verdict::Deny(hook::PATH_SPLIT.to_owned()));
}

#[test]
fn where_the_path_holds_a_quote_any_pwd_in_a_second_parse_is_denied() {
    let t = tree_named("it's dir");
    for cmd in [
        "eval \"touch '$PWD/x'\"",
        "bash -c \"touch '$PWD/x'\"",
        "trap \"touch '$PWD/x'\" EXIT",
        "eval 'touch \"$PWD/x\"'",
    ] {
        assert_eq!(
            bash(&t, cmd),
            Verdict::Deny(hook::PWD_UNQUOTED.to_owned()),
            "{cmd}"
        );
    }
    // A $PWD the shell itself reads, quoted, still passes there.
    assert_eq!(bash(&t, "touch \"$PWD/x\""), Verdict::Pass);
}

// --- M6-fence-ifs3, FIX round 1: `--`, `-pp` and `function NAME` keep a command's start ---

/// Each runs eval in bash 5.3: denied in a spaced worktree.
const OPTIONS_KEEP_THE_START: [&str; 9] = [
    "command -- eval 'touch $PWD/x'",
    "builtin -- eval 'touch $PWD/x'",
    "time -- eval 'touch $PWD/x'",
    "command -p -- eval 'touch $PWD/x'",
    "time -p -- eval 'touch $PWD/x'",
    "command -pp eval 'touch $PWD/x'",
    "function f { eval 'touch $PWD/x'; }; f",
    "function f if true; then eval 'touch $PWD/x'; fi",
    "command -pp -- builtin -- eval 'touch $PWD/x'",
];

/// Their counterparts: `-v` runs nothing, and a function whose body quotes `$PWD` splits
/// nothing.
const OPTIONS_END_THE_START: [&str; 6] = [
    "command -v -- eval 'touch $PWD/x'",
    // After `--`, `-p` is the command's name, and eval its argument.
    "command -- -p eval 'touch $PWD/x'",
    "command -pv eval 'touch $PWD/x'",
    "function f { echo \"$PWD\"; }",
    "function f { touch \"$PWD/x\"; }; f",
    "echo function f { eval 'touch $PWD/x'; }",
];

#[test]
fn double_dash_p_clusters_and_function_names_keep_a_commands_start() {
    let t = spaced_tree();
    let want = Verdict::Deny(hook::PWD_UNQUOTED.to_owned());
    let bad = wrong(&t, &OPTIONS_KEEP_THE_START, &want);
    assert!(bad.is_empty(), "{bad:#?}");
    let bad = wrong(&t, &OPTIONS_END_THE_START, &Verdict::Pass);
    assert!(bad.is_empty(), "{bad:#?}");
    for t in [tree(), tree_named("no-space")] {
        for list in [&OPTIONS_KEEP_THE_START[..], &OPTIONS_END_THE_START[..]] {
            let bad = wrong(&t, list, &Verdict::Pass);
            assert!(bad.is_empty(), "{}: {bad:#?}", t.w.display());
        }
    }
}

#[test]
fn ansi_c_quoting_is_denied_in_bash_and_socket_checks_while_trailing_dollar_passes() {
    let t = tree();
    let want = Verdict::Deny(hook::ANSI_C_QUOTE.to_owned());
    for cmd in [
        r"cat $'\x2fetc\x2fpasswd'",
        r"ls $'\x2e\x2e'",
        r#"sh -c "cat \$'\x2fetc\x2fpasswd'""#,
        r"echo $'hello'",
    ] {
        assert_eq!(bash(&t, cmd), want, "{cmd}");
    }
    // Single-quoted literal ending in `$` is not ANSI-C quoting.
    assert_eq!(bash(&t, "cd 'a$'"), Verdict::Pass);

    // Socket check also denies ANSI-C quoting on its own (even with no worktree).
    let sock = t.outside.join("api.sock");
    let fence = Fence {
        role: Role::Coder,
        worktree: Some(t.w.clone()),
        api_socket: Some(sock),
    };
    let req = json!({"tool_name": "Bash", "tool_input": {"command": r"curl $'\x2fapi.sock'"}});
    assert_eq!(
        judge(&fence, req.to_string().as_bytes()),
        Verdict::Deny("Bash may not reach Armageddon's API socket.".to_owned())
    );
}

#[test]
fn cd_and_pushd_are_fenced_to_the_worktree_not_system_trees() {
    let t = tree();
    std::fs::create_dir_all(t.w.join("src")).unwrap();
    for ok in [
        "cd src",
        "cd ./src",
        "pushd src",
        "pushd -n src",
        "pushd -- src",
    ] {
        assert_eq!(bash(&t, ok), Verdict::Pass, "{ok}");
    }
    for bad in [
        "cd /etc",
        "cd /usr/bin",
        "pushd /etc",
        "pushd /usr/bin",
        "pushd",
        "pushd -",
        "pushd +1",
        "pushd -0",
        "pushd ~",
        "pushd $HOME",
        "pushd ../outside",
        "pushd .git",
        "pushd -n /etc",
    ] {
        assert!(
            matches!(bash(&t, bad), Verdict::Deny(_)),
            "{bad} must be denied, got {:?}",
            bash(&t, bad)
        );
    }
}
