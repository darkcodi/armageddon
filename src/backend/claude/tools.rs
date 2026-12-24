//! The bridge tools of an agent: every lookup and action of every bridge that is connected,
//! whether or not one of its items is in the workstream.
use super::*;
use agent::mcp::{
    DynamicToolKind, DynamicToolSpec,
    dynamic::{BRIDGE_PROPOSE_PREFIX, BRIDGE_READ_PREFIX, clean_text, make_tool_name},
};
use armageddon_proto::local_api::proposals::MAX_WHY_NOW_CHARS;
use gitlab_bridge::actions::RESOLVE;

/// What the schemas of the bridges' own kinds may take in one turn.
const SCHEMA_BYTES: usize = 64 * 1024;

/// `actions` only for an agent that may propose some.
pub(super) fn specs<'a>(
    connections: impl IntoIterator<Item = &'a Connection>,
    actions: bool,
) -> Vec<DynamicToolSpec> {
    let mut used = Default::default();
    let mut room = SCHEMA_BYTES;
    let mut tools = vec![];
    for c in connections.into_iter().filter(|c| protocol::ready(c)) {
        let id = host::bridge(c.id);
        let Ok(bridge) = id.parse::<armageddon_proto::ids::BridgeId>() else {
            continue;
        };
        let name = clean_text(
            if c.name.is_empty() {
                c.source.name()
            } else {
                &c.name
            },
            64,
        );
        let hello = c.wire.as_ref().and_then(|w| w.hello.as_ref());
        let reads = c.reads.iter().map(|k| (k, true));
        let writes = c.actions.iter().filter(|_| actions).map(|k| (k, false));
        for (kind, read) in reads.chain(writes) {
            if c.policies.get(kind) == Some(&Policy::Never) {
                continue;
            }
            let action =
                hello.and_then(|h| h.action_kinds.iter().find(|d| d.kind.as_str() == kind));
            let request =
                hello.and_then(|h| h.request_kinds.iter().find(|d| d.kind.as_str() == kind));
            let (about, schema) = if read {
                (
                    request.and_then(|d| d.description.as_ref().or(d.label.as_ref())),
                    request.and_then(|d| d.params_schema.as_ref()),
                )
            } else {
                (
                    action.map(|d| d.description.as_ref().unwrap_or(&d.label)),
                    action.and_then(|d| d.payload_schema.as_ref()),
                )
            };
            let about = about.map(|s| clean_text(s, 300)).unwrap_or_default();
            let about = if about.is_empty() {
                kind
            } else {
                about.trim_end_matches('.')
            };
            let schema = schema.filter(|v| {
                let size = v.to_string();
                // A reference inside the schema would point nowhere from here.
                let fits = size.len() <= room && !size.contains("\"$ref\"");
                if fits && protocol::own_format(kind) {
                    room -= size.len();
                }
                fits
            });
            let (spec, prefix, field, why, limit, end) = if read {
                let Ok(k) = kind.parse() else { continue };
                (
                    DynamicToolKind::Read(k),
                    BRIDGE_READ_PREFIX,
                    "params",
                    "why",
                    1000,
                    "The answer arrives later as a new message.",
                )
            } else {
                let Ok(k) = kind.parse() else { continue };
                (
                    DynamicToolKind::Write(k),
                    BRIDGE_PROPOSE_PREFIX,
                    "payload",
                    "why_now",
                    MAX_WHY_NOW_CHARS,
                    "Creates a proposal, which is sent only as the person allows.",
                )
            };
            tools.push(DynamicToolSpec {
                mcp_name: make_tool_name(prefix, &id, kind, &mut used),
                bridge: bridge.clone(),
                kind: spec,
                description: format!("{about}. On {name} ({id}). {end}"),
                input_schema: json!({"type":"object","additionalProperties":false,"required":[field,why],"properties":{
                    (field):arguments(c, kind, read, schema),
                    (why):{"type":"string","minLength":1,"maxLength":limit,"description":"The reason, in plain words for the person."}}}),
                sensitive: request.is_some_and(|d| d.sensitive),
            });
        }
    }
    tools
}

fn arguments(c: &Connection, kind: &str, read: bool, schema: Option<&Value>) -> Value {
    let mut fields = json!({});
    let mut required = vec![];
    let own_format = protocol::own_format(kind);
    if own_format {
        fields["event"] =
            json!({"type":"integer","description":"The number of an event it is about, if any."});
    } else if kind != "search" {
        let (event, item) = match kind {
            RESOLVE => (
                "Any comment of the thread, by the number of its event.",
                "Or the comment",
            ),
            _ => ("The target, by the number of any event.", "Or the target"),
        };
        fields["event"] = json!({"type":"integer","description":event});
        fields["item"] = json!({"type":"string","description":
            format!("{item} by its reference, such as {}.", protocol::example(c, kind))});
    }
    let text = |about: &str| json!({"type":"string","description":about});
    let body = match kind {
        "thread" | "object" | "change.diff" | "change.approve" => None,
        "search" => Some(text("What to search for.")),
        "message.react" => Some(text("The emoji's name, such as eyes.")),
        "ticket.transition" => Some(text("The new status, as the tracker names it.")),
        "ticket.assign" => Some(text(&format!(
            "me, or the reference of a user, such as {}:user:ID.",
            protocol::system(c)
        ))),
        RESOLVE => Some(json!({"type":"string","enum":["resolve","reopen"]})),
        "change.comment" => Some(json!({"type":["string","object"],"description":
            "The exact text. For a new comment on a line of the diff: {\"text\":…,\"position\":{\"path\":…,\"line\":…,\"side\":\"new\" or \"old\"}}."})),
        _ if own_format => Some(schema.cloned().unwrap_or_else(
            || json!({"type":"object","description":"The JSON object that the bridge declares for this."}),
        )),
        _ => Some(text("The exact text.")),
    };
    if let Some(body) = body {
        fields["body"] = body;
        required.push("body");
    }
    if kind == "change.comment" {
        fields["in_reply_to"] = json!({"type":["integer","string"],"description":
            "The review comment this answers: the number of its event or its reference. The answer goes in its thread. An event that is itself a comment is answered there without this. For a comment on the merge request as a whole, give item and leave this out."});
    }
    if !read {
        fields["depends_on"] = json!({"type":"array","maxItems":20,"items":{"type":"integer"},"description":"The numbers of other events it relies on."});
    }
    json!({"type":"object","additionalProperties":false,"required":required,"properties":fields})
}
