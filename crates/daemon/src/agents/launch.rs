//! Programs come from the installation and absolute paths only. The MCP
//! secret lives in the short-lived config, never the hook or the command line.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::EffectiveTools;
use armageddon_agents::claude::user_mcp::load_selected_user_mcps;
use armageddon_agents::claude::{ClaudeInference, ClaudeRuntime};
use armageddon_agents::governor::{GovernedInference, GovernedRuntime, Governor};
use armageddon_agents::host::{Launch, LaunchFor, Launcher};
use armageddon_agents::mcp::endpoint::{End, Endpoint};
use armageddon_agents::mcp::{Bounds, Server, hook};
use armageddon_agents::runtime::BoxFuture;

use super::Drivers;

fn executable(path: &Path) -> bool {
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn claude(path: &OsStr, home: Option<&Path>, fallbacks: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|p| p.join("claude"))
        .chain(home.map(|p| p.join(".local/bin/claude")))
        .chain(fallbacks.iter().map(PathBuf::from))
        .find(|p| executable(p))
}

pub(super) fn discover() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let fallback: &[&str] = if cfg!(target_os = "macos") {
        &["/opt/homebrew/bin/claude", "/usr/local/bin/claude"]
    } else {
        &[]
    };
    claude(
        &std::env::var_os("PATH").unwrap_or_default(),
        home.as_deref(),
        fallback,
    )
}

pub(super) fn drivers(
    program: PathBuf,
    socket: &Path,
    governor: Governor,
    claude_json: Option<PathBuf>,
) -> Drivers {
    let armctl = std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name("armctl"));
    let root = if cfg!(target_os = "macos") {
        Some(std::env::temp_dir())
    } else {
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
    };
    let dir = root
        .filter(|p| p.is_absolute())
        .or_else(|| socket.parent().map(PathBuf::from))
        .unwrap_or_default()
        .join("arm-mcp");
    let claude =
        ClaudeRuntime::new(&program, std::env::vars_os()).with_grace(Duration::from_secs(2));
    Drivers {
        runtime: Arc::new(GovernedRuntime::new(claude, governor.clone())),
        inference: Arc::new(GovernedInference::new(
            ClaudeInference::new(program, std::env::vars_os()),
            governor,
        )),
        launcher: Arc::new(Endpoints {
            dir,
            armctl,
            socket: socket.to_owned(),
            claude_json,
        }),
    }
}

/// Exercise the real endpoint without program or environment discovery.
#[cfg(feature = "pause-points")]
pub fn test_launcher(dir: PathBuf, armctl: PathBuf, socket: PathBuf) -> Arc<dyn Launcher> {
    Arc::new(Endpoints {
        dir,
        armctl: Some(armctl),
        socket,
        claude_json: None,
    })
}

struct Endpoints {
    dir: PathBuf,
    armctl: Option<PathBuf>,
    socket: PathBuf,
    claude_json: Option<PathBuf>,
}

struct Stop(tokio::task::AbortHandle);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Launcher for Endpoints {
    fn launch(&self, run: LaunchFor) -> BoxFuture<'_, Result<Launch, String>> {
        Box::pin(async move {
            let armctl = self
                .armctl
                .as_deref()
                .filter(|p| executable(p))
                .and_then(Path::to_str)
                .ok_or("no executable armctl beside armageddond")?;
            let initial = EffectiveTools::resolve(
                run.kind,
                run.capability,
                &run.tool_policy,
                &run.active_mcps,
            );
            let extra_mcps =
                load_selected_user_mcps(self.claude_json.as_deref(), &initial.extra_mcp_names());
            let loaded_mcps: Vec<String> = extra_mcps.keys().cloned().collect();
            let effective =
                EffectiveTools::resolve(run.kind, run.capability, &run.tool_policy, &loaded_mcps);
            let hook = hook::command_with_extras(
                armctl,
                run.kind,
                run.capability,
                &run.write_dirs,
                &run.deny_read,
                Some(&self.socket),
                &effective.extra_builtins(),
                &effective.extra_mcp_names(),
            );
            let mut endpoint = Endpoint::bind(&self.dir).map_err(|e| e.to_string())?;
            let parent = endpoint.parent();
            let mcp_config = endpoint
                .write_config_with_extra(armctl, &extra_mcps)
                .map_err(|e| e.to_string())?;
            let server = Server::new(run.tools, run.run, Bounds::default());
            let task = tokio::spawn(endpoint.serve(server));
            let stop = Stop(task.abort_handle());
            Ok(Launch {
                mcp_config,
                hook: Some(hook),
                write_dirs: run.write_dirs,
                deny_read: run.deny_read,
                tool_policy: run.tool_policy,
                active_mcps: loaded_mcps,
                api_socket: Some(self.socket.clone()),
                parent: Some(parent),
                ended: Box::pin(async move { task.await.unwrap_or(End::Closed) }),
                keep: Box::new(stop),
            })
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn lookup_ignores_relative_and_non_executable_entries_and_prefers_path() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("tools with spaces");
        let local = tmp.path().join(".local/bin");
        for p in [&bin, &local] {
            std::fs::create_dir_all(p).unwrap();
            std::fs::write(p.join("claude"), []).unwrap();
        }
        let path = std::env::join_paths([Path::new("."), Path::new(""), &bin]).unwrap();
        let find = || claude(&path, Some(tmp.path()), &[]);
        assert_eq!(find(), None);
        for p in [&local, &bin] {
            std::fs::set_permissions(p.join("claude"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            assert_eq!(find(), Some(p.join("claude")));
        }
        let brew = bin.join("claude");
        assert_eq!(
            claude(OsStr::new("/usr/bin:/bin"), None, &[brew.to_str().unwrap()]),
            Some(brew)
        );
        let mac = Path::new("/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T/arm-mcp");
        assert!(mac.join("0123456789abcdef.sock").as_os_str().len() <= 103);
    }

    #[tokio::test]
    async fn the_hook_and_server_use_the_sibling_and_connecting_removes_the_secret() {
        use armageddon_agents::fake::FakeHost;
        use armageddon_agents::mcp::{
            RunRef,
            endpoint::{SECRET_ENV, parent_of},
        };
        use armageddon_agents::{AgentKind, SessionId, SubagentCapability};
        use serde_json::Value;
        use tokio::io::AsyncWriteExt;
        let dir = tempfile::tempdir().unwrap();
        let armctl = dir.path().join("a path with spaces");
        std::fs::write(&armctl, []).unwrap();
        std::fs::set_permissions(&armctl, std::fs::Permissions::from_mode(0o700)).unwrap();
        let endpoints = Endpoints {
            dir: dir.path().join("m"),
            armctl: Some(armctl.clone()),
            socket: dir.path().join("api.sock"),
            claude_json: None,
        };
        let run = LaunchFor {
            session: "ses_00000000000000000000000001".parse().unwrap(),
            claude: SessionId::random(),
            kind: AgentKind::Lead,
            capability: SubagentCapability::ReadOnly,
            workstream: None,
            cwd: dir.path().to_owned(),
            write_dirs: Vec::new(),
            deny_read: Vec::new(),
            tool_policy: Default::default(),
            active_mcps: Vec::new(),
            resumed: false,
            run: RunRef("test".into()),
            tools: Arc::new(FakeHost::new(AgentKind::Lead, SubagentCapability::ReadOnly)),
        };
        let launch = endpoints.launch(run).await.unwrap();
        let file: Value =
            serde_json::from_slice(&std::fs::read(&launch.mcp_config).unwrap()).unwrap();
        let server = &file["mcpServers"]["armageddon"];
        assert_eq!(server["command"], armctl.to_str().unwrap());
        let secret = server["env"][SECRET_ENV].as_str().unwrap();
        let hook = launch.hook.unwrap().argv;
        assert_eq!(hook.first().unwrap(), armctl.to_str().unwrap());
        assert_eq!(hook.last().unwrap(), endpoints.socket.to_str().unwrap());
        assert!(!hook.join(" ").contains(secret));
        assert!(!server["args"].to_string().contains(secret));
        launch
            .parent
            .unwrap()
            .set(parent_of(std::process::id()).unwrap());
        let mut peer = tokio::net::UnixStream::connect(server["args"][2].as_str().unwrap())
            .await
            .unwrap();
        peer.write_all(format!("{secret}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while launch.mcp_config.exists() {
                tokio::task::yield_now().await;
            }
            drop(peer);
            assert_eq!(launch.ended.await, End::Closed);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn launch_merges_selected_user_mcps_and_passes_hook_extras() {
        use armageddon_agents::fake::FakeHost;
        use armageddon_agents::mcp::RunRef;
        use armageddon_agents::{AgentKind, SessionId, SubagentCapability};
        use armageddon_proto::local_api::tools::{
            BuiltinToolSetting, ConfigurableTool, McpServerSetting, ToolMode, ToolPolicy,
        };
        use serde_json::{Value, json};

        let dir = tempfile::tempdir().unwrap();
        let armctl = dir.path().join("armctl");
        std::fs::write(&armctl, []).unwrap();
        std::fs::set_permissions(&armctl, std::fs::Permissions::from_mode(0o700)).unwrap();
        let claude_json = dir.path().join(".claude.json");
        std::fs::write(
            &claude_json,
            serde_json::to_vec(&json!({
                "mcpServers": {
                    "linear": {
                        "type": "http",
                        "url": "https://mcp.linear.app/sse",
                        "headers": { "Authorization": "Bearer secret-tok" }
                    },
                    "unused": { "command": "npx" }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let endpoints = Endpoints {
            dir: dir.path().join("m"),
            armctl: Some(armctl),
            socket: dir.path().join("api.sock"),
            claude_json: Some(claude_json),
        };
        let run = LaunchFor {
            session: "ses_00000000000000000000000002".parse().unwrap(),
            claude: SessionId::random(),
            kind: AgentKind::Lead,
            capability: SubagentCapability::ReadOnly,
            workstream: None,
            cwd: dir.path().to_owned(),
            write_dirs: Vec::new(),
            deny_read: Vec::new(),
            tool_policy: ToolPolicy {
                builtins: vec![BuiltinToolSetting {
                    tool: ConfigurableTool::Bash,
                    mode: ToolMode::Ask,
                }],
                mcps: vec![McpServerSetting {
                    server: "linear".into(),
                    mode: ToolMode::Allow,
                }],
            },
            active_mcps: vec!["linear".into(), "missing".into()],
            resumed: false,
            run: RunRef("test-extra".into()),
            tools: Arc::new(FakeHost::new(AgentKind::Lead, SubagentCapability::ReadOnly)),
        };
        let launch = endpoints.launch(run).await.unwrap();
        // `missing` wasn't in `.claude.json`, so `active_mcps` narrows to actually loaded `linear`.
        assert_eq!(launch.active_mcps, vec!["linear".to_owned()]);
        let file: Value =
            serde_json::from_slice(&std::fs::read(&launch.mcp_config).unwrap()).unwrap();
        assert!(file["mcpServers"]["armageddon"].is_object());
        assert_eq!(
            file["mcpServers"]["linear"]["headers"]["Authorization"],
            "Bearer secret-tok"
        );
        assert!(file["mcpServers"].get("unused").is_none());

        let hook = launch.hook.unwrap().argv;
        assert!(hook.windows(2).any(|w| w == ["--allow-tool", "Bash"]));
        assert!(hook.windows(2).any(|w| w == ["--allow-mcp", "linear"]));
        assert!(!hook.iter().any(|a| a == "missing"));
    }
}
