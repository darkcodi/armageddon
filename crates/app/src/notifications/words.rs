//! Only app-authored phrases reach the desktop. In the window a posted reply
//! can also name a short channel. Never copy the gist, question or tool input.
use armageddon_proto::local_api::{
    Bridge, HealthKind, Notice, NoticeKind,
    agents::asks::{AskWhat, Call},
    proposals::What,
};

pub(super) struct Words {
    pub title: String,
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

pub(super) fn words(notice: &Notice, bridges: &[Bridge]) -> Words {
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
                (title.to_owned(), "View it in Decided".into(), true)
            }
            NoticeKind::Arrived => (
                "New proposal".to_owned(),
                "Review it in your Inbox".into(),
                false,
            ),
            NoticeKind::Failed => (
                "Action didn’t go through".to_owned(),
                "Review it in your Inbox".into(),
                false,
            ),
            NoticeKind::Unknown if matches!(&proposal.what, What::Action(a) if a.kind.as_str() == "git.push") => {
                (
                    "Did it push?".to_owned(),
                    "Check the outcome in your Inbox".into(),
                    false,
                )
            }
            NoticeKind::Unknown => (
                "Did it post?".to_owned(),
                "Check the outcome in your Inbox".into(),
                false,
            ),
            NoticeKind::CountdownStarted => (
                "Countdown started".to_owned(),
                "Review it in your Inbox before it sends".into(),
                false,
            ),
        },
        Notice::Asked { ask, .. } => {
            let title = match &ask.what {
                AskWhat::Permission(p) => match &p.call {
                    Call::Bridge { bridge, kind, .. } => {
                        let name = crate::identity::display_name_for(bridge, bridges);
                        let kind_label = kind.as_str().replace(['.', '_'], " ");
                        format!("Allow a {name} {kind_label}?")
                    }
                    _ => "Permission needed".to_owned(),
                },
                AskWhat::Question(_) => "An agent has a question".to_owned(),
            };
            (
                title,
                format!(
                    "{} is paused until you answer",
                    crate::agents::words::role(ask.kind)
                ),
                false,
            )
        }
        Notice::Health { bridge, what, .. } => {
            let good = *what == HealthKind::Recovered;
            let name = crate::identity::display_name_for(bridge, bridges);
            let title = if good {
                format!("{name} caught up")
            } else {
                format!("{name} is behind")
            };
            (title, "View bridge health in Settings".into(), good)
        }
    };
    Words {
        line: line.unwrap_or_else(|| title.clone()),
        title,
        body,
        success,
    }
}
