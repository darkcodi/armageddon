//! What the daemon answers itself, before the person's rules and before the person, and the
//! hook's judge that every allow passes through.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::ids::BridgeId;
use armageddon_proto::local_api::autonomy::RequestLevel;
use armageddon_proto::vocab::RequestKind;
use serde_json::{Value, json};

use super::RunFacts;
use super::facts::{Cut, Facts, SHORT};
use super::rule::bridge_request;
use crate::mcp::dynamic::{DynamicToolKind, DynamicToolSpec};
use crate::mcp::hook::{self, Class, Fence, Verdict};
use crate::model::{McpTool, PermissionAnswer, PermissionRequest, Role};
use crate::roles::CODER;

/// What the model is told of a `bridge_request` whose input isn't the tool's arguments.
pub const UNREADABLE_BRIDGE: &str = "bridge_request's input doesn't match its schema.";

/// The investigator's requests the daemon allows without asking (plan §3.5): kinds allowed
/// on every bridge, and kinds allowed on one. Which ones is the person's to set; the daemon
/// loads them with the run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreAllowed {
    autonomy: Option<BTreeMap<(BridgeId, RequestKind), RequestLevel>>,
    except: Option<BTreeSet<BridgeId>>,
    everywhere: BTreeSet<RequestKind>,
    on: BTreeSet<(BridgeId, RequestKind)>,
    sensitive: BTreeSet<(BridgeId, RequestKind)>,
    dynamic_reads: BTreeMap<String, (BridgeId, RequestKind, bool)>,
}

impl PreAllowed {
    /// Nothing pre-allowed: every request asks.
    pub fn none() -> Self {
        Self::default()
    }

    /// Settings → Autonomy: every request defaults to Always allow (`RequestLevel::Auto`) unless
    /// explicitly set to `Ask` or `Never`.
    pub fn from_autonomy(levels: BTreeMap<(BridgeId, RequestKind), RequestLevel>) -> Self {
        Self {
            autonomy: Some(levels),
            ..Self::none()
        }
    }

    /// These kinds, on every bridge.
    pub fn kinds(kinds: impl IntoIterator<Item = RequestKind>) -> Self {
        Self {
            autonomy: None,
            except: None,
            everywhere: kinds.into_iter().collect(),
            on: BTreeSet::new(),
            sensitive: BTreeSet::new(),
            dynamic_reads: BTreeMap::new(),
        }
    }

    /// Also this kind, on this bridge.
    pub fn with(mut self, bridge: BridgeId, kind: RequestKind) -> Self {
        self.on.insert((bridge, kind));
        self
    }

    /// Marks `(bridge, kind)` as sensitive (from `Hello`): always asks the person.
    pub fn with_sensitive(mut self, bridge: BridgeId, kind: RequestKind) -> Self {
        self.sensitive.insert((bridge, kind));
        self
    }

    /// Registers dynamic read tools from bridges' `Hello` payloads so permission checks know
    /// their bridge, request kind, and sensitivity.
    pub fn with_dynamic_tools(mut self, tools: &[DynamicToolSpec]) -> Self {
        for spec in tools {
            if let DynamicToolKind::Read(kind) = &spec.kind {
                self.dynamic_reads.insert(
                    spec.rule(),
                    (spec.bridge.clone(), kind.clone(), spec.sensitive),
                );
                if spec.sensitive {
                    self.sensitive.insert((spec.bridge.clone(), kind.clone()));
                }
            }
        }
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

    pub fn is_sensitive(&self, bridge: &BridgeId, kind: &RequestKind) -> bool {
        self.sensitive.contains(&(bridge.clone(), kind.clone()))
    }

    pub fn allows(&self, bridge: &BridgeId, kind: &RequestKind) -> bool {
        if let Some(levels) = &self.autonomy {
            return levels
                .get(&(bridge.clone(), kind.clone()))
                .copied()
                .unwrap_or(RequestLevel::Auto)
                == RequestLevel::Auto;
        }
        if self.is_sensitive(bridge, kind) {
            return false;
        }
        self.except
            .as_ref()
            .is_some_and(|ask| !ask.contains(bridge))
            || self.everywhere.contains(kind)
            || self.on.contains(&(bridge.clone(), kind.clone()))
    }

    /// Whether `(bridge, kind)` is explicitly set to `Never` in Settings → Autonomy.
    pub fn denies(&self, bridge: &BridgeId, kind: &RequestKind) -> bool {
        self.autonomy.as_ref().is_some_and(|levels| {
            levels.get(&(bridge.clone(), kind.clone())) == Some(&RequestLevel::Never)
        })
    }

    /// Whether a dynamic read tool (`mcp__armageddon__bridge_read__*`) may run without asking.
    pub fn allows_dynamic_read(&self, tool_rule: &str) -> bool {
        match self.dynamic_reads.get(tool_rule) {
            Some((bridge, kind, _)) if self.autonomy.is_some() => self.allows(bridge, kind),
            Some((_, _, true)) => false,
            Some((bridge, kind, false)) => self.allows(bridge, kind),
            None => false,
        }
    }

    /// Whether a dynamic read tool (`mcp__armageddon__bridge_read__*`) is denied (`Never`).
    pub fn denies_dynamic_read(&self, tool_rule: &str) -> bool {
        match self.dynamic_reads.get(tool_rule) {
            Some((bridge, kind, _)) => self.denies(bridge, kind),
            None => false,
        }
    }
}

fn valid_dynamic_read_input(input: &Value) -> bool {
    let Some(obj) = input.as_object() else {
        return false;
    };
    let why_ok = obj
        .get("why")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let params_ok = match obj.get("params") {
        None => true,
        Some(v) => v.is_object(),
    };
    why_ok && params_ok
}

/// The daemon's own answer, when it has one:
/// - a tool outside the role is denied: the person is never asked for it;
/// - a `bridge_request` or dynamic bridge read whose input doesn't read as one is denied;
/// - a pre-allowed, non-sensitive `bridge_request` or dynamic bridge read is allowed;
/// - a sensitive bridge read asks the person;
/// - a dynamic bridge proposal tool is allowed (it only creates a proposal for approval);
/// - a call too long to show the person whole is denied ([`Facts::too_long`]).
pub fn answer(
    run: &RunFacts,
    req: &PermissionRequest,
    pre: &PreAllowed,
) -> Option<PermissionAnswer> {
    let tool = req.tool_name.as_str();
    let class = hook::class(tool);
    if !hook::in_role(run.role, tool, class) {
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
            Some(b) if pre.denies(&b.bridge, &b.kind) => {
                return Some(PermissionAnswer::Deny {
                    message: "The person set this request to Never.".into(),
                });
            }
            Some(b) if pre.allows(&b.bridge, &b.kind) => return Some(PermissionAnswer::AllowOnce),
            Some(_) => {}
        }
    }
    if class == Class::DynamicRead {
        if !valid_dynamic_read_input(&req.input) {
            return Some(PermissionAnswer::Deny {
                message: UNREADABLE_BRIDGE.into(),
            });
        }
        if pre.denies_dynamic_read(tool) {
            return Some(PermissionAnswer::Deny {
                message: "The person set this request to Never.".into(),
            });
        }
        if pre.allows_dynamic_read(tool) {
            return Some(PermissionAnswer::AllowOnce);
        }
    }
    if let Some(message) = Facts::of(req).too_long() {
        return Some(PermissionAnswer::Deny { message });
    }
    if class == Class::DynamicPropose {
        return Some(PermissionAnswer::AllowOnce);
    }
    None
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
