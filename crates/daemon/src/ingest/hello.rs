//! What the daemon checks in a hello beyond proto's [`Hello::check`] (SPEC §8.1): that every
//! schema compiles through [`crate::schema::compile`] (self-contained, draft 2020-12, patterns in
//! linear time), and that a URL-mode bridge announces the address it was registered at.

use std::collections::HashMap;
use std::sync::Arc;

use armageddon_core::store::Mode;
use armageddon_proto::hello::{Warning, WarningCode};
use armageddon_proto::vocab::RequestKind;
use armageddon_proto::{Hello, Problem};
use serde_json::Value;

use crate::schema::{self, Compiled};

/// A hello's vendor request kinds' schemas, compiled once when it is accepted (SPEC §13.4).
#[derive(Clone, Default)]
pub struct Schemas {
    pub params: HashMap<RequestKind, Arc<Compiled>>,
    pub results: HashMap<RequestKind, Arc<Compiled>>,
}

impl std::fmt::Debug for Schemas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schemas")
            .field("params", &self.params.keys().collect::<Vec<_>>())
            .field("results", &self.results.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Checks `hello` for `422 invalid_hello`: proto's own checks, the registered address, and every
/// schema. Gives the vendor request kinds' compiled schemas, or every problem found. Compiling
/// is CPU work, so this runs on a blocking thread.
pub fn check(hello: &Hello, registered: &Mode) -> Result<Schemas, Vec<Problem>> {
    let mut problems = hello.check();
    if let Mode::Url(url) = registered
        && url.endpoint("") != hello.base_url.endpoint("")
    {
        problems.push(Problem::new(
            "base_url",
            format!(
                "this bridge is registered at {}; announce that address, or change the \
                 bridge's registration",
                url.as_str()
            ),
        ));
    }
    let mut compiled = HashMap::new();
    // One hello's patterns are built once, within one budget (`schema::pattern`); after one is
    // refused, nothing more is built and the hello is refused at it.
    let patterns = schema::Patterns::new();
    for (path, schema) in schemas(hello) {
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

/// Every schema a hello carries, with its path.
fn schemas(hello: &Hello) -> Vec<(String, &Value)> {
    let mut out = Vec::new();
    if let Some(schema) = &hello.settings_schema {
        out.push(("settings_schema".to_owned(), schema));
    }
    for (i, action) in hello.action_kinds.iter().enumerate() {
        if let Some(schema) = &action.payload_schema {
            out.push((format!("action_kinds[{i}].payload_schema"), schema));
        }
    }
    for (i, request) in hello.request_kinds.iter().enumerate() {
        if let Some(schema) = &request.params_schema {
            out.push((format!("request_kinds[{i}].params_schema"), schema));
        }
        if let Some(schema) = &request.result_schema {
            out.push((format!("request_kinds[{i}].result_schema"), schema));
        }
    }
    out
}
