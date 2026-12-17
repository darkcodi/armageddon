//! Only app-authored phrases reach the desktop. In the window a posted reply
//! can also name a short channel. Never copy the gist, question or tool input.
use armageddon_proto::local_api::{
    HealthKind, Notice, NoticeKind,
    agents::asks::{AskWhat, Call},
    proposals::What,
};

pub(super) struct Words {
    pub title: &'static str,
    pub body: String,
    pub line: String,
    pub success: bool,
}

fn channel(label: &str) -> bool {
    label.strip_prefix('#').is_some_and(|name| {
        (1..=24).contains(&name.len())
            && name.split('-').all(|word| {
                !word.is_empty() && word.len() <= 12 && word.bytes().all(|b| b.is_ascii_lowercase())
            })
    })
}

pub(super) fn words(notice: &Notice) -> Words {
    let mut line = None;
    let (title, body, success) = match notice {
        Notice::About { what, proposal, .. } => match what {
            NoticeKind::Sent => {
                let title = match &proposal.what {
                    What::Action(a) if a.kind.as_str() == "message.reply" => {
                        if let Some(place) = &proposal.place
                            && channel(&place.label)
                        {
                            line = Some(format!("Reply posted in {}", place.label));
                        }
                        "Reply posted"
                    }
                    What::Action(a) if a.kind.as_str() == "message.react" => "Reaction added",
                    What::Action(a) if a.kind.as_str() == "git.push" => "Branch pushed",
                    _ => "Action sent",
                };
                (title, "View it in Decided".into(), true)
            }
            NoticeKind::Arrived => ("New proposal", "Review it in your Inbox".into(), false),
            NoticeKind::Failed => (
                "Action didn’t go through",
                "Review it in your Inbox".into(),
                false,
            ),
            NoticeKind::Unknown if matches!(&proposal.what, What::Action(a) if a.kind.as_str() == "git.push") => {
                (
                    "Did it push?",
                    "Check the outcome in your Inbox".into(),
                    false,
                )
            }
            NoticeKind::Unknown => (
                "Did it post?",
                "Check the outcome in your Inbox".into(),
                false,
            ),
            NoticeKind::CountdownStarted => (
                "Countdown started",
                "Review it in your Inbox before it sends".into(),
                false,
            ),
        },
        Notice::Asked { ask, .. } => {
            let title = match &ask.what {
                AskWhat::Permission(p)
                    if matches!(&p.call, Call::Bridge { bridge, kind, .. }
                    if bridge.as_str() == "splunk" && kind.as_str() == "search") =>
                {
                    "Allow a Splunk search?"
                }
                AskWhat::Permission(_) => "Permission needed",
                AskWhat::Question(_) => "An agent has a question",
            };
            (
                title,
                format!(
                    "{} is paused until you answer",
                    crate::agents::words::role(ask.role)
                ),
                false,
            )
        }
        Notice::Health { bridge, what, .. } => {
            let good = *what == HealthKind::Recovered;
            let title = match (bridge.as_str(), good) {
                ("splunk", false) => "Splunk is behind",
                ("splunk", true) => "Splunk caught up",
                ("slack", false) => "Slack is behind",
                ("slack", true) => "Slack caught up",
                (_, false) => "A bridge is behind",
                (_, true) => "A bridge caught up",
            };
            (title, "View bridge health in Settings".into(), good)
        }
    };
    Words {
        title,
        body,
        line: line.unwrap_or_else(|| title.into()),
        success,
    }
}
