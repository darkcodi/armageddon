//! `ClaudeInference`: one `claude -p --output-format json --json-schema …` per call
//! (plan §3.5, "Each triage or summarize call").

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command as Process;

use crate::claude::argv::{self, LaunchSpec};
use crate::claude::env::clean_env;
use crate::claude::group;
use crate::claude::wire::{self, Inbound};
use crate::model::AgentEvent;
use crate::runtime::{BoxFuture, Generated, Inference, InferenceError};
use crate::spec::{InferenceRequest, SpecError};

/// How much of stderr an error keeps.
const STDERR_TAIL: usize = 2048;
/// How long `claude --version` may take.
const VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// The most of `--version`'s output read.
const VERSION_BYTES: usize = 4 * 1024;
/// The longest version kept.
const VERSION_CHARS: usize = 100;
/// The most of a call's stdout kept: its one result object, capped as a session caps a
/// line. A result cut short doesn't parse, and the call ends as `Exit`.
const MAX_STDOUT: usize = 32 << 20;
/// The most of a call's stderr kept: its end, where an error is.
const MAX_STDERR: usize = 64 << 10;

#[derive(Debug, Clone)]
pub struct ClaudeInference {
    program: PathBuf,
    parent_env: Vec<(OsString, OsString)>,
}

impl ClaudeInference {
    pub fn new<I>(program: impl Into<PathBuf>, parent_env: I) -> Self
    where
        I: IntoIterator<Item = (OsString, OsString)>,
    {
        Self {
            program: program.into(),
            parent_env: parent_env.into_iter().collect(),
        }
    }

    pub fn launch(&self, req: &InferenceRequest, schema: &Value) -> Result<LaunchSpec, SpecError> {
        Ok(self.command(req, argv::inference_args(req, schema)?))
    }

    fn command(&self, req: &InferenceRequest, args: Vec<String>) -> LaunchSpec {
        LaunchSpec {
            program: self.program.clone(),
            args,
            env: clean_env(self.parent_env.iter().cloned()),
            cwd: req.cwd.clone(),
        }
    }

    async fn call(
        &self,
        req: InferenceRequest,
        launch: LaunchSpec,
    ) -> Result<Generated<Value>, InferenceError> {
        // The version is read for every call: Claude Code updates under a running daemon,
        // and a record must name the one that answered.
        let (raw, version) = tokio::join!(
            run_launch(&launch, req.prompt.into_bytes(), req.timeout),
            self.version(&req.cwd),
        );
        let raw = raw?;
        let mut g = read_result(&raw.stdout, &raw.stderr, raw.code)?;
        g.version = version;
        Ok(g)
    }

    /// `claude --version`, in the call's environment and folder; `None` if it doesn't say
    /// a version. At most [`VERSION_BYTES`] are read: more is no version, and the process
    /// is ended (`kill_on_drop`).
    async fn version(&self, cwd: &std::path::Path) -> Option<String> {
        let mut child = Process::new(&self.program)
            .arg("--version")
            .env_clear()
            .envs(clean_env(self.parent_env.iter().cloned()))
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let mut head = Vec::new();
        let read = async {
            // One byte past the cap tells an output that doesn't stop.
            stdout
                .take(VERSION_BYTES as u64 + 1)
                .read_to_end(&mut head)
                .await
                .ok()?;
            if head.len() > VERSION_BYTES {
                return None;
            }
            child.wait().await.ok()
        };
        let status = tokio::time::timeout(VERSION_TIMEOUT, read).await.ok()??;
        if !status.success() {
            return None;
        }
        version_line(&head)
    }
}

/// The first line of `--version`'s output, if it reads as a version: printable, and at
/// most [`VERSION_CHARS`]. It goes into every triage record.
pub(crate) fn version_line(out: &[u8]) -> Option<String> {
    let line = std::str::from_utf8(out).ok()?.lines().next()?.trim();
    let printable = line
        .chars()
        .all(|c| !c.is_control() && !crate::prompt::is_escaped(c));
    (printable && !line.is_empty() && line.chars().count() <= VERSION_CHARS)
        .then(|| line.to_owned())
}

/// What a call's process gave back, as it came.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RawCall {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: Option<i32>,
}

/// Runs one call's process: the prompt on stdin, both outputs read to the end, the group
/// ended on `timeout`, or at once if the call is dropped part way. Crate-private: the
/// probe runs controls with an edited argv through it.
pub(crate) async fn run_launch(
    launch: &LaunchSpec,
    prompt: Vec<u8>,
    timeout: std::time::Duration,
) -> Result<RawCall, InferenceError> {
    let mut child = Process::new(&launch.program)
        .args(&launch.args)
        .env_clear()
        .envs(launch.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&launch.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(false)
        .spawn()
        .map_err(|e| InferenceError::Spawn(e.to_string()))?;
    let pgid = child.id();
    // Ends the group if this future is dropped mid-call; disarmed once `child.wait()` reaps the
    // leader so a reused PID is never signalled.
    let mut end = group::KillOnDrop(pgid);
    let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(InferenceError::Spawn("no pipes to claude".into()));
    };
    let work = async {
        let write = async {
            // A claude that exits before reading it all is reported by its exit.
            let _ = stdin.write_all(&prompt).await;
            drop(stdin);
        };
        let (_, out, err, status) = tokio::join!(
            write,
            read_capped(&mut stdout, MAX_STDOUT, Keep::Head),
            read_capped(&mut stderr, MAX_STDERR, Keep::Tail),
            child.wait(),
        );
        (out, err, status)
    };
    let (out, err, status) = match tokio::time::timeout(timeout, work).await {
        Ok(r) => {
            if r.2.is_ok() {
                end.0 = None;
            }
            r
        }
        Err(_) => {
            if let Some(p) = end.0.take() {
                group::kill(p);
            }
            let _ = child.wait().await;
            return Err(InferenceError::Timeout(timeout));
        }
    };
    Ok(RawCall {
        stdout: out,
        stderr: err,
        code: status.ok().and_then(|s| s.code()),
    })
}

#[derive(Clone, Copy)]
enum Keep {
    Head,
    Tail,
}

/// Reads `r` to its end, keeping at most `cap` bytes: the first or the last. The rest is
/// read and dropped, so the process never blocks on a full pipe.
async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    r: &mut R,
    cap: usize,
    keep: Keep,
) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let chunk = buf.get(..n).unwrap_or_default();
        match keep {
            Keep::Head => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(chunk.get(..room.min(n)).unwrap_or_default());
            }
            Keep::Tail => {
                kept.extend_from_slice(chunk);
                if kept.len() > 2 * cap {
                    kept.drain(..kept.len() - cap);
                }
            }
        }
    }
    if let Keep::Tail = keep
        && kept.len() > cap
    {
        kept.drain(..kept.len() - cap);
    }
    kept
}

/// Reads a call's stdout: one JSON `result` object.
pub(crate) fn read_result(
    stdout: &[u8],
    stderr: &[u8],
    code: Option<i32>,
) -> Result<Generated<Value>, InferenceError> {
    let text = String::from_utf8_lossy(stdout);
    let result = wire::parse_line(text.trim())
        .into_iter()
        .find_map(|i| match i {
            Inbound::Event(AgentEvent::Result(r)) => Some(r),
            _ => None,
        });
    let Some(r) = result else {
        return Err(InferenceError::Exit {
            code,
            stderr: tail(stderr),
        });
    };
    if r.is_error {
        return Err(InferenceError::Failed {
            subtype: r.subtype,
            errors: r.errors,
            cost_usd: r.cost_usd,
        });
    }
    let value = r.structured_output.ok_or(InferenceError::NoOutput {
        cost_usd: r.cost_usd,
    })?;
    Ok(Generated {
        value,
        cost_usd: r.cost_usd,
        usage: r.usage,
        // Every model the call used: Claude Code may use more than the one asked for.
        model: (!r.models.is_empty()).then(|| r.models.join(", ")),
        version: None,
    })
}

fn tail(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let s = s.trim();
    let start = s.len().saturating_sub(STDERR_TAIL);
    (start..=s.len())
        .find_map(|i| s.get(i..))
        .unwrap_or_default()
        .to_owned()
}

/// Before decoding into Value can erase duplicates, require a single
/// successful envelope and typed selection. Other callers retain the
/// ordinary inference decoder, including its exit and version behavior.
fn commitment_result(raw: RawCall) -> Result<Generated<Value>, InferenceError> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        #[serde(rename = "type")]
        kind: String,
        subtype: String,
        is_error: bool,
        #[serde(default)]
        errors: Vec<serde::de::IgnoredAny>,
        #[serde(default)]
        permission_denials: Vec<serde::de::IgnoredAny>,
        startup_failure_reason: Option<serde::de::IgnoredAny>,
        total_cost_usd: Option<f64>,
        #[serde(rename = "structured_output")]
        _answer: crate::playbook::commitments::Answer,
    }
    // A bounded selection plus the ordinary Claude result fields. Refuse
    // before parsing anything close to the shared driver's truncation cap.
    if raw.stdout.len() > 256 * 1024 {
        return Err(InferenceError::NoOutput { cost_usd: None });
    }
    let clean = raw.code == Some(0)
        && serde_json::from_slice::<Envelope>(&raw.stdout).is_ok_and(|v| {
            v.kind == "result"
                && v.subtype == "success"
                && !v.is_error
                && v.errors.is_empty()
                && v.permission_denials.is_empty()
                && v.startup_failure_reason.is_none()
                && v.total_cost_usd.is_none_or(|usd| usd >= 0.0)
        });
    let generated = read_result(&raw.stdout, &[], raw.code)?;
    if !clean {
        return Err(InferenceError::NoOutput {
            cost_usd: generated.cost_usd,
        });
    }
    Ok(generated)
}

impl Inference for ClaudeInference {
    fn admitted_commitments(
        &self,
        admitted: crate::playbook::commitments::AdmittedCommitments,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>> {
        Box::pin(async move {
            let (req, schema) = admitted.into_parts();
            let launch = self.launch(&req, &schema)?;
            commitment_result(run_launch(&launch, req.prompt.into_bytes(), req.timeout).await?)
        })
    }

    fn generate_json(
        &self,
        req: InferenceRequest,
        schema: Value,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>> {
        Box::pin(async move {
            let launch = self.launch(&req, &schema)?;
            self.call(req, launch).await
        })
    }

    fn admitted_redraft(
        &self,
        admitted: crate::playbook::reply::AdmittedRedraft,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>> {
        Box::pin(async move {
            let (req, args) = argv::redraft_args(admitted)?;
            let launch = self.command(&req, args);
            self.call(req, launch).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_are_capped_but_drained_to_the_end() {
        let mut big = tokio::io::repeat(b'x').take(1_000_000);
        let head = read_capped(&mut big, 1000, Keep::Head).await;
        assert_eq!(head.len(), 1000);
        // Read to the end, so the writer never blocks.
        assert_eq!(big.read(&mut [0u8; 8]).await.unwrap(), 0);
        let mut chatty = (&b"FIRST"[..])
            .chain(tokio::io::repeat(b'x').take(1_000_000))
            .chain(&b"LAST"[..]);
        let tail = read_capped(&mut chatty, 1000, Keep::Tail).await;
        assert_eq!(tail.len(), 1000);
        assert!(tail.ends_with(b"LAST"));
        let mut small = &b"all of it"[..];
        assert_eq!(
            read_capped(&mut small, 1000, Keep::Tail).await,
            b"all of it"
        );
    }

    #[test]
    fn a_version_is_one_short_printable_line() {
        let ok = |b: &[u8]| version_line(b);
        assert_eq!(
            ok(b"2.1.348 (Claude Code)\n").as_deref(),
            Some("2.1.348 (Claude Code)")
        );
        assert_eq!(ok(b"  9.9.9  \nmore\n").as_deref(), Some("9.9.9"));
        assert_eq!(ok(&[b'9'; 100]).map(|v| v.len()), Some(100));
        assert_eq!(ok(&[b'9'; 101]), None);
        assert_eq!(ok("9.9\u{202e}9".as_bytes()), None);
        assert_eq!(ok(b"9.9\x1b[2J"), None);
        assert_eq!(ok(b"\xff\xfe"), None);
        assert_eq!(ok(b""), None);
        assert_eq!(ok(b"\n9.9.9"), None);
    }

    #[tokio::test]
    async fn normal_exit_disarms_kill_on_drop_without_signalling_process_group() {
        use std::os::unix::fs::PermissionsExt as _;

        struct PidGuard(u32);
        impl Drop for PidGuard {
            fn drop(&mut self) {
                let _ = std::process::Command::new("kill")
                    .args(["-9", &self.0.to_string()])
                    .status();
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let script = dir.path().join("spawn-and-exit.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 30 </dev/null >/dev/null 2>&1 &\necho $! > '{}'\nexit 0\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();

        let launch = LaunchSpec {
            program: script,
            args: Vec::new(),
            env: vec![(
                std::ffi::OsString::from("PATH"),
                std::ffi::OsString::from("/usr/bin:/bin"),
            )],
            cwd: dir.path().to_path_buf(),
        };
        let raw = run_launch(&launch, Vec::new(), std::time::Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(raw.code, Some(0));

        let pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _guard = PidGuard(pid);
        // Without disarming KillOnDrop after child.wait(), group::kill(pgid) would have killed
        // this same-process-group sleep process on drop.
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success();
        assert!(alive, "KillOnDrop must not signal -pgid after normal wait");
    }
}
