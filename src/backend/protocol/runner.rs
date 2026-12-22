//! The desktop re-execs itself for bundled bridges. The SDK still owns
//! the journal and outbox. Provider secrets live outside the state folder.
use super::*;
use armageddon_bridge::sdk::{Bridge, Env, FileSecrets, Sdk, SecretStore};
use rustix::process::{Signal, getpid, kill_process};
use std::{collections::BTreeMap, io, path::Path, process::ExitCode};

pub(super) struct Keyring(pub(super) String);
impl Keyring {
    fn entry(&self) -> io::Result<bridges::Entry> {
        bridges::entry(PROVIDER_SERVICE, &self.0).map_err(|_| locked())
    }
}
pub(crate) const PROVIDER_SERVICE: &str = "dev.armageddon.provider.v1";
fn locked() -> io::Error {
    io::Error::other("Unlock the OS credential store")
}
impl SecretStore for Keyring {
    fn all(&self) -> io::Result<BTreeMap<String, p::Secret>> {
        match self.entry()?.get_password() {
            Ok(text) => serde_json::from_str(&Zeroizing::new(text)).map_err(|_| locked()),
            Err(keyring::Error::NoEntry) => Ok(BTreeMap::new()),
            Err(_) => Err(locked()),
        }
    }
    fn apply(&self, changes: &BTreeMap<String, Option<p::Secret>>) -> io::Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let mut data = self.all()?;
        for (key, val) in changes {
            if let Some(v) = val {
                data.insert(key.clone(), v.clone());
            } else {
                data.remove(key);
            }
        }
        let json = Zeroizing::new(serde_json::to_string(&data).map_err(|_| locked())?);
        self.entry()?.set_password(&json).map_err(|_| locked())
    }
}
// Tells a built-in bridge that its input is a pipe the app holds. A pipe closes with the app,
// however that ends.
const ATTACHED: &str = "ARMAGEDDON_ATTACHED";
fn end_with_the_app() {
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
    let _ = kill_process(getpid(), Signal::TERM);
}
/// v0.3.0 kept provider secrets in a file in the state folder. Moves them into
/// the keyring. A file that can't be read stays, and the bridge asks for them.
pub(super) fn adopt(dir: &Path, store: &impl SecretStore) -> io::Result<()> {
    let path = dir.join("secrets.json");
    if !path.is_file() {
        return Ok(());
    }
    let Ok(old) = FileSecrets::new(dir).all() else {
        return Ok(());
    };
    let known = store.all()?;
    let new: BTreeMap<_, _> = old
        .into_iter()
        .filter(|(name, _)| !known.contains_key(name))
        .map(|(name, secret)| (name, Some(secret)))
        .collect();
    store.apply(&new)?;
    let saved = store.all()?;
    if new
        .iter()
        .any(|(name, secret)| saved.get(name) != secret.as_ref())
    {
        return Err(locked());
    }
    std::fs::remove_file(path)
}
async fn run<B: Bridge>(b: B) -> ExitCode {
    let Ok(env) = Env::from_process() else {
        return ExitCode::from(78);
    };
    if std::env::var_os(ATTACHED).is_some() {
        thread::spawn(end_with_the_app);
    }
    let store = Keyring(env.bridge_id.to_string());
    if adopt(&env.state_dir, &store).is_err() {
        // Unlike a wrong configuration, this is tried again.
        return ExitCode::FAILURE;
    }
    Sdk::new(b, env).secret_store(store).run().await
}
pub(crate) fn run_builtin() -> io::Result<ExitCode> {
    let mut args = std::env::args().skip(2);
    if args.next().as_deref() != Some("run") {
        return Ok(ExitCode::from(78));
    }
    run_provider(args.next().as_deref())
}

fn run_provider(name: Option<&str>) -> io::Result<ExitCode> {
    let rt = runtime()?;
    Ok(match name {
        Some("gitlab") => rt.block_on(run(gitlab_bridge::GitLabBridge::new())),
        Some("jira") => rt.block_on(run(jira_bridge::JiraBridge::new())),
        Some("slack") => rt.block_on(run(slack_bridge::SlackBridge::new())),
        Some("sentry") => rt.block_on(run(sentry_bridge::SentryBridge::new())),
        Some("splunk") => rt.block_on(run(splunk_bridge::SplunkBridge::new())),
        _ => ExitCode::from(78),
    })
}

pub(super) fn launch(
    c: &Connection,
    dir: &std::path::Path,
    port: u16,
    token: &str,
) -> io::Result<Option<Child>> {
    use std::{
        fs::DirBuilder,
        os::unix::{fs::DirBuilderExt, process::CommandExt},
        process::{Command, Stdio},
    };
    let mut cmd = match c.wire.as_ref().map(|w| w.mode) {
        Some(BridgeMode::Builtin(source)) => {
            let mut cmd = Command::new(std::env::current_exe()?);
            #[cfg(not(test))]
            cmd.args(["bridge", "run", &source.name().to_lowercase()]);
            #[cfg(test)]
            cmd.args([
                "--exact",
                "backend::protocol::runner::builtin_child",
                "--",
                &source.name().to_lowercase(),
            ]);
            cmd
        }
        Some(BridgeMode::Command) => {
            let mut args = command(&c.address).map_err(io::Error::other)?.into_iter();
            let mut cmd = Command::new(
                args.next()
                    .ok_or_else(|| io::Error::other("Missing path"))?,
            );
            cmd.args(args);
            cmd
        }
        _ => return Ok(None),
    };
    p::BridgeId::try_from(c.credential.as_str()).map_err(io::Error::other)?;
    p::BridgeId::try_from(c.folder()).map_err(io::Error::other)?;
    let path = dir.join(c.folder());
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    if path.is_symlink() || dir.is_symlink() {
        return Err(io::Error::other("Linked bridge folder"));
    }
    cmd.env_clear();
    for name in [
        "HOME",
        "PATH",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    if matches!(
        c.wire.as_ref().map(|w| w.mode),
        Some(BridgeMode::Builtin(Source::Slack))
    ) && let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty())
    {
        if !std::path::Path::new(&dir).is_absolute() {
            return Err(io::Error::other("Invalid Claude profile path"));
        }
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
    let mut cwd = path.as_path();
    if let Some(v03) = c.wire.as_ref().and_then(|w| w.v03.as_ref()) {
        for (name, value) in &v03.env {
            cmd.env(name, value.as_deref().unwrap_or_default());
        }
        cwd = v03.cwd.as_ref().map_or(cwd, Path::new);
    }
    let mut input = Stdio::null();
    if let Some(BridgeMode::Builtin(_)) = c.wire.as_ref().map(|w| w.mode) {
        cmd.env(ATTACHED, "1");
        input = Stdio::piped();
    }
    cmd.process_group(0)
        .current_dir(cwd)
        .env("ARMAGEDDON_URL", format!("http://127.0.0.1:{port}"))
        .env("ARMAGEDDON_BRIDGE_ID", &c.credential)
        .env("ARMAGEDDON_PROTOCOL", "1")
        .env("ARMAGEDDON_TOKEN", token)
        .env("ARMAGEDDON_STATE_DIR", &path)
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(Some)
}
pub(super) fn command(value: &str) -> Result<Vec<String>, String> {
    shlex::split(value)
        .filter(|a| {
            a.first()
                .is_some_and(|s| std::path::Path::new(s).is_absolute())
        })
        .ok_or_else(|| "Enter an absolute executable path and optional arguments.".into())
}

#[test]
fn builtin_child() {
    if std::env::var_os("ARMAGEDDON_BRIDGE_ID").is_some() {
        assert_eq!(
            run_provider(std::env::args().next_back().as_deref()).unwrap(),
            ExitCode::SUCCESS
        );
    }
}
