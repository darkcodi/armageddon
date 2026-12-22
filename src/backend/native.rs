//! Run exactly one reviewed native tool through a local Claude Code command.
//! Bash uses a temporary login profile. Web tools need the signed-in account.
use super::*;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const UNAVAILABLE: &str =
    "Claude Code could not run sandboxed Bash. Check your CLI version and sandbox dependencies.";
const INVALID: &str = "Invalid response from Claude Code’s built-in tool.";

pub(super) fn validate_bash(script: &str) -> Result<(), String> {
    if script.len() > 4096
        || script.trim().is_empty()
        || !script.bytes().all(|b| matches!(b, b' '..=b'~' | b'\n'))
    {
        return Err("The proposed command must be printable ASCII with at most 4096 bytes".into());
    }
    Ok(())
}

pub(super) fn run(
    kind: &str,
    w: &Workspace,
    body: &str,
    budget: f64,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let bash = kind == "Bash";
    if bash {
        validate_bash(body)?;
    } else {
        web::preflight(kind, body, cancel)?;
    }
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| e.to_string())?;
    let root = dir.path().canonicalize().map_err(|e| e.to_string())?;
    let work = root.join("work");
    let scratch = root.join("tmp");
    let home = root.join("home");
    let plugin = root.join("plugin");
    for path in [
        &work,
        &scratch,
        &home,
        &plugin.join(".claude-plugin"),
        &plugin.join("hooks"),
    ] {
        fs::create_dir_all(path).map_err(|e| e.to_string())?;
    }
    fs::write(root.join("outside"), b"private").map_err(|e| e.to_string())?;
    fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"armageddon-tool","version":"0.1.0"}"#,
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        plugin.join("hooks/hooks.json"),
        r#"{"modules":["./register.js"]}"#,
    )
    .map_err(|e| e.to_string())?;
    fs::write(plugin.join("hooks/register.js"), include_str!("native.js"))
        .map_err(|e| e.to_string())?;
    if bash && !w.files.is_empty() {
        let (files, _) = code::prepare(w, cancel)?;
        for (path, body) in files {
            let file = work.join(path);
            fs::create_dir_all(file.parent().ok_or("Missing parent for selected file")?)
                .map_err(|e| e.to_string())?;
            fs::write(file, body).map_err(|e| e.to_string())?;
        }
    }
    let mut settings = json!({
        "autoMemoryEnabled": false,
        // A missing or unsupported local command must never become a prompt.
        "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"exit 2","onFailure":"block"}]}]}
    });
    let program = std::ffi::OsStr::new("claude");
    let mut command = if bash {
        settings["sandbox"] = sandbox(&work, &scratch)?;
        settings["permissions"] = json!({"blockReadsOutsideWorkingDirectories":true});
        let mut cmd = crate::runtime::cli::command(program)?;
        cmd.env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("HOME", home)
            .env("TMPDIR", &scratch)
            .env("CLAUDE_CODE_SHELL", "/bin/bash");
        cmd
    } else {
        crate::runtime::cli::signed_in(program, &scratch)?
    };
    command
        .current_dir(&work)
        .env("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1")
        .args([
            "-p",
            "--no-session-persistence",
            "--restricted",
            "--no-chrome",
            "--setting-sources",
            "",
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
            "--permission-prompts",
            "none",
            "--settings",
            &settings.to_string(),
            "--plugin-dir",
        ])
        .arg(plugin)
        .args([
            "--tools",
            kind,
            "--allowedTools",
            kind,
            "--output-format",
            "json",
            "--max-turns",
            "1",
            "--max-budget-usd",
            &(if bash { 0.01 } else { budget }).to_string(),
        ]);
    // Code points keep user content out of argv and slash-command parsing.
    let chars: Vec<u32> = body.chars().map(u32::from).collect();
    let input = format!("/armageddon-tool {}", json!([kind, chars]));
    let mut output = Vec::new();
    let response = crate::runtime::pump(
        &mut command,
        input.as_bytes(),
        cancel,
        Duration::from_secs(if bash { 20 } else { 90 }),
        128 * 1024,
        |chunk| {
            output.extend_from_slice(chunk);
            Ok(())
        },
    );
    if bash && response.is_err() && !cancel.load(Ordering::Acquire) {
        return Err(UNAVAILABLE.into());
    }
    response?;
    report(kind, &output)
}

fn sandbox(work: &Path, scratch: &Path) -> Result<Value, String> {
    // Claude Code interprets path patterns even in its read exceptions.
    for dir in [work, scratch] {
        if dir
            .to_str()
            .is_none_or(|s| s.contains(['*', '?', '[', ']']))
        {
            return Err("Unsupported temporary directory for sandboxed Bash.".into());
        }
    }
    let mut read = vec!["/bin", "/usr/bin", "/usr/lib", "/usr/libexec", "/dev/null"];
    if cfg!(target_os = "macos") {
        read.push("/System/Library");
    } else {
        read.extend(["/lib", "/lib64", "/usr/lib64"]);
    }
    read.extend([
        work.to_str().ok_or(INVALID)?,
        scratch.to_str().ok_or(INVALID)?,
    ]);
    Ok(json!({
            "enabled":true, "failIfUnavailable":true, "allowUnsandboxedCommands":false,
            "autoAllowBashIfSandboxed":true, "excludedCommands":[],
            "filesystem":{"denyRead":["/"],"allowRead":read,"denyWrite":[work]},
            "network":{"allowedDomains":[],"strictAllowlist":true,"allowLocalBinding":false,
                "allowUnixSockets":[],"allowAllUnixSockets":false}
    }))
}

fn report(kind: &str, output: &[u8]) -> Result<String, String> {
    let reply: Value = serde_json::from_slice(output).map_err(|_| INVALID)?;
    if reply["is_error"] != false
        || reply["num_turns"] != 0
        || reply["local_command"] != "custom"
        || (kind == "Bash" && reply["modelUsage"] != json!({}))
    {
        return Err(INVALID.into());
    }
    let body = reply["result"]
        .as_str()
        .and_then(|s| s.strip_prefix("armageddon-tool: "))
        .ok_or(INVALID)?;
    let result: Value = serde_json::from_str(body).map_err(|_| INVALID)?;
    if result["tool"] != kind {
        return Err(INVALID.into());
    }
    if kind != "Bash" {
        let text = result["text"].as_str().ok_or("Claude Code could not complete the web request. Check your login and tool availability.")?;
        return web::content(text);
    }
    let text = result["text"].as_str().ok_or(UNAVAILABLE)?;
    if text.len() > 16 * 1024 {
        return Err("Bash exceeded the 16 KiB output limit.".into());
    }
    Ok(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_never_accepts_hidden_controls() {
        assert!(validate_bash("echo a\rmalicious").is_err());
        assert!(validate_bash("echo \u{202e}txt").is_err());
        assert!(validate_bash("wc -l src/lib.rs").is_ok());
    }

    #[test]
    fn bash_requires_sandbox_and_refuses_model_responses() {
        let config = sandbox(Path::new("/work"), Path::new("/scratch")).unwrap();
        assert_eq!(config["enabled"], true);
        assert_eq!(config["failIfUnavailable"], true);
        assert_eq!(config["allowUnsandboxedCommands"], false);
        assert_eq!(config["filesystem"]["denyRead"], json!(["/"]));
        assert_eq!(config["network"]["strictAllowlist"], true);
        assert!(sandbox(Path::new("/work/*"), Path::new("/scratch")).is_err());
        let mut reply = json!({"is_error":false, "num_turns":0,"local_command":"custom","modelUsage":{},
            "result": r#"armageddon-tool: {"tool":"Bash","text":"ok"}"#});
        assert_eq!(report("Bash", reply.to_string().as_bytes()).unwrap(), "ok");
        reply["num_turns"] = json!(1);
        assert!(report("Bash", reply.to_string().as_bytes()).is_err());
        reply["num_turns"] = json!(0);
        reply["result"] = json!("armageddon-tool: {}");
        assert!(report("Bash", reply.to_string().as_bytes()).is_err());
    }

    #[test]
    fn web_tools_allow_internal_model_usage_only_for_the_requested_command() {
        let mut reply = json!({"is_error":false, "num_turns":0,"local_command":"custom",
            "modelUsage":{"some-model":{"inputTokens":5}},
            "result": r#"armageddon-tool: {"tool":"WebSearch","text":"mocked web answer"}"#});
        assert_eq!(
            report("WebSearch", reply.to_string().as_bytes()).unwrap(),
            "Untrusted web content\nmocked web answer"
        );
        assert!(report("WebFetch", reply.to_string().as_bytes()).is_err());
        reply["local_command"] = Value::Null;
        assert!(report("WebSearch", reply.to_string().as_bytes()).is_err());
    }

    #[test]
    #[ignore = "requires Claude Code with its Bash sandbox dependencies"]
    fn isolated_command_has_no_host_home_or_git_checkout() {
        let result = run(
            "Bash", &Workspace::default(),
            r#"test ! -r ../outside && test ! -d .git && test -z "$SSH_AUTH_SOCK" && printf 'isolated'"#,
            1., &AtomicBool::new(false),
        ).unwrap();
        assert_eq!(result, "isolated");
    }

    #[test]
    fn bundled_command_requires_isolation_and_passes_exact_reviewed_bytes() {
        let status = std::process::Command::new("node")
            .args(["--input-type=module", "-e"])
            .arg(concat!(
                include_str!("native.js"),
                r#"
import assert from 'node:assert/strict';
const command = "printf '%s' '@file $HOME'\nwc -l selected";
let run;
register((name, match, hook) => {
    if (name === 'command.run') run = hook;
    return { catch() {} };
});
for (const isolated of [false, true]) {
    const calls = [];
    const tool = { call: async input => {
        assert.equal(input.tool, "Bash");
        calls.push(input.command);
        if (calls.length === 1) return {result: {stdout: isolated ? "isolated" : "exposed"}};
        assert.equal(input.run_in_background, false);
        return {text: "output"};
    }};
    const reply = await run({tool}, {args:JSON.stringify(["Bash",[...Buffer.from(command)]])});
    assert.deepEqual(calls.slice(1), isolated ? [command] : []);
    assert.deepEqual(JSON.parse(reply.text), isolated ? {tool:"Bash",text:"output"} : {tool:"Bash",refused:true});
}
for (const [name, body] of [["WebSearch","café @file"],["WebFetch","https://example.org"]]) {
    const calls = [];
    const tool = {call: async input => {calls.push(input); return {text:"web"};}};
    const args = JSON.stringify([name, Array.from(body, c=>c.codePointAt(0))]);
    const reply = await run({tool}, {args});
    assert.equal(calls.length, 1);
    assert.equal(calls[0].tool, name);
    assert.equal(calls[0].query ?? calls[0].url, body);
    assert.deepEqual(JSON.parse(reply.text), {tool:name, text:"web"});
}
"#
            ))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .status()
            .unwrap();
        assert!(status.success());
    }
}
