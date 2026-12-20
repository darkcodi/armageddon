//! What a proposal rests on, read from its context: the preconditions fixed with each revision
//! (plan §3.4, SPEC §12.4), and the target a card's "where" line names.
//!
//! Preconditions are fixed when a revision is made, from what it was based on, and only those
//! the bridge declares for the kind:
//! - `exists` is `true`;
//! - `not_replied_since` is the time of the message answered, an event of the context;
//! - `ticket_status` is the status of the ticket as the context's object has it;
//! - `change_head_sha` is the head of the change as the context's object has it, or else the
//!   context's diff.
//!
//! **Only the proposal's own bridge says what its target is.** Event ids and refs are unique per
//! bridge (SPEC §6.2), so an event, object or diff another bridge holds stays in the context as
//! context, and never fixes a precondition, names the place or says whom it is about.
//!
//! A declared precondition with nothing in the context to fix it from is refused, at the path
//! that lacks it, naming the precondition: dropping it would send a weaker approval than the
//! bridge offers. A vendor kind gets only `exists`, since nothing says what else it rests on.
//!
//! Pure: no store, no clock.

use std::collections::BTreeSet;

use armageddon_proto::error::Problem;
use armageddon_proto::local_api::Context;
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::requests::ObjectResult;
use armageddon_proto::{
    ActionKind, BridgeId, FieldValue, Location, Precondition, PreconditionName, Preconditions, Ref,
    StandardActionKind,
};
use serde_json::{Value, json};

/// The payload field that names what a kind acts on: `in`, `to`, `on`, `ticket`, `change` or
/// `project`. `None` for `test.echo` and a vendor kind, which act on nothing core knows.
pub fn target_field(kind: &ActionKind) -> Option<&'static str> {
    Some(match kind.standard()? {
        StandardActionKind::MessageReply => "in",
        StandardActionKind::MessageSend => "to",
        StandardActionKind::MessageReact => "on",
        StandardActionKind::TicketComment
        | StandardActionKind::TicketTransition
        | StandardActionKind::TicketAssign => "ticket",
        StandardActionKind::ChangeComment | StandardActionKind::ChangeApprove => "change",
        StandardActionKind::ChangeOpen => "project",
        StandardActionKind::TestEcho => return None,
    })
}

/// The ref an action acts on: the message answered or reacted to, the channel posted in, the
/// ticket, the change, the project, from its [`target_field`]. `None` for `test.echo`, a vendor
/// kind, or a payload without a ref there (which propose and edit_and_approve refuse).
pub fn target(kind: &ActionKind, payload: &Value) -> Option<Ref> {
    let field = target_field(kind)?;
    Ref::try_from(payload.get(field)?.as_str()?).ok()
}

/// The preconditions of a revision of `kind` with `payload` for `bridge`, fixed from what
/// `bridge` holds in `context`: those `declared` for the kind in its hello, each from what it
/// answers.
pub fn preconditions(
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
    declared: &[PreconditionName],
    context: &Context,
) -> Result<Preconditions, Vec<Problem>> {
    let mut fixed = Preconditions::new();
    let mut problems = Vec::new();
    let standard = kind.standard().is_some();
    let target = target(kind, payload);
    for name in declared {
        let Some(which) = Precondition::ALL
            .into_iter()
            .find(|p| p.as_str() == name.as_str())
        else {
            // A name SPEC doesn't know: nothing says what it rests on.
            continue;
        };
        if which == Precondition::Exists {
            fixed.set(which, Value::Bool(true));
            continue;
        }
        if !standard {
            continue;
        }
        match basis(which, target.as_ref(), bridge, context) {
            Ok(value) => fixed.set(which, value),
            Err(problem) => problems.push(problem),
        }
    }
    if problems.is_empty() {
        Ok(fixed)
    } else {
        Err(problems)
    }
}

/// One precondition's value from the context, or the problem at the path that lacks it.
fn basis(
    which: Precondition,
    target: Option<&Ref>,
    bridge: &BridgeId,
    context: &Context,
) -> Result<Value, Problem> {
    let named = target.map_or_else(|| "its target".to_owned(), |t| t.as_str().to_owned());
    match which {
        Precondition::NotRepliedSince => target
            .and_then(|t| event(context, bridge, t))
            .and_then(|e| serde_json::to_value(e.event.occurred_at).ok())
            .ok_or_else(|| {
                Problem::new(
                    "context.events",
                    format!(
                        "not_replied_since needs the message answered, {named} of {bridge}, among them"
                    ),
                )
            }),
        Precondition::TicketStatus => target
            .and_then(|t| object(context, bridge, t))
            .and_then(|o| field(o, "status"))
            .ok_or_else(|| {
                Problem::new(
                    "context.objects",
                    format!("ticket_status needs {named} of {bridge} with its status among them"),
                )
            }),
        Precondition::ChangeHeadSha => target
            .and_then(|t| object(context, bridge, t))
            .and_then(|o| field(o, "head_sha"))
            .or_else(|| {
                let diff = context.diff.as_ref().filter(|d| d.bridge == *bridge)?;
                Some(Value::String(diff.diff.head_sha.as_str().to_owned()))
            })
            .ok_or_else(|| {
                Problem::new(
                    "context.objects",
                    format!("change_head_sha needs {named} of {bridge} with its head_sha among them"),
                )
            }),
        Precondition::Exists => Ok(Value::Bool(true)),
    }
}

/// The context's event `target` of `bridge`: the message answered, reacted to.
pub fn event<'a>(context: &'a Context, bridge: &BridgeId, target: &Ref) -> Option<&'a FoundEvent> {
    context
        .events
        .iter()
        .find(|e| e.bridge == *bridge && e.event.id.as_str() == target.as_str())
}

/// The context's object `target` of `bridge`: the ticket, the change.
fn object<'a>(context: &'a Context, bridge: &BridgeId, target: &Ref) -> Option<&'a ObjectResult> {
    context
        .objects
        .iter()
        .filter(|o| o.bridge == *bridge)
        .map(|o| &o.object)
        .find(|o| o.r#ref.as_str() == target.as_str())
}

/// A standard field's text, as a JSON string.
fn field(object: &ObjectResult, key: &str) -> Option<Value> {
    match object.fields.get(key)? {
        FieldValue::String(text) => Some(Value::String(text.as_str().to_owned())),
        _ => None,
    }
}

/// Where an action lands when no event names its target's place: the target itself, labelled
/// with its key ("PAY-42", "pay/api!118", "C0456"), with the link `bridge`'s object in the
/// context gives.
pub fn target_place(bridge: &BridgeId, target: &Ref, context: &Context) -> Location {
    Location {
        label: target.key().to_owned(),
        r#ref: Some(target.clone()),
        url: object(context, bridge, target).and_then(|o| o.url.clone()),
    }
}

/// The `author` `bridge`'s object of `target` in the context names: whom a change's review is
/// about.
pub fn author(bridge: &BridgeId, target: &Ref, context: &Context) -> Option<String> {
    match object(context, bridge, target)?.fields.get("author")? {
        FieldValue::String(name) => Some(name.as_str().to_owned()),
        _ => None,
    }
}

/// Extracts every ref-shaped string (`system:type:key`) nested anywhere inside a JSON value.
pub fn extract_refs(value: &Value, out: &mut BTreeSet<Ref>) {
    match value {
        Value::String(s) => {
            if let Ok(r) = Ref::try_from(s.as_str()) {
                out.insert(r);
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_refs(item, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                extract_refs(v, out);
            }
        }
        _ => {}
    }
}

/// Computes the default value for an open bridge precondition when the agent did not explicitly
/// supply one: prefers an already-derived basis value, then standard suffix derivation, then
/// `{"exists": true}` for `*.exists` (or `{"ref": target}` when a target is known).
pub fn default_precondition_value(
    name: &PreconditionName,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
    context: &Context,
    basis_map: &Preconditions,
) -> Value {
    if let Some(existing) = basis_map.as_map().get(name.as_str()) {
        return existing.clone();
    }
    let raw = name.as_str();
    if raw == "exists" {
        return Value::Bool(true);
    }
    if raw.ends_with(".exists") {
        return json!({"exists": true});
    }
    let target = target(kind, payload);
    if raw.ends_with(".head_sha") || raw.ends_with(".change_head_sha") {
        if let Ok(v) = basis(
            Precondition::ChangeHeadSha,
            target.as_ref(),
            bridge,
            context,
        ) {
            return v;
        }
    } else if raw.ends_with(".ticket_status") || raw.ends_with(".status") {
        if let Ok(v) = basis(Precondition::TicketStatus, target.as_ref(), bridge, context) {
            return v;
        }
    } else if (raw.ends_with(".not_replied_since") || raw.ends_with(".thread_quiet_since"))
        && let Ok(v) = basis(
            Precondition::NotRepliedSince,
            target.as_ref(),
            bridge,
            context,
        )
    {
        return v;
    }
    match target {
        Some(t) => json!({"ref": t.as_str()}),
        None => json!({"exists": true}),
    }
}

#[cfg(test)]
mod tests;
