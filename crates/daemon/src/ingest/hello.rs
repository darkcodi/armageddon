//! What the daemon checks in a hello beyond proto's [`Hello::check`] (SPEC §8.1): that every
//! schema compiles through [`crate::schema::compile`] (self-contained, draft 2020-12, patterns in
//! linear time), and that a URL-mode bridge announces the address it was registered at.

use std::collections::HashMap;
use std::sync::Arc;

use armageddon_core::store::Mode;
use armageddon_proto::hello::{Warning, WarningCode};
use armageddon_proto::ids::LoopbackUrl;
use armageddon_proto::limits::MAX_HELLO_SCHEMA_BYTES;
use armageddon_proto::vocab::{ActionKind, RequestKind};
use armageddon_proto::{Hello, Problem};

use crate::schema::{self, Compiled};

/// A hello's vendor request kinds' schemas, compiled once when it is accepted (SPEC §13.4).
#[derive(Clone, Default)]
pub struct Schemas {
    pub params: HashMap<RequestKind, Arc<Compiled>>,
    pub results: HashMap<RequestKind, Arc<Compiled>>,
    /// Each vendor action kind's `payload_schema` (SPEC §15.4 makes it required).
    pub payloads: HashMap<ActionKind, Arc<Compiled>>,
}

impl std::fmt::Debug for Schemas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schemas")
            .field("params", &self.params.keys().collect::<Vec<_>>())
            .field("results", &self.results.keys().collect::<Vec<_>>())
            .field("payloads", &self.payloads.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// The TCP port of a validated [`LoopbackUrl`]: its explicit `:port`, or HTTP's default `80`.
pub(crate) fn loopback_port(url: &LoopbackUrl) -> u16 {
    let rest = url.as_str().strip_prefix("http://").unwrap_or(url.as_str());
    let after_host = ["127.0.0.1", "[::1]", "localhost"]
        .into_iter()
        .find_map(|host| rest.strip_prefix(host))
        .unwrap_or(rest);
    if let Some(port_and_path) = after_host.strip_prefix(':') {
        let port_str = port_and_path.split('/').next().unwrap_or("");
        if let Ok(port) = port_str.parse::<u16>() {
            return port;
        }
    }
    80
}

/// Checks `hello` for `422 invalid_hello`: proto's own checks, the registered address, and every
/// schema. Gives the vendor kinds' compiled schemas, or every problem found. Compiling is CPU
/// work, so this runs on a blocking thread.
pub fn check(hello: &Hello, registered: &Mode) -> Result<Schemas, Vec<Problem>> {
    check_for_port(hello, registered, None)
}

/// As [`check`], also refusing a command bridge's `base_url` that points at the daemon's own
/// ingest port (`daemon_port`).
pub fn check_for_port(
    hello: &Hello,
    registered: &Mode,
    daemon_port: Option<u16>,
) -> Result<Schemas, Vec<Problem>> {
    let mut problems = hello.check();
    match registered {
        Mode::Url(url) if url.endpoint("") != hello.base_url.endpoint("") => {
            problems.push(Problem::new(
                "base_url",
                format!(
                    "this bridge is registered at {}; announce that address, or change the \
                     bridge's registration",
                    url.as_str()
                ),
            ));
        }
        Mode::Command(_) | Mode::Builtin(_)
            if daemon_port.is_some_and(|p| loopback_port(&hello.base_url) == p) =>
        {
            problems.push(Problem::new(
                "base_url",
                "base_url must not point at the daemon's own port",
            ));
        }
        _ => {}
    }
    // Compiling takes up to about 175 times a schema's size in memory: schemas over SPEC §8.1's
    // bound, which `Hello::check` names, are refused before any is compiled.
    if hello.schema_bytes() > MAX_HELLO_SCHEMA_BYTES {
        return Err(problems);
    }
    let mut compiled = HashMap::new();
    // One hello's patterns are built once, within one budget (`schema::pattern`); after one is
    // refused, nothing more is built and the hello is refused at it.
    let patterns = schema::Patterns::new();
    for (path, schema) in hello.schemas() {
        if patterns.stopped() {
            break;
        }
        match schema::compile_with(schema, &patterns) {
            Ok(schema) => {
                compiled.insert(path, Arc::new(schema));
            }
            Err(e) => problems.push(Problem::new(e.path_below(&path), e.message)),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let mut out = Schemas::default();
    for (i, action) in hello.action_kinds.iter().enumerate() {
        if action.kind.standard().is_some() {
            continue;
        }
        if let Some(v) = compiled.get(&format!("action_kinds[{i}].payload_schema")) {
            out.payloads.insert(action.kind.clone(), v.clone());
        }
    }
    for (i, request) in hello.request_kinds.iter().enumerate() {
        if request.kind.standard().is_some() {
            continue;
        }
        if let Some(v) = compiled.get(&format!("request_kinds[{i}].params_schema")) {
            out.params.insert(request.kind.clone(), v.clone());
        }
        if let Some(v) = compiled.get(&format!("request_kinds[{i}].result_schema")) {
            out.results.insert(request.kind.clone(), v.clone());
        }
    }
    Ok(out)
}

/// `unknown_event_kind` for each declared event kind SPEC §15.1 doesn't list, vendor kinds
/// included: events of it are stored but not interpreted.
pub fn warnings(hello: &Hello) -> Vec<Warning> {
    hello
        .event_kinds
        .iter()
        .filter(|kind| kind.standard().is_none())
        .map(|kind| Warning {
            code: WarningCode::UnknownEventKind,
            message: format!(
                "{kind} is not a known kind; events of it are stored but not interpreted"
            ),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use armageddon_proto::ids::LoopbackUrl;
    use serde_json::{Value, json};

    use super::*;

    /// A hello whose schemas come to `bytes` exactly, one of them with a pattern that needs
    /// backtracking (refused when it is compiled).
    fn hello(bytes: usize) -> Hello {
        let settings = json!({"type": "object", "properties": {
            "handle": {"type": "string", "pattern": "^(?=.*[a-z])\\w+$"}}});
        let empty = json!({"type": "object", "title": ""});
        let size = |v: &Value| serde_json::to_vec(v).unwrap().len();
        let pad = bytes - size(&settings) - size(&empty);
        serde_json::from_value(json!({
            "protocol": "1.0",
            "bridge": {"name": "Test", "version": "0.1.0"},
            "base_url": "http://127.0.0.1:47900",
            "system": "slack",
            "state": "ok",
            "scopes": [],
            "event_kinds": [],
            "action_kinds": [
                {"kind": "test.echo", "label": "Test"},
                {"kind": "x.slack.huddle", "label": "H",
                 "payload_schema": {"type": "object", "title": "x".repeat(pad)}}
            ],
            "request_kinds": [{"kind": "test.ping"}],
            "settings_schema": settings
        }))
        .unwrap()
    }

    fn paths(hello: &Hello) -> Vec<String> {
        let mode = Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap());
        check(hello, &mode)
            .err()
            .unwrap()
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    #[test]
    fn schemas_over_the_bound_are_refused_before_any_is_compiled() {
        let at = hello(MAX_HELLO_SCHEMA_BYTES);
        assert_eq!(at.schema_bytes(), MAX_HELLO_SCHEMA_BYTES);
        // At the bound, each schema is compiled, and the pattern is refused at its place.
        assert_eq!(paths(&at), ["settings_schema.properties.handle.pattern"]);
        // Past it, nothing is compiled: only the size is named.
        let past = hello(MAX_HELLO_SCHEMA_BYTES + 1);
        assert_eq!(paths(&past), ["action_kinds[1].payload_schema"]);
    }

    #[test]
    fn loopback_port_parses_explicit_and_default_ports() {
        for (raw, want) in [
            ("http://127.0.0.1:47821", 47821),
            ("http://[::1]:47821/v1", 47821),
            ("http://localhost:8080/bridge", 8080),
            ("http://127.0.0.1", 80),
            ("http://[::1]/path", 80),
            ("http://localhost", 80),
        ] {
            let url = LoopbackUrl::try_from(raw).unwrap();
            assert_eq!(loopback_port(&url), want, "{raw}");
        }
    }

    #[test]
    fn command_hello_pointing_at_daemon_port_is_refused() {
        let mode = Mode::Command(armageddon_core::store::CommandSpec {
            program: "/bin/true".into(),
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: None,
        });
        let make = |base_url: &str| -> Hello {
            serde_json::from_value(json!({
                "protocol": "1.0",
                "bridge": {"name": "Test", "version": "0.1.0"},
                "base_url": base_url,
                "system": "slack",
                "state": "ok",
                "scopes": [],
                "event_kinds": [],
                "action_kinds": [{"kind": "test.echo", "label": "Test"}],
                "request_kinds": [{"kind": "test.ping"}],
            }))
            .unwrap()
        };
        for self_url in [
            "http://127.0.0.1:47821",
            "http://[::1]:47821",
            "http://localhost:47821/sub",
        ] {
            let err = check_for_port(&make(self_url), &mode, Some(47821)).unwrap_err();
            assert_eq!(err.len(), 1, "{self_url}: {err:?}");
            assert_eq!(err[0].path, "base_url", "{self_url}");
        }
        assert!(check_for_port(&make("http://127.0.0.1:47822"), &mode, Some(47821)).is_ok());
    }
}
