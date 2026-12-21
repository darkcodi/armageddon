//! The payload check core asks for (`PayloadCheck`), when a proposal is made or edited: a
//! standard kind's payload by proto's own types (SPEC §15.2), a vendor kind's by the
//! `payload_schema` its bridge's hello declared (§15.4), compiled when the hello was accepted.
//!
//! A vendor kind's problem is at its place in the payload (`payload.n`), its message without
//! the place. The message may quote a part of the payload, cut as the schema's check cuts it:
//! the caller's own, answered only to it.
//!
//! The daemon's own kinds (`git.push`, §15.2) are no bridge's, and none is proposed through
//! this check: a push comes only from `propose_git_push`, by core's own path. Each is refused at
//! `kind` whatever its payload.
//!
//! A vendor kind's schema is known once the daemon holds a hello of its bridge that passes its
//! checks: said since it started, or on record from before and restored at start. Without one
//! (a bridge registered that never said hello, or whose hello on record no longer passes), its
//! payload can't be checked, and the proposal is refused at `payload` with that reason.

use std::sync::Arc;

use armageddon_core::store::PayloadCheck;
use armageddon_proto::local_api::proposals::check_preview_fields;
use armageddon_proto::payloads::StandardPayload;
use armageddon_proto::vocab::ActionKind;
use armageddon_proto::{BridgeId, Problem};
use serde_json::Value;

use crate::links::Links;
use crate::schema;

/// Checks payloads against what the daemon knows of each bridge now.
pub struct Payloads {
    links: Arc<Links>,
}

impl Payloads {
    pub fn new(links: Arc<Links>) -> Arc<Self> {
        Arc::new(Self { links })
    }
}

impl PayloadCheck for Payloads {
    fn check(
        &self,
        bridge: &BridgeId,
        kind: &ActionKind,
        payload: &Value,
    ) -> Result<(), Vec<Problem>> {
        if let Some(local) = kind.local() {
            return Err(vec![Problem::new(
                "kind",
                format!("{local} comes only from propose_git_push"),
            )]);
        }
        if let Some(standard) = kind.standard() {
            check_preview_fields(kind, payload).map_err(|p| vec![p])?;
            return StandardPayload::parse(standard, payload)
                .map(|_| ())
                .map_err(|e| {
                    vec![Problem::new(
                        e.field.unwrap_or_else(|| "payload".to_owned()),
                        // Serde's message can quote the entire value. Only the field
                        // path is safe here, after checking the object's keys above.
                        "invalid value for this standard action",
                    )]
                });
        }
        let Some(known) = self.links.known(bridge) else {
            return Err(vec![Problem::new(
                "payload",
                format!("{bridge} has no hello the daemon accepts: its payload can't be checked"),
            )]);
        };
        let Some(schema) = known.schemas.payloads.get(kind) else {
            return Err(vec![Problem::new(
                "kind",
                format!("{bridge} doesn't declare {kind}"),
            )]);
        };
        match schema::first_problem_at(schema, payload) {
            None => Ok(()),
            Some(problem) => Err(vec![Problem::new(path(&problem.at), problem.message)]),
        }
    }
}

/// A place in the payload as the params' path: `payload`, `payload.n`, `payload[0]`.
fn path(at: &str) -> String {
    match at {
        "" => "payload".to_owned(),
        at if at.starts_with('[') => format!("payload{at}"),
        at => format!("payload.{at}"),
    }
}
