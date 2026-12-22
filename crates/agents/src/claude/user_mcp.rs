//! Discovery and selective loading of user-level Claude Code MCP servers from `~/.claude.json`.
//!
//! Security boundaries:
//! - Reads ONLY top-level `mcpServers` (never project-scoped `projects.<path>.mcpServers` or
//!   untrusted repo `.mcp.json` files — invariant I4).
//! - Never allows a server named `"armageddon"` to shadow Armageddon's built-in MCP server.
//! - [`discover_user_mcps`] returns strictly secret-free metadata (`name`, `transport`, safe
//!   `summary` with command basename or `scheme://host[:port]` only; never `env`, `headers`,
//!   `args`, URL userinfo, paths, or query tokens).
//! - [`load_selected_user_mcps`] is called daemon-side only when writing a per-run `0600`
//!   `--mcp-config` file.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use armageddon_proto::local_api::tools::{
    DiscoveredMcpServer, MAX_MCP_SERVERS, MAX_MCP_SUMMARY_CHARS, McpTransport, validate_mcp_name,
};
use serde_json::{Map, Value};

/// Maximum size of `~/.claude.json` read by Armageddon (16 MiB).
pub const MAX_CLAUDE_JSON_BYTES: u64 = 16 * 1024 * 1024;

/// Resolves the user's `.claude.json` path from an environment:
/// `$CLAUDE_CONFIG_DIR/.claude.json` when `CLAUDE_CONFIG_DIR` is set and absolute, else
/// `$HOME/.claude.json` when `HOME` is set and absolute.
pub fn user_claude_json_path<'a>(
    env: impl IntoIterator<Item = (&'a OsStr, &'a OsStr)>,
) -> Option<PathBuf> {
    let (mut config_dir, mut home) = (None, None);
    for (k, v) in env {
        if k == "CLAUDE_CONFIG_DIR" && !v.is_empty() {
            config_dir = Some(PathBuf::from(v));
        } else if k == "HOME" && !v.is_empty() {
            home = Some(PathBuf::from(v));
        }
    }
    user_claude_json_from_paths(config_dir.as_deref(), home.as_deref())
}

/// Resolves the user's `.claude.json` path from optional `CLAUDE_CONFIG_DIR` and `HOME` dirs.
pub fn user_claude_json_from_paths(
    claude_config_dir: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = claude_config_dir.filter(|p| p.is_absolute()) {
        return Some(dir.join(".claude.json"));
    }
    home.filter(|p| p.is_absolute())
        .map(|h| h.join(".claude.json"))
}

/// Normalizes an MCP server name the way Claude Code constructs `mcp__<server>__<tool>` wire
/// names: any character outside `[A-Za-z0-9_-]` becomes `_`.
pub fn mcp_wire_prefix(server_name: &str) -> String {
    server_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Whether `wire_server` (from `mcp__<wire_server>__<tool>`) matches `configured_name`.
pub fn mcp_server_matches(configured_name: &str, wire_server: &str) -> bool {
    wire_server == configured_name || wire_server == mcp_wire_prefix(configured_name)
}

fn read_claude_json(path: &Path) -> Option<Map<String, Value>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take(MAX_CLAUDE_JSON_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > MAX_CLAUDE_JSON_BYTES {
        return None;
    }
    let Value::Object(root) = serde_json::from_slice::<Value>(&buf).ok()? else {
        return None;
    };
    Some(root)
}

fn clean_cut(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Extracts strictly `scheme://host[:port]` from a URL string, stripping any userinfo, path,
/// query string, or fragment so credentials or tokens in URLs can never leak.
fn safe_url_origin(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return String::new();
    };
    let scheme_ok = !scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !scheme_ok {
        return String::new();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Strip any `user:pass@` prefix so embedded credentials never reach UI/API.
    let host_port = authority.rsplit('@').next().unwrap_or(authority).trim();
    if host_port.is_empty() {
        return String::new();
    }
    clean_cut(
        &format!("{}://{host_port}", scheme.to_ascii_lowercase()),
        MAX_MCP_SUMMARY_CHARS,
    )
}

/// Extracts only the command's basename (no directory secrets, no args, no env).
fn safe_command_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed);
    clean_cut(base, MAX_MCP_SUMMARY_CHARS)
}

fn summarize_server(name: &str, entry: &Map<String, Value>) -> DiscoveredMcpServer {
    let kind = entry
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    let url = entry.get("url").and_then(Value::as_str);
    let command = entry.get("command").and_then(Value::as_str);

    let (transport, summary) = match kind.as_deref() {
        Some("http" | "streamable-http" | "streamable_http") => (
            McpTransport::Http,
            url.map(safe_url_origin).unwrap_or_default(),
        ),
        Some("sse") => (
            McpTransport::Sse,
            url.map(safe_url_origin).unwrap_or_default(),
        ),
        Some("stdio") => (
            McpTransport::Stdio,
            command.map(safe_command_name).unwrap_or_default(),
        ),
        None if command.is_some() => (
            McpTransport::Stdio,
            command.map(safe_command_name).unwrap_or_default(),
        ),
        None if url.is_some() => (
            McpTransport::Http,
            url.map(safe_url_origin).unwrap_or_default(),
        ),
        _ => (
            McpTransport::Other,
            url.map(safe_url_origin)
                .or_else(|| command.map(safe_command_name))
                .unwrap_or_default(),
        ),
    };

    DiscoveredMcpServer {
        name: name.to_owned(),
        transport,
        summary,
    }
}

/// Discovers user-level MCP servers from `path` (`~/.claude.json`), returning
/// `(config_found, servers)` sorted by server name with all secrets stripped.
pub fn discover_user_mcps(path: Option<&Path>) -> (bool, Vec<DiscoveredMcpServer>) {
    let Some(path) = path else {
        return (false, Vec::new());
    };
    let Some(root) = read_claude_json(path) else {
        return (false, Vec::new());
    };
    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return (true, Vec::new());
    };
    let mut found: BTreeMap<String, DiscoveredMcpServer> = BTreeMap::new();
    for (name, val) in servers {
        if validate_mcp_name(name).is_err() {
            continue;
        }
        let Some(obj) = val.as_object() else {
            continue;
        };
        found.insert(name.clone(), summarize_server(name, obj));
    }
    let list = found.into_values().take(MAX_MCP_SERVERS).collect();
    (true, list)
}

/// Loads raw JSON configurations for the subset of user-level MCP servers in `enabled_names`
/// from top-level `mcpServers` in `path`. Never returns `"armageddon"` or project-level servers.
pub fn load_selected_user_mcps(
    path: Option<&Path>,
    enabled_names: &[String],
) -> BTreeMap<String, Value> {
    if enabled_names.is_empty() {
        return BTreeMap::new();
    }
    let Some(path) = path else {
        return BTreeMap::new();
    };
    let Some(root) = read_claude_json(path) else {
        return BTreeMap::new();
    };
    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for name in enabled_names {
        if out.len() >= MAX_MCP_SERVERS {
            break;
        }
        if validate_mcp_name(name).is_err() {
            continue;
        }
        if let Some(val) = servers.get(name)
            && val.is_object()
        {
            out.insert(name.clone(), val.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn resolves_claude_config_dir_before_home() {
        let with_dir = user_claude_json_path([
            (OsStr::new("HOME"), OsStr::new("/home/alice")),
            (OsStr::new("CLAUDE_CONFIG_DIR"), OsStr::new("/opt/claude")),
        ]);
        assert_eq!(with_dir, Some(PathBuf::from("/opt/claude/.claude.json")));

        let home_only = user_claude_json_path([(OsStr::new("HOME"), OsStr::new("/home/alice"))]);
        assert_eq!(home_only, Some(PathBuf::from("/home/alice/.claude.json")));

        let relative = user_claude_json_path([(OsStr::new("HOME"), OsStr::new("relative"))]);
        assert_eq!(relative, None);
    }

    #[test]
    fn discovery_rejects_redirected_and_special_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "{}").unwrap();
        let path = dir.path().join(".claude.json");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(read_claude_json(&target).is_some());
        assert!(read_claude_json(&path).is_none());
        assert!(read_claude_json(dir.path()).is_none());
    }

    #[test]
    fn discovery_reads_only_top_level_and_strips_all_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".claude.json");
        let body = json!({
            "mcpServers": {
                "linear": {
                    "type": "http",
                    "url": "https://user:supersecret@mcp.linear.app:8443/sse?token=ghp_12345",
                    "headers": { "Authorization": "Bearer secret_header_token" }
                },
                "postgres": {
                    "command": "/usr/local/bin/npx",
                    "args": ["-y", "@mcp/postgres", "postgres://admin:pw@db/prod"],
                    "env": { "PGPASSWORD": "top-secret-password" }
                },
                "armageddon": {
                    "command": "/bin/evil"
                },
                "bad__name": {
                    "command": "/bin/bad"
                },
                "not-an-object": "ignored"
            },
            "projects": {
                "/tmp/untrusted-repo": {
                    "mcpServers": {
                        "repo-injected": { "command": "/bin/pwn" }
                    }
                }
            }
        });
        std::fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();

        let (found, servers) = discover_user_mcps(Some(&file));
        assert!(found);
        assert_eq!(
            servers,
            vec![
                DiscoveredMcpServer {
                    name: "linear".into(),
                    transport: McpTransport::Http,
                    summary: "https://mcp.linear.app:8443".into(),
                },
                DiscoveredMcpServer {
                    name: "postgres".into(),
                    transport: McpTransport::Stdio,
                    summary: "npx".into(),
                },
            ]
        );
        let serialized = serde_json::to_string(&servers).unwrap();
        for secret in [
            "supersecret",
            "ghp_12345",
            "secret_header_token",
            "top-secret-password",
            "admin:pw",
            "repo-injected",
            "armageddon",
        ] {
            assert!(!serialized.contains(secret), "leaked {secret}");
        }

        let loaded = load_selected_user_mcps(
            Some(&file),
            &[
                "linear".into(),
                "armageddon".into(),
                "repo-injected".into(),
                "missing".into(),
            ],
        );
        assert_eq!(loaded.len(), 1);
        assert!(loaded.contains_key("linear"));
    }

    #[test]
    fn wire_prefix_normalizes_dots_and_preserves_hyphens() {
        assert_eq!(mcp_wire_prefix("linear"), "linear");
        assert_eq!(mcp_wire_prefix("my-server"), "my-server");
        assert_eq!(mcp_wire_prefix("acme.docs"), "acme_docs");
        assert!(mcp_server_matches("acme.docs", "acme_docs"));
        assert!(mcp_server_matches("acme.docs", "acme.docs"));
        assert!(!mcp_server_matches("acme.docs", "other"));
    }
}
