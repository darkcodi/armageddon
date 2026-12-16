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
//! A declared precondition with nothing in the context to fix it from is refused, at the path
//! that lacks it, naming the precondition: dropping it would send a weaker approval than the
//! bridge offers. A vendor kind gets only `exists`, since nothing says what else it rests on.
//!
//! Pure: no store, no clock.

use armageddon_proto::error::Problem;
use armageddon_proto::local_api::Context;
use armageddon_proto::requests::ObjectResult;
use armageddon_proto::{
    ActionKind, FieldValue, Location, Precondition, PreconditionName, Preconditions, Ref,
    StandardActionKind,
};
use serde_json::Value;

/// The ref an action acts on: the message answered or reacted to, the channel posted in, the
/// ticket, the change, the project. `None` for `test.echo`, a vendor kind, or a payload without
/// it (which its check refuses).
pub fn target(kind: &ActionKind, payload: &Value) -> Option<Ref> {
    let field = match kind.standard()? {
        StandardActionKind::MessageReply => "in",
        StandardActionKind::MessageSend => "to",
        StandardActionKind::MessageReact => "on",
        StandardActionKind::TicketComment
        | StandardActionKind::TicketTransition
        | StandardActionKind::TicketAssign => "ticket",
        StandardActionKind::ChangeComment | StandardActionKind::ChangeApprove => "change",
        StandardActionKind::ChangeOpen => "project",
        StandardActionKind::TestEcho => return None,
    };
    Ref::try_from(payload.get(field)?.as_str()?).ok()
}

/// The preconditions of a revision of `kind` with `payload`, fixed from `context`: those
/// `declared` for the kind in the bridge's hello, each from what it answers.
pub fn preconditions(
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
        match basis(which, target.as_ref(), context) {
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
fn basis(which: Precondition, target: Option<&Ref>, context: &Context) -> Result<Value, Problem> {
    let named = target.map_or_else(|| "its target".to_owned(), |t| t.as_str().to_owned());
    match which {
        Precondition::NotRepliedSince => target
            .and_then(|t| {
                context
                    .events
                    .iter()
                    .find(|e| e.event.id.as_str() == t.as_str())
            })
            .and_then(|e| serde_json::to_value(e.event.occurred_at).ok())
            .ok_or_else(|| {
                Problem::new(
                    "context.events",
                    format!("not_replied_since needs the message answered, {named}, among them"),
                )
            }),
        Precondition::TicketStatus => target
            .and_then(|t| object(context, t))
            .and_then(|o| field(o, "status"))
            .ok_or_else(|| {
                Problem::new(
                    "context.objects",
                    format!("ticket_status needs {named} with its status among them"),
                )
            }),
        Precondition::ChangeHeadSha => target
            .and_then(|t| object(context, t))
            .and_then(|o| field(o, "head_sha"))
            .or_else(|| {
                let diff = context.diff.as_ref()?;
                Some(Value::String(diff.diff.head_sha.as_str().to_owned()))
            })
            .ok_or_else(|| {
                Problem::new(
                    "context.objects",
                    format!("change_head_sha needs {named} with its head_sha among them"),
                )
            }),
        Precondition::Exists => Ok(Value::Bool(true)),
    }
}

fn object<'a>(context: &'a Context, target: &Ref) -> Option<&'a ObjectResult> {
    context
        .objects
        .iter()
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
/// with its key ("PAY-42", "pay/api!118", "C0456"), with the link the context's object gives.
pub fn target_place(target: &Ref, context: &Context) -> Location {
    Location {
        label: target.key().to_owned(),
        r#ref: Some(target.clone()),
        url: object(context, target).and_then(|o| o.url.clone()),
    }
}

/// The `author` the context's object of `target` names: whom a change's review is about.
pub fn author(target: &Ref, context: &Context) -> Option<String> {
    match object(context, target)?.fields.get("author")? {
        FieldValue::String(name) => Some(name.as_str().to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
