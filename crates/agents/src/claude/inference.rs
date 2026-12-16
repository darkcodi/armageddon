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
        Ok(LaunchSpec {
            program: self.program.clone(),
            args: argv::inference_args(req, schema)?,
            env: clean_env(self.parent_env.iter().cloned()),
            cwd: req.cwd.clone(),
        })
    }

    async fn call(
        &self,
        req: InferenceRequest,
        schema: Value,
    ) -> Result<Generated<Value>, InferenceError> {
        let launch = self.launch(&req, &schema)?;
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
        let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            if let Some(p) = pgid {
                group::kill(p);
            }
            return Err(InferenceError::Spawn("no pipes to claude".into()));
        };
        let prompt = req.prompt.into_bytes();
        let work = async {
            let write = async {
                // A claude that exits before reading it all is reported by its exit.
                let _ = stdin.write_all(&prompt).await;
                drop(stdin);
            };
            let mut out = Vec::new();
            let mut err = Vec::new();
            let (_, o, e, status) = tokio::join!(
                write,
                stdout.read_to_end(&mut out),
                stderr.read_to_end(&mut err),
                child.wait(),
            );
            let _ = (o, e);
            (out, err, status)
        };
        let (out, err, status) = match tokio::time::timeout(req.timeout, work).await {
            Ok(r) => r,
            Err(_) => {
                if let Some(p) = pgid {
                    group::kill(p);
                }
                let _ = child.wait().await;
                return Err(InferenceError::Timeout(req.timeout));
            }
        };
        if let Some(p) = pgid
            && group::alive(p)
        {
            group::kill(p);
        }
        let code = status.ok().and_then(|s| s.code());
        read_result(&out, &err, code)
    }
}

/// Reads a call's stdout: one JSON `result` object.
fn read_result(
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
        });
    }
    let value = r.structured_output.ok_or(InferenceError::NoOutput)?;
    Ok(Generated {
        value,
        cost_usd: r.cost_usd,
        usage: r.usage,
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

impl Inference for ClaudeInference {
    fn generate_json(
        &self,
        req: InferenceRequest,
        schema: Value,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>> {
        Box::pin(self.call(req, schema))
    }
}
