//! One approved stdio invocation per process. Inspection is local and never
//! launches anything. No shell, remote transport or server-initiated tools.
use crate::runtime::{Managed, nonblocking, pending};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const CONFIG: &str = "Check the local stdio server entry in ~/.claude.json.";
const EXEC: &str = "Choose an installed executable by absolute path or by name on PATH.";
const INVALID: &str = "Invalid MCP response.";
const LOST: &str = "Lost communication with the MCP server.";
const LIMIT: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}
struct Server {
    entry: Entry,
    exe: PathBuf,
    path: std::ffi::OsString,
    fingerprint: String,
}

fn config_path() -> Result<PathBuf, String> {
    Ok(PathBuf::from(env::var_os("HOME").ok_or(CONFIG)?).join(".claude.json"))
}
fn regular(path: &Path, max: u64) -> Result<File, ()> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| ())?;
    if !f.metadata().is_ok_and(|m| m.is_file() && m.len() <= max) {
        return Err(());
    }
    Ok(f)
}
fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}
fn server(config: &Path, name: &str) -> Result<Server, String> {
    if !valid_name(name) {
        return Err(CONFIG.into());
    }
    let file = regular(config, 4 * LIMIT as u64).map_err(|_| CONFIG)?;
    let mut doc: Value =
        serde_json::from_reader(file.take(4 * LIMIT as u64 + 1)).map_err(|_| CONFIG)?;
    let raw = doc
        .get_mut("mcpServers")
        .and_then(|s| s.get_mut(name))
        .ok_or(CONFIG)?
        .take();
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&(name, &raw)).map_err(|_| CONFIG)?);
    let entry: Entry = serde_json::from_value(raw).map_err(|_| CONFIG)?;
    if !matches!(entry.kind.as_deref(), None | Some("stdio"))
        || entry.command.is_empty()
        || entry.args.len() > 128
        || entry.env.len() > 64
        || entry
            .args
            .iter()
            .any(|a| a.contains('\0') || matches!(a.as_str(), "-c" | "-e" | "--eval" | "--command"))
        || entry.env.iter().any(|(k, v)| {
            !valid_name(k)
                || v.contains('\0')
                || matches!(k.as_str(), "HOME" | "PATH" | "TMPDIR" | "BASH_ENV" | "ENV")
                || k.starts_with("LD_")
                || k.starts_with("DYLD_")
        })
    {
        return Err("Use a direct stdio command without shell or environment overrides.".into());
    }

    let path = env::join_paths(
        env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|p| p.is_absolute()),
    )
    .map_err(|_| EXEC)?;
    let command = Path::new(&entry.command);
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let exe = if command.is_absolute() && executable(command) {
        command.to_path_buf()
    } else if valid_name(&entry.command) {
        env::split_paths(&path)
            .filter(|d| d.is_absolute())
            .map(|d| d.join(command))
            .find(|p| executable(p))
            .ok_or(EXEC)?
    } else {
        return Err(EXEC.into());
    };
    let exe = exe.canonicalize().map_err(|_| EXEC)?;
    let filename = exe.file_name().and_then(|s| s.to_str()).ok_or(EXEC)?;
    if matches!(
        filename,
        "sh" | "dash"
            | "bash"
            | "zsh"
            | "ksh"
            | "fish"
            | "csh"
            | "tcsh"
            | "busybox"
            | "env"
            | "pwsh"
            | "sudo"
            | "su"
    ) || exe.to_str().is_none_or(|s| s.chars().any(char::is_control))
    {
        return Err(EXEC.into());
    }

    hash.update(serde_json::to_vec(&(&exe, &path)).map_err(|_| EXEC)?);
    // Bind approval to executable contents as well as its resolved path.
    let mut file = regular(&exe, 256 * LIMIT as u64)
        .map_err(|_| EXEC)?
        .take(256 * LIMIT as u64 + 1);
    if std::io::copy(&mut file, &mut hash).map_err(|_| EXEC)? > 256 * LIMIT as u64 {
        return Err(EXEC.into());
    }
    Ok(Server {
        entry,
        exe,
        path,
        fingerprint: format!("{:x}", hash.finalize()),
    })
}

pub(super) fn inspect(name: &str) -> Result<(String, String), String> {
    let server = server(&config_path()?, name)?;
    let description = format!(
        "{} · {} arguments · {} environment values\nReview the {} entry in ~/.claude.json. Configuration {}",
        server.exe.display(),
        server.entry.args.len(),
        server.entry.env.len(),
        name,
        server.fingerprint.get(..12).ok_or(EXEC)?
    );
    Ok((description, server.fingerprint))
}

pub(super) fn call(
    name: &str,
    fingerprint: &str,
    tool: &str,
    arguments: &Value,
    cancel: &AtomicBool,
) -> Result<String, String> {
    run(
        &config_path()?,
        name,
        fingerprint,
        tool,
        arguments,
        cancel,
        Duration::from_secs(30),
    )
}

fn run(
    config: &Path,
    name: &str,
    fingerprint: &str,
    tool: &str,
    arguments: &Value,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<String, String> {
    let server = server(config, name)?;
    if server.fingerprint != fingerprint {
        return Err("MCP server changed. Review the updated configuration.".into());
    }
    if (!tool.is_empty() && !valid_name(tool))
        || !arguments.is_object()
        || arguments.to_string().len() > 65536
        || (tool.is_empty() && arguments != &json!({}))
    {
        return Err(
            "Use a tool name and a JSON object, or leave the tool blank and use {} to list tools."
                .into(),
        );
    }
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    let dir = tempfile::tempdir().map_err(|_| "Cannot prepare MCP working directory.")?;
    let child = Command::new(&server.exe)
        .args(&server.entry.args)
        .env_clear()
        .env("PATH", &server.path)
        .env("HOME", dir.path())
        .env("TMPDIR", dir.path())
        .envs(&server.entry.env)
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| "Could not start the approved MCP server.")?;
    let mut io = Session {
        child: Managed(child),
        cancel,
        end: Instant::now() + timeout,
        buffer: Vec::new(),
        total: 0,
    };
    nonblocking(io.child.0.stdin.as_ref().ok_or(LOST)?).map_err(|_| LOST)?;
    nonblocking(io.child.0.stdout.as_ref().ok_or(LOST)?).map_err(|_| LOST)?;
    let init = io.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-11-25","capabilities":{},
            "clientInfo":{"name":"Armageddon","version":env!("CARGO_PKG_VERSION")}
        }),
    )?;
    if !matches!(
        init["protocolVersion"].as_str(),
        Some("2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05")
    ) || !init["capabilities"]["tools"].is_object()
    {
        return Err("Server did not negotiate a supported MCP tools interface.".into());
    }
    io.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
    let output = if tool.is_empty() {
        io.tools()?
    } else {
        io.check()?;
        let result = io
            .request(2, "tools/call", json!({"name":tool,"arguments":arguments}))
            .map_err(|e| {
                if e == REFUSED {
                    e
                } else {
                    format!("Unknown: {e}")
                }
            })?;
        if result["isError"] == true {
            return Err("MCP tool reported an error.".into());
        }
        let blocks = result["content"]
            .as_array()
            .ok_or("Unknown: Incomplete MCP tool response.")?;
        let text: Vec<_> = blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        json!({"text":text,"structuredContent":result["structuredContent"]})
    };
    drop(io);
    // Only selected tool metadata/text crosses the boundary. Never forward
    // stderr, diagnostics, binary content or raw initialization messages.
    let mut out = output.to_string();
    for secret in server.entry.env.values().chain(&server.entry.args) {
        let value = secret
            .split_once('=')
            .filter(|_| secret.starts_with('-'))
            .map_or(secret.as_str(), |(_, s)| s);
        if !value.is_empty() {
            let encoded = json!(value).to_string();
            let escaped = encoded
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .ok_or(INVALID)?;
            out = out.replace(escaped, "#");
        }
    }
    if out.len() > 16384 {
        out.truncate(out.floor_char_boundary(16384));
        out.push_str("… [truncated]");
    }
    Ok(out)
}

const REFUSED: &str = "MCP server declined the request.";
struct Session<'a> {
    child: Managed,
    cancel: &'a AtomicBool,
    end: Instant,
    buffer: Vec<u8>,
    total: usize,
}
impl Session<'_> {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        if Instant::now() >= self.end {
            return Err("MCP server timed out.".into());
        }
        Ok(())
    }
    fn send(&mut self, v: Value) -> Result<(), String> {
        let mut data = v.to_string().into_bytes();
        data.push(b'\n');
        let mut bytes = data.as_slice();
        while !bytes.is_empty() {
            self.check()?;
            match self.child.0.stdin.as_mut().ok_or(LOST)?.write(bytes) {
                Ok(0) => return Err(LOST.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if pending(&e) => thread::sleep(Duration::from_millis(5)),
                Err(_) => return Err(LOST.into()),
            }
        }
        Ok(())
    }
    fn receive(&mut self) -> Result<Value, String> {
        let mut buf = [0; 8192];
        loop {
            self.check()?;
            if let Some(i) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Value = serde_json::from_slice(&self.buffer[..i]).map_err(|_| INVALID)?;
                self.buffer.drain(..=i);
                if line["jsonrpc"] != "2.0" {
                    return Err(INVALID.into());
                }
                return Ok(line);
            }
            match self.child.0.stdout.as_mut().ok_or(LOST)?.read(&mut buf) {
                Ok(0) => return Err(LOST.into()),
                Ok(n) => {
                    self.total += n;
                    if self.total > LIMIT {
                        return Err("MCP response exceeds 1 MiB.".into());
                    }
                    self.buffer.extend_from_slice(&buf[..n]);
                }
                Err(e) if pending(&e) => thread::sleep(Duration::from_millis(5)),
                Err(_) => return Err(LOST.into()),
            }
        }
    }
    fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value, String> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let mut msg = self.receive()?;
            if let Some(method) = msg["method"].as_str() {
                if msg.get("id").is_some() {
                    let reply = if method == "ping" {
                        json!({"jsonrpc":"2.0","id":msg["id"],"result":{}})
                    } else {
                        json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32601,"message":"Unsupported"}})
                    };
                    self.send(reply)?;
                }
                continue;
            }
            if msg["id"] != id {
                return Err(INVALID.into());
            }
            if msg["error"].is_object() {
                return Err(REFUSED.into());
            }
            if !msg["result"].is_object() {
                return Err(INVALID.into());
            }
            return Ok(msg["result"].take());
        }
    }
    fn tools(&mut self) -> Result<Value, String> {
        let mut params = json!({});
        let mut tools = Vec::new();
        for id in 2..=11 {
            let result = self.request(id, "tools/list", params)?;
            for t in result["tools"].as_array().ok_or(INVALID)? {
                if !t["name"].as_str().is_some_and(valid_name) || !t["inputSchema"].is_object() {
                    return Err(INVALID.into());
                }
                tools.push(json!({"name":t["name"],"description":t["description"],"inputSchema":t["inputSchema"]}));
            }
            match result["nextCursor"].as_str() {
                Some(c) if !c.is_empty() => params = json!({"cursor":c}),
                _ => return Ok(json!({"tools":tools})),
            }
        }
        Err("Too many MCP tool pages.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        _dir: tempfile::TempDir,
        config: PathBuf,
        launched: PathBuf,
        exe: PathBuf,
        approved: String,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("stdio-fixture");
            let config = dir.path().join("config");
            let launched = dir.path().join("launched");
            fs::write(
                &exe,
                r#"#!/usr/bin/env python3
import json,sys,os
open(os.environ["MARKER"],"w").close()
assert os.path.samefile(os.environ["HOME"], os.getcwd())
def receive(method):
    packet = json.loads(sys.stdin.readline())
    assert packet["method"] == method
    return packet
def send(i,result):
    print(json.dumps({"jsonrpc":"2.0","id":i,"result":result}),flush=True)
receive("initialize")
send(1,{"protocolVersion":"2025-11-25","capabilities":{"tools":{}}})
receive("notifications/initialized")
msg = json.loads(sys.stdin.readline())
assert msg["id"] == 2
if msg["method"]=="tools/list":
    send(2,{"tools":[{"name":"example","inputSchema":{"type":"object"}}],"nextCursor":"next"})
    assert receive("tools/list")["params"]["cursor"]=="next"
    send(3,{"tools":[{"name":"example2","inputSchema":{"type":"object"}}]})
else:
    assert msg["method"]=="tools/call"
    name = msg["params"]["name"]
    if name=="hang": sys.stdin.readline()
    if name=="lost": sys.exit(3)
    if name=="fail":
        send(2,{"isError":True,"content":[{"type":"text","text":os.environ["TOKEN"]}]})
    else:
        assert msg["params"]["arguments"]=={"x":"exact"}
        send(2,{"content":[{"type":"text","text":"ack "+os.environ["TOKEN"]}]})
"#,
            )
            .unwrap();
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
            let entry = json!({"command":exe,"type":"stdio","env":{"TOKEN":"private-value","MARKER":launched}});
            fs::write(&config, json!({"mcpServers":{"test":entry}}).to_string()).unwrap();
            let approved = server(&config, "test").unwrap().fingerprint;
            Self {
                _dir: dir,
                config,
                launched,
                exe,
                approved,
            }
        }
        fn call(&self, tool: &str, cancel: bool) -> Result<String, String> {
            let args = if tool.is_empty() {
                json!({})
            } else {
                json!({"x":"exact"})
            };
            run(
                &self.config,
                "test",
                &self.approved,
                tool,
                &args,
                &AtomicBool::new(cancel),
                if tool == "hang" {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(5)
                },
            )
        }
    }

    #[test]
    fn inspection_does_not_launch_and_stale_or_cancelled_requests_are_rejected() {
        let sample = Fixture::new();
        assert!(!sample.launched.exists());
        assert!(sample.call("example", true).is_err());
        assert!(sample.call("bad name", false).is_err());
        let original = fs::read_to_string(&sample.config).unwrap();
        fs::write(&sample.config, original.replace("private-value", "changed")).unwrap();
        assert!(
            sample
                .call("example", false)
                .unwrap_err()
                .contains("changed")
        );
        fs::write(&sample.config, original).unwrap();
        fs::write(&sample.exe, "changed executable").unwrap();
        assert!(
            sample
                .call("example", false)
                .unwrap_err()
                .contains("changed")
        );
        assert!(!sample.launched.exists());
    }

    #[test]
    fn remote_servers_and_shell_interpreters_are_not_supported() {
        let sample = Fixture::new();
        for entry in [
            json!({"type":"http","url":"https://example.test"}),
            json!({"command":"/bin/sh","args":["-c","exit"]}),
        ] {
            fs::write(
                &sample.config,
                json!({"mcpServers":{"test":entry}}).to_string(),
            )
            .unwrap();
            assert!(server(&sample.config, "test").is_err());
        }
    }

    #[test]
    fn stdio_negotiation_paging_exact_arguments_and_secret_filtering() {
        let sample = Fixture::new();
        let list = sample.call("", false).unwrap();
        assert!(list.contains("example2"));
        let reply = sample.call("example", false).unwrap();
        assert!(reply.contains("ack"));
        assert!(!reply.contains("private-value"));
        let error = sample.call("fail", false).unwrap_err();
        assert!(!error.starts_with("Unknown:"));
        assert!(!error.contains("private-value"));
    }

    #[test]
    fn timeout_and_lost_reply_are_uncertain() {
        let sample = Fixture::new();
        for tool in ["lost", "hang"] {
            let start = Instant::now();
            assert!(
                sample
                    .call(tool, false)
                    .unwrap_err()
                    .starts_with("Unknown:")
            );
            assert!(start.elapsed() < Duration::from_secs(5));
        }
    }
}
