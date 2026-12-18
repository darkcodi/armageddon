//! Only the state of an action is historical. The other fields of its
//! brief, including the gist and destination, can belong to a later edit.
use crate::{
    agents::words::visible,
    identity::source_display_name,
    inbox::{title::first_name, words::span},
};
use armageddon_proto::local_api::{
    activity::{ActivityItem, Happened, Lag},
    proposals::{Approval, Approver, ConfirmedBy, ProposalState as State, What},
};

pub(super) fn approval(state: &State) -> Option<&Approval> {
    match state {
        State::Sending { approval, .. }
        | State::Sent { approval, .. }
        | State::Failed { approval, .. }
        | State::NotSent { approval, .. }
        | State::Unknown { approval, .. }
        | State::Expired { approval, .. }
        | State::CountingDown { approval, .. } => Some(approval),
        _ => None,
    }
}

/// How an approved action ended, in the detail's words: a bridge's or the remote's confirmation,
/// or one this build doesn't know, adds nothing; yours says so.
pub(super) fn settled(
    what: &What,
    state: &State,
    at: impl Fn(&armageddon_proto::Timestamp) -> String,
) -> Option<String> {
    let push = matches!(what, What::Action(a)
        if a.kind.local() == Some(armageddon_proto::vocab::LocalActionKind::GitPush));
    let yours = |c: &ConfirmedBy| *c == ConfirmedBy::You;
    Some(match state {
        State::Sent {
            at: when,
            confirmed,
            ..
        } => {
            let sent = if push { "Pushed" } else { "Sent" };
            let by = if yours(confirmed) {
                " · confirmed by you"
            } else {
                ""
            };
            format!("{sent} at {}{by}", at(when))
        }
        State::Failed {
            error, confirmed, ..
        } => match error {
            _ if yours(confirmed) && push => "Not pushed · confirmed by you".into(),
            _ if yours(confirmed) => "Not posted · confirmed by you".into(),
            Some(e) => format!("Failed · {}", visible(&e.message)),
            None => "Failed".into(),
        },
        State::NotSent { precondition, .. } => match precondition.as_str() {
            armageddon_proto::vocab::REMOTE_REF_AT => "Not sent · the branch moved".into(),
            armageddon_proto::vocab::RULE => "Not sent · your rule".into(),
            "ticket_status" => "Not sent · ticket status changed".into(),
            other => format!("Not sent · {} changed", visible(other)),
        },
        State::Unknown {
            reason: Some(why), ..
        } if !why.trim().is_empty() => format!("Outcome unknown · {}", visible(why.trim())),
        _ => return None,
    })
}

pub(super) fn approved(by: Approver) -> &'static str {
    match by {
        Approver::You => "Approved by you",
        Approver::Auto => "Approved automatically",
        Approver::Countdown => "Approved by countdown",
    }
}

pub(super) fn status(state: &State) -> &'static str {
    match state {
        State::Pending => "Pending",
        State::Stale { .. } => "Stale",
        State::Deferred { .. } => "Deferred",
        State::CountingDown { .. } => "Counting down",
        State::Sending { .. } => "Sending",
        State::Sent { .. } => "Sent",
        State::Failed { .. } => "Failed",
        State::NotSent { .. } => "Not sent",
        State::Expired { .. } => "Expired",
        State::Unknown { .. } => "Outcome unknown",
        State::Hidden { .. } => "Hidden",
        State::Rejected { .. } => "Rejected",
        State::Dismissed { .. } => "Dismissed",
        State::Accepted { .. } => "Accepted",
        State::Withdrawn { .. } => "Withdrawn",
    }
}

pub(super) struct Line {
    pub icon: &'static str,
    pub title: String,
    pub meta: String,
    pub state: String,
}

pub(super) fn line(row: &ActivityItem, now: jiff::Timestamp) -> Line {
    match &row.item {
        Happened::Action { proposal, answered } => {
            let state = &proposal.state;
            let (subject, source) = match &proposal.what {
                What::Action(a) => (
                    match a.kind.as_str() {
                        "message.reply" => "Reply",
                        "message.send" => "Message",
                        "message.react" => "Reaction",
                        "ticket.comment" | "change.comment" => "Comment",
                        "ticket.transition" => "Ticket move",
                        "ticket.assign" => "Assignment",
                        "change.approve" => "Approval",
                        "git.push" => "Push",
                        _ => "Action",
                    },
                    source_display_name(a.bridge.as_str()),
                ),
                _ => ("Action", String::new()),
            };
            let sent = matches!(state, State::Sent { .. });
            let title = if sent && subject == "Push" {
                "Branch pushed".to_owned()
            } else if sent && matches!(subject, "Reply" | "Message" | "Comment") {
                format!("{subject} posted")
            } else {
                format!("{subject} · {}", status(state))
            };
            let who = match approval(state).map(|a| a.by) {
                Some(Approver::You) => "You",
                Some(Approver::Auto) => "Auto",
                Some(Approver::Countdown) => "Countdown",
                None => "Action",
            };
            let outcome = answered
                .as_ref()
                .filter(|a| !a.by.is_me && matches!(state, State::Sent {at, ..} if a.at >= *at))
                .map_or_else(
                    || status(state).to_owned(),
                    |a| format!("Answered by {}", visible(&first_name(&a.by))),
                );
            Line {
                icon: if sent {
                    "send"
                } else if matches!(state, State::Failed { .. }) {
                    "circle-x"
                } else {
                    "clock"
                },
                title,
                meta: format!("{who} · {source}"),
                state: outcome,
            }
        }
        Happened::Disposition { proposal } => {
            let subject = crate::inbox::title::title(
                &armageddon_proto::local_api::proposals::Proposal {
                    brief: proposal.clone(),
                    action: None,
                },
                None,
            );
            Line {
                icon: if matches!(proposal.state, State::Hidden { .. }) {
                    "eye-off"
                } else {
                    "x"
                },
                title: visible(&subject),
                meta: "Decision · current status".into(),
                state: status(&proposal.state).into(),
            }
        }
        Happened::Event { event: found } => {
            let e = &found.event;
            let title = e
                .title
                .as_deref()
                .or_else(|| e.text.as_ref().map(|t| t.as_str()))
                .or(e.subject_title.as_deref())
                .unwrap_or_else(|| e.kind.as_str());
            let mut meta = source_display_name(found.bridge.as_str());
            if let Some(location) = &e.location {
                meta.push_str(&format!(" · {}", visible(&location.label)));
            }
            Line {
                icon: if e.kind.as_str().ends_with(".failed") {
                    "circle-x"
                } else {
                    "bell"
                },
                title: visible(title),
                meta,
                state: String::new(),
            }
        }
        Happened::Source {
            bridge,
            lag,
            from,
            until,
            unwatched,
            scope,
        } => {
            let source = source_display_name(bridge.as_str());
            let description = match lag {
                Lag::Stale => "stale",
                Lag::Degraded => "degraded",
                Lag::Failing => "failing",
                Lag::Failed => "failed",
            };
            let duration = span(
                until
                    .as_ref()
                    .map_or(now, |t| t.as_jiff())
                    .as_second()
                    .saturating_sub(from.as_jiff().as_second())
                    .max(0),
            );
            let ended = until.is_some();
            Line {
                icon: "circle-dashed",
                title: format!(
                    "{source} {} {description}",
                    if ended { "was" } else { "is" }
                ),
                meta: scope.as_ref().map_or(duration.clone(), |s| {
                    format!("{} · {duration}", visible(s.as_str()))
                }),
                state: if *unwatched {
                    "No longer watched".into()
                } else if ended {
                    "Recovered".into()
                } else {
                    format!("Still {description}")
                },
            }
        }
        // BRIEF's "Rule applied: 2 findings hidden". The Rules page's item words it finally.
        Happened::Rule {
            rule,
            hidden,
            shown,
            held,
        } => Line {
            icon: "eye-off",
            title: "Rule applied".into(),
            meta: visible(&rule.name),
            state: [
                (hidden, "hidden"),
                (held, "held for you"),
                (shown, "shown again"),
            ]
            .into_iter()
            .filter(|(n, _)| **n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect::<Vec<_>>()
            .join(" · "),
        },
    }
}
