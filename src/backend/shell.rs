//! Run a single approved request with Claude Code's built-in Bash tool.
//! The bundled local command never needs a model turn or the user's login.
use super::*;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const UNAVAILABLE: &str =
    "Claude Code could not run sandboxed Bash. Check your CLI version and sandbox dependencies.";
const INVALID: &str = "Invalid response from Claude Code's sandboxed Bash tool.";

pub(super) fn validate(script: &str) -> Result<(), String> {
    if script.len() > 4096
        || script.trim().is_empty()
        || !script.bytes().all(|b| matches!(b, b' '..=b'~' | b'\n'))
    {
        return Err("The proposed command must be printable ASCII with at most 4096 bytes".into());
    }
    Ok(())
}

pub(super) fn run(w: &Workspace, script: &str, cancel: &AtomicBool) -> Result<String, String> {
    validate(script)?;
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
        r#"{"name":"armageddon-bash","version":"0.1.0"}"#,
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        plugin.join("hooks/hooks.json"),
        r#"{"modules":["./register.js"]}"#,
    )
    .map_err(|e| e.to_string())?;
    fs::write(plugin.join("hooks/register.js"), include_str!("shell.js"))
        .map_err(|e| e.to_string())?;
    if !w.files.is_empty() {
        let (files, _) = code::prepare(w, cancel)?;
        for (path, body) in files {
            let file = work.join(path);
            fs::create_dir_all(file.parent().ok_or("Missing parent for selected file")?)
                .map_err(|e| e.to_string())?;
            fs::write(file, body).map_err(|e| e.to_string())?;
        }
    }
    let settings = settings(&work, &scratch)?;
    let mut command = crate::runtime::cli::command(std::ffi::OsStr::new("claude"))?;
    command
        .current_dir(&work)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("HOME", home)
        .env("TMPDIR", scratch)
        .env("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1")
        .env("CLAUDE_CODE_SHELL", "/bin/bash")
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
            "Bash",
            "--output-format",
            "json",
            "--max-turns",
            "1",
            "--max-budget-usd",
            "0.01",
        ]);
    // Keep the exact reviewed bytes out of argv and slash-command parsing.
    let input = format!("/armageddon-bash {}", json!(script.as_bytes()));
    let mut output = Vec::new();
    let response = crate::runtime::pump(
        &mut command,
        input.as_bytes(),
        cancel,
        Duration::from_secs(20),
        128 * 1024,
        |chunk| {
            output.extend_from_slice(chunk);
            Ok(())
        },
    );
    if response.is_err() && !cancel.load(Ordering::Acquire) {
        return Err(UNAVAILABLE.into());
    }
    response?;
    report(&output)
}

fn settings(work: &Path, scratch: &Path) -> Result<Value, String> {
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
        "autoMemoryEnabled":false,
        "permissions":{"blockReadsOutsideWorkingDirectories":true},
        "sandbox":{
            "enabled":true, "failIfUnavailable":true, "allowUnsandboxedCommands":false,
            "autoAllowBashIfSandboxed":true, "excludedCommands":[],
            "filesystem":{"denyRead":["/"],"allowRead":read,"denyWrite":[work]},
            "network":{"allowedDomains":[],"strictAllowlist":true,"allowLocalBinding":false,
                "allowUnixSockets":[],"allowAllUnixSockets":false}
        },
        "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"exit 2","onFailure":"block"}]}]}
    }))
}

fn report(output: &[u8]) -> Result<String, String> {
    let reply: Value = serde_json::from_slice(output).map_err(|_| INVALID)?;
    if reply["is_error"] != false || reply["num_turns"] != 0 || reply["modelUsage"] != json!({}) {
        return Err(INVALID.into());
    }
    let body = reply["result"]
        .as_str()
        .and_then(|s| s.strip_prefix("armageddon-bash: "))
        .ok_or(UNAVAILABLE)?;
    let result: Value = serde_json::from_str(body).map_err(|_| INVALID)?;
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
        assert!(validate("echo a\rmalicious").is_err());
        assert!(validate("echo \u{202e}txt").is_err());
        assert!(validate("wc -l src/lib.rs").is_ok());
    }

    #[test]
    fn bash_requires_sandbox_and_refuses_model_responses() {
        let config = settings(Path::new("/work"), Path::new("/scratch")).unwrap();
        let sandbox = &config["sandbox"];
        assert_eq!(sandbox["enabled"], true);
        assert_eq!(sandbox["failIfUnavailable"], true);
        assert_eq!(sandbox["allowUnsandboxedCommands"], false);
        assert_eq!(sandbox["filesystem"]["denyRead"], json!(["/"]));
        assert_eq!(sandbox["network"]["strictAllowlist"], true);
        assert!(settings(Path::new("/work/*"), Path::new("/scratch")).is_err());
        let mut reply = json!({"is_error":false, "num_turns":0,"modelUsage":{},
            "result": r#"armageddon-bash: {"text":"ok"}"#});
        assert_eq!(report(reply.to_string().as_bytes()).unwrap(), "ok");
        reply["num_turns"] = json!(1);
        assert!(report(reply.to_string().as_bytes()).is_err());
        reply["num_turns"] = json!(0);
        reply["result"] = json!("armageddon-bash: {}");
        assert!(report(reply.to_string().as_bytes()).is_err());
    }

    #[test]
    #[ignore = "requires Claude Code with its Bash sandbox dependencies"]
    fn isolated_command_has_no_host_home_or_git_checkout() {
        let result = run(
            &Workspace::default(),
            r#"test ! -r ../outside && test ! -d .git && test -z "$SSH_AUTH_SOCK" && printf 'isolated'"#,
            &AtomicBool::new(false),
        ).unwrap();
        assert_eq!(result, "isolated");
    }

    #[test]
    fn bundled_command_requires_isolation_and_passes_exact_reviewed_bytes() {
        let status = std::process::Command::new("node")
            .args(["--input-type=module", "-e"])
            .arg(concat!(
                include_str!("shell.js"),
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
    const reply = await run({tool}, {args:JSON.stringify([...Buffer.from(command)])});
    assert.deepEqual(calls.slice(1), isolated ? [command] : []);
    assert.deepEqual(JSON.parse(reply.text), isolated ? {text:"output"} : {refused:true});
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
