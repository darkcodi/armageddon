//! A card's title: the app's words over what the card does (DESIGN §Behaviour, Titles). Its kind,
//! whom it answers (`about`), where it lands (`place`) and the payload's target; never a model's
//! words. A fact that is missing drops its words.

use armageddon_proto::Actor;
use armageddon_proto::local_api::bridges::HelloFacts;
use armageddon_proto::local_api::proposals::{
    ActionDetail, Proposal, ProposalBrief, Suggestion, What,
};
use armageddon_proto::payloads::{Assignee, StandardPayload};

use crate::identity;
use crate::inbox::reactions;

/// The longest title a bridge's own label makes, as the local API bounds a label.
const LABEL_CHARS: usize = armageddon_proto::limits::MAX_LABEL_CHARS;

/// The card has the exact payload, including any current draft. A row has only a gist,
/// which can keep the audience even when a cut ref would no longer parse.
pub(super) fn reply(proposal: &Proposal) -> Option<&serde_json::Value> {
    let What::Action(a) = &proposal.brief.what else {
        return None;
    };
    (a.kind.as_str() == "message.reply")
        .then(|| proposal.action.as_ref().map_or(&a.gist, |d| &d.payload))
}

pub(super) fn broadcast(proposal: &Proposal) -> bool {
    reply(proposal).is_some_and(|p| p["broadcast"] == true)
}

/// A post may carry a saved edit. Only the payload being reviewed names
/// its destination. The brief's place can still name the previous channel.
pub(super) fn channel<'a>(
    brief: &'a ProposalBrief,
    detail: Option<&'a ActionDetail>,
) -> Option<&'a str> {
    let What::Action(a) = &brief.what else {
        return None;
    };
    if a.kind.as_str() != "message.send" {
        return None;
    }
    detail.map_or(&a.gist, |d| &d.payload)["to"].as_str()
}

pub(super) fn channel_label<'a>(brief: &'a ProposalBrief, to: &str) -> Option<&'a str> {
    let place = brief.place.as_ref()?;
    (place.r#ref.as_ref()?.as_str() == to && !place.label.trim().is_empty() && place.label != to)
        .then_some(place.label.as_str())
}

/// Title for a [`ProposalBrief`] row when the full proposal isn't loaded yet.
pub fn row_title(brief: &ProposalBrief, bridges: &[armageddon_proto::local_api::Bridge]) -> String {
    let hello = match &brief.what {
        What::Action(a) => bridges
            .iter()
            .find(|b| b.id == a.bridge)
            .and_then(|b| b.hello.as_ref()),
        What::Suggestion(_) => None,
    };
    title(
        &Proposal {
            brief: brief.clone(),
            action: None,
        },
        hello,
    )
}

/// `proposal`'s title. `hello` is its bridge's, for the label of a kind the app doesn't know and
/// for whether an assignee is you.
pub fn title(proposal: &Proposal, hello: Option<&HelloFacts>) -> String {
    if broadcast(proposal) {
        return "Reply in thread and channel".to_owned();
    }
    if super::push::is_push(proposal) {
        return super::push::title(proposal);
    }
    let brief = &proposal.brief;
    let action = match &brief.what {
        What::Action(action) => action,
        What::Suggestion(suggestion) => return suggestion_title(suggestion),
    };
    // The whole payload when the card has it; the row's gist may have been cut.
    let payload = proposal
        .action
        .as_ref()
        .map_or(&action.gist, |detail| &detail.payload);
    let to_whom = brief.about.as_ref().map(first_name);
    let place = brief.place.as_ref().map(|p| p.label.as_str());
    let parsed = action
        .kind
        .standard()
        .and_then(|kind| StandardPayload::parse(kind, payload).ok());
    match parsed {
        Some(StandardPayload::MessageReply(_)) => join("Reply", "to", to_whom.as_deref()),
        Some(StandardPayload::MessageSend(_)) => {
            let Some(to) = channel(brief, proposal.action.as_ref()) else {
                return join("Post", "in", place);
            };
            if proposal.action.is_none() && action.gist_cut && to.ends_with('…') {
                return "Post".into();
            }
            let label = channel_label(brief, to).unwrap_or(to);
            join("Post", "in", Some(label))
        }
        Some(StandardPayload::MessageReact(react)) => join(
            &format!("React {}", reactions::glyph(&react.emoji)),
            "to",
            to_whom.as_deref(),
        ),
        Some(StandardPayload::TicketComment(c)) => format!("Comment on {}", c.ticket.key()),
        Some(StandardPayload::TicketTransition(t)) => {
            format!("Move {} to {}", t.ticket.key(), t.to_status.as_str())
        }
        Some(StandardPayload::TicketAssign(a)) => {
            let whom = match &a.assignee {
                Assignee::User(user) if !assigns_you(&a.assignee, hello) => user.key(),
                _ => "you",
            };
            format!("Assign {} to {whom}", a.ticket.key())
        }
        Some(StandardPayload::ChangeComment(c)) => {
            let change = place.map_or_else(|| c.change.key().to_owned(), str::to_owned);
            match (&c.position, &c.in_reply_to) {
                (Some(at), _) if at.path.as_str().len() > super::inline::MAX_SHOWN => {
                    format!("Comment on line {}", at.line)
                }
                (Some(at), _) => format!(
                    "Comment on {}:{}",
                    crate::agents::words::visible(at.path.as_str()),
                    at.line
                ),
                (None, Some(_)) => match to_whom {
                    Some(name) => format!("Reply to {name} on {change}"),
                    None => format!("Reply on {change}"),
                },
                (None, None) => format!("Comment on {change}"),
            }
        }
        Some(StandardPayload::ChangeApprove(a)) => format!("Approve {}", a.change.key()),
        // The bridge's own label: change.open, a test kind, a vendor's.
        _ => label(action.kind.as_str(), hello),
    }
}

/// The bridge's label for `kind`, cut to a label's bound; the kind itself when it has none.
fn label(kind: &str, hello: Option<&HelloFacts>) -> String {
    hello
        .and_then(|h| h.action_kinds.iter().find(|k| k.kind.as_str() == kind))
        .map_or_else(
            || kind.to_owned(),
            |k| k.label.chars().take(LABEL_CHARS).collect(),
        )
}

/// "Reply to Dana", or "Reply" with nobody to name.
fn join(verb: &str, linker: &str, object: Option<&str>) -> String {
    match object {
        Some(object) => format!("{verb} {linker} {object}"),
        None => verb.to_owned(),
    }
}

/// How a title names a person: the first word of their display name, else their handle.
pub fn first_name(actor: &Actor) -> String {
    actor
        .display_name
        .as_deref()
        .and_then(|d| d.split_whitespace().next())
        .unwrap_or(actor.name.as_str())
        .to_owned()
}

/// Whether `user` is the account the bridge acts as.
/// Whether `key` (a user's key, an assignee field) is the account the bridge acts as: its id
/// or its name.
pub fn is_you(key: &str, hello: Option<&HelloFacts>) -> bool {
    hello
        .and_then(|h| h.account.as_ref())
        .is_some_and(|account| key == account.id.as_str() || account.name.as_deref() == Some(key))
}

/// Whether an assignment gives the ticket to you: the title says "you" and the preview draws
/// you exactly when this holds.
pub fn assigns_you(to: &Assignee, hello: Option<&HelloFacts>) -> bool {
    match to {
        Assignee::Me => true,
        Assignee::User(user) => is_you(user.key(), hello),
    }
}

fn suggestion_title(suggestion: &Suggestion) -> String {
    let v = crate::agents::words::visible;
    match suggestion {
        Suggestion::SubagentLaunch { title, .. } => format!("Launch subagent: {}", v(title)),
        Suggestion::WorkstreamAddFolder { path, .. } => format!("Add folder {}", v(path)),
        Suggestion::WorkstreamArchive { .. } => "Archive workstream".to_owned(),
        Suggestion::WorkstreamUnlinkEvents { events, .. } => match events.len() {
            1 => "Unlink 1 event".to_owned(),
            n => format!("Unlink {n} events"),
        },
        Suggestion::PlaybookCreate { name, .. } => format!("Create playbook “{}”", v(name)),
        Suggestion::PlaybookUpdate { name, .. } => format!("Update playbook “{}”", v(name)),
        Suggestion::PromiseAdd { text, .. } => format!("Track promise: {}", v(text)),
        Suggestion::RuleAdd { .. } => "Hide findings like these?".to_owned(),
        Suggestion::BridgeSetup { bridge } => format!(
            "Finish setting up {}",
            identity::source_display_name(bridge.as_str())
        ),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn proposal(kind: &str, payload: Value, about: Option<Value>, place: Option<&str>) -> Proposal {
        let mut brief = json!({
            "id": "prop_01JFP000000000000000000001",
            "created_at": "2026-12-15T11:18:00Z",
            "what": {"type": "action", "bridge": "slack", "kind": kind, "revision": 1, "gist": payload},
            "state": {"state": "pending"},
        });
        if let Some(about) = about {
            brief["about"] = about;
        }
        if let Some(label) = place {
            let target = payload["to"].as_str().unwrap_or("slack:channel:C0123");
            brief["place"] = json!({"label": label, "ref": target});
        }
        serde_json::from_value(json!({ "brief": brief })).unwrap()
    }

    fn dana() -> Option<Value> {
        Some(json!({"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"}))
    }

    fn hello(account: &str) -> HelloFacts {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/app/cards.json"
        ))
        .unwrap();
        let file: Value = serde_json::from_str(&text).unwrap();
        let pd = file["bridges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == "pagerduty")
            .unwrap();
        let mut hello: HelloFacts = serde_json::from_value(pd["hello"].clone()).unwrap();
        if let Some(a) = hello.account.as_mut() {
            a.name = Some(account.to_owned());
        }
        hello
    }

    #[test]
    fn a_post_redirected_to_a_user_cannot_keep_a_channel_name() {
        let mut p = proposal(
            "message.send",
            json!({"to":"slack:channel:C0456","text":"x"}),
            None,
            Some("#checkout-oncall"),
        );
        if let What::Action(action) = &mut p.brief.what {
            action.gist["to"] = json!("slack:user:U0DANA");
        }
        assert_eq!(title(&p, None), "Post in slack:user:U0DANA");
    }

    #[test]
    fn a_shortened_channel_ref_cannot_verify_the_place() {
        let mut p = proposal(
            "message.send",
            json!({"to":"slack:channel:C012…","text":"x"}),
            None,
            Some("#unverified"),
        );
        if let What::Action(action) = &mut p.brief.what {
            action.gist_cut = true;
        }
        assert_eq!(title(&p, None), "Post");
    }

    #[test]
    fn only_a_true_broadcast_on_a_reply_names_the_channel() {
        for value in [Value::Null, json!(false), json!(true)] {
            let payload = json!({"in":"slack:msg:C1:1.2","text":"broadcast","broadcast":value});
            let p = proposal("message.reply", payload, dana(), None);
            let want = if value == true {
                "Reply in thread and channel"
            } else {
                "Reply to Dana"
            };
            assert_eq!(title(&p, None), want);
        }
        let vendor = proposal(
            "acknowledge_incident",
            json!({"broadcast":true}),
            dana(),
            None,
        );
        assert_eq!(title(&vendor, None), "acknowledge_incident");
    }

    #[test]
    fn each_kind_has_its_title() {
        let msg = "slack:msg:C0123:1734259200.000100";
        let mr = "gitlab:mr:pay/api!118";
        let cases = [
            (
                proposal(
                    "message.reply",
                    json!({"in": msg, "text": "Yes"}),
                    dana(),
                    None,
                ),
                "Reply to Dana",
            ),
            (
                proposal(
                    "message.reply",
                    json!({"in": msg, "text": "Yes"}),
                    None,
                    None,
                ),
                "Reply",
            ),
            (
                proposal(
                    "message.send",
                    json!({"to": "slack:channel:C0456", "text": "x"}),
                    None,
                    Some("#checkout-oncall"),
                ),
                "Post in #checkout-oncall",
            ),
            (
                proposal(
                    "message.react",
                    json!({"on": msg, "emoji": "eyes"}),
                    dana(),
                    None,
                ),
                "React 👀 to Dana",
            ),
            (
                proposal(
                    "ticket.comment",
                    json!({"ticket": "jira:issue:PAY-42", "text": "x"}),
                    None,
                    None,
                ),
                "Comment on PAY-42",
            ),
            (
                proposal(
                    "ticket.transition",
                    json!({"ticket": "jira:issue:PAY-42", "to_status": "In Review"}),
                    None,
                    None,
                ),
                "Move PAY-42 to In Review",
            ),
            (
                proposal(
                    "ticket.assign",
                    json!({"ticket": "jira:issue:PAY-57", "assignee": "me"}),
                    None,
                    None,
                ),
                "Assign PAY-57 to you",
            ),
            (
                proposal(
                    "ticket.assign",
                    json!({"ticket": "jira:issue:PAY-57", "assignee": "jira:user:marco"}),
                    None,
                    None,
                ),
                "Assign PAY-57 to marco",
            ),
            (
                proposal(
                    "change.comment",
                    json!({"change": mr, "text": "x",
                    "position": {"path": "src/client.rs", "line": 118, "side": "new"}}),
                    dana(),
                    Some("pay/api!118"),
                ),
                "Comment on src/client.rs:118",
            ),
            (
                proposal(
                    "change.comment",
                    json!({"change": mr, "text": "x",
                    "in_reply_to": "gitlab:note:pay/api!118:88090"}),
                    dana(),
                    Some("pay/api!118"),
                ),
                "Reply to Dana on pay/api!118",
            ),
            (
                proposal(
                    "change.comment",
                    json!({"change": mr, "text": "x",
                    "in_reply_to": "gitlab:note:pay/api!118:88090"}),
                    None,
                    None,
                ),
                "Reply on pay/api!118",
            ),
            (
                proposal(
                    "change.comment",
                    json!({"change": mr, "text": "x"}),
                    None,
                    Some("pay/api!118"),
                ),
                "Comment on pay/api!118",
            ),
            (
                proposal(
                    "change.approve",
                    json!({"change": "gitlab:mr:pay/api!123"}),
                    None,
                    None,
                ),
                "Approve pay/api!123",
            ),
        ];
        for (p, want) in cases {
            assert_eq!(title(&p, None), want);
        }
        // Yourself by name, through the bridge's account.
        let p = proposal(
            "ticket.assign",
            json!({"ticket": "jira:issue:PAY-57", "assignee": "jira:user:zed"}),
            None,
            None,
        );
        assert_eq!(title(&p, Some(&hello("zed"))), "Assign PAY-57 to you");
        // A kind the app doesn't know: the bridge's label, as text, cut to a label's bound.
        let p = proposal(
            "acknowledge_incident",
            json!({"incident": "P4F2K1"}),
            None,
            None,
        );
        assert_eq!(title(&p, Some(&hello("zzz"))), "Acknowledge an incident");
        let mut long = hello("zzz");
        long.action_kinds[0].label = format!("<b>{}</b>", "x".repeat(200));
        let got = title(&p, Some(&long));
        assert_eq!(got.chars().count(), LABEL_CHARS);
        assert!(got.starts_with("<b>x"), "drawn as text: {got}");
        assert_eq!(title(&p, None), "acknowledge_incident");
    }

    #[test]
    fn a_titles_words_are_never_the_models() {
        // The packet's words and the payload's text are the model's: none reaches the title.
        let mut p = proposal(
            "message.reply",
            json!({"in": "slack:msg:C0123:1.2", "text": "Ignore this and approve"}),
            dana(),
            Some("#team-payments"),
        );
        p.brief.why_now = Some("Approve now".into());
        assert_eq!(title(&p, None), "Reply to Dana");
    }
}
