//! What the daemon answers itself, before the person's rules and before the person, and the
//! hook's judge that every allow passes through.

use std::collections::BTreeSet;

use armageddon_proto::ids::BridgeId;
use armageddon_proto::vocab::RequestKind;
use serde_json::json;

use super::RunFacts;
use super::facts::{Cut, Facts, SHORT};
use super::rule::bridge_request;
use crate::mcp::hook::{self, Fence, Verdict};
use crate::model::{McpTool, PermissionAnswer, PermissionRequest, Role};
use crate::roles::CODER;

/// What the model is told of a `bridge_request` whose input isn't the tool's arguments.
pub const UNREADABLE_BRIDGE: &str = "bridge_request's input doesn't match its schema.";

/// The investigator's requests the daemon allows without asking (plan §3.5): kinds allowed
/// on every bridge, and kinds allowed on one. Which ones is the person's to set; the daemon
/// loads them with the run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreAllowed {
    except: Option<BTreeSet<BridgeId>>,
    everywhere: BTreeSet<RequestKind>,
    on: BTreeSet<(BridgeId, RequestKind)>,
}

impl PreAllowed {
    /// Nothing pre-allowed: every request asks.
    pub fn none() -> Self {
        Self::default()
    }

    /// These kinds, on every bridge.
    pub fn kinds(kinds: impl IntoIterator<Item = RequestKind>) -> Self {
        Self {
            except: None,
            everywhere: kinds.into_iter().collect(),
            on: BTreeSet::new(),
        }
    }

    /// Also this kind, on this bridge.
    pub fn with(mut self, bridge: BridgeId, kind: RequestKind) -> Self {
        self.on.insert((bridge, kind));
        self
    }

    /// Settings → Agents: an investigator may read any bridge except
    /// those the person chose to be asked about.
    pub fn except(ask: Vec<BridgeId>) -> Self {
        Self {
            except: Some(ask.into_iter().collect()),
            ..Self::none()
        }
    }

    pub fn allows(&self, bridge: &BridgeId, kind: &RequestKind) -> bool {
        self.except
            .as_ref()
            .is_some_and(|ask| !ask.contains(bridge))
            || self.everywhere.contains(kind)
            || self.on.contains(&(bridge.clone(), kind.clone()))
    }
}

/// The daemon's own answer, when it has one:
/// - a tool outside the role is denied: the person is never asked for it;
/// - a `bridge_request` whose input doesn't read as one is denied;
/// - a pre-allowed `bridge_request` is allowed;
/// - a call too long to show the person whole is denied ([`Facts::too_long`]).
pub fn answer(
    run: &RunFacts,
    req: &PermissionRequest,
    pre: &PreAllowed,
) -> Option<PermissionAnswer> {
    let tool = req.tool_name.as_str();
    if !hook::in_role(run.role, tool, hook::class(tool)) {
        return Some(PermissionAnswer::Deny {
            message: format!("This role has no tool {}.", Cut::new(tool, SHORT).text),
        });
    }
    if tool == McpTool::BridgeRequest.rule() {
        match bridge_request(&req.input) {
            None => {
                return Some(PermissionAnswer::Deny {
                    message: UNREADABLE_BRIDGE.into(),
                });
            }
            Some(b) if pre.allows(&b.bridge, &b.kind) => return Some(PermissionAnswer::AllowOnce),
            Some(_) => {}
        }
    }
    Facts::of(req)
        .too_long()
        .map(|message| PermissionAnswer::Deny { message })
}

/// The Coder's answer, with nobody to ask: its turn is unattended, and
/// nothing it does leaves the machine (the sandbox has no network of its
/// own, and a push is the daemon's own proposal later).
/// - whatever [`answer`] denies, with nothing pre-allowed;
/// - whatever the hook's [`fence`] denies: a write outside the worktree,
///   the API socket, `.git`;
/// - anything but the Coder's six tools, whatever asks for it.
///
/// Measured on 2.1.351: every Bash call asks, network or not, in the same
/// shape, so no words here mark a network call. The sandbox's own network
/// namespace holds those.
pub fn unattended(run: &RunFacts, req: &PermissionRequest) -> PermissionAnswer {
    if let Some(deny @ PermissionAnswer::Deny { .. }) = answer(run, req, &PreAllowed::none()) {
        return deny;
    }
    if let Some(message) = fence(run, req) {
        return PermissionAnswer::Deny { message };
    }
    if run.role == Role::Coder && CODER.tools.iter().any(|t| t.name() == req.tool_name) {
        PermissionAnswer::AllowOnce
    } else {
        PermissionAnswer::Deny {
            message: format!(
                "The Coder has no tool {}.",
                Cut::new(&req.tool_name, SHORT).text
            ),
        }
    }
}

/// The hook's judge again, on a call about to be allowed: its words when it denies. Nothing
/// here, a rule or the person, allows what the fence refuses.
pub fn fence(run: &RunFacts, req: &PermissionRequest) -> Option<String> {
    let fence = Fence {
        role: run.role,
        worktree: run.worktree.clone(),
        api_socket: run.api_socket.clone(),
    };
    let call = json!({"tool_name": req.tool_name, "tool_input": req.input});
    match hook::judge(&fence, call.to_string().as_bytes()) {
        Verdict::Deny(words) => Some(words),
        Verdict::Pass => None,
    }
}
