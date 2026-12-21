//! All wording is local. No string from a session is read as a link, a command or HTML.
use armageddon_proto::local_api::agents::{
    Failure, Held, SessionState,
    asks::{Answer, AskRow, AskState, AskWhat, Call, PermissionChoice, QuestionAnswer},
    transcript::{Outcome, OutcomeStatus, ToolCall},
};
use armageddon_proto::local_api::proposals::AgentKind;

pub fn visible(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c != '\n' && armageddon_proto::text::is_escaped(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

pub fn role(k: AgentKind) -> &'static str {
    match k {
        AgentKind::Categorizer => "Categorizer",
        AgentKind::Lead => "Lead",
        AgentKind::Subagent => "Subagent",
    }
}

pub fn model(s: &str) -> String {
    for family in ["Opus", "Sonnet", "Haiku"] {
        if let Some(version) = s.strip_prefix(&format!("claude-{}-", family.to_lowercase())) {
            return format!("{family} {}", version.replace('-', "."));
        }
    }
    visible(s)
}

pub fn permission(call: &Call) -> String {
    permission_for(call, &[])
}

pub fn permission_for(call: &Call, bridges: &[armageddon_proto::local_api::Bridge]) -> String {
    match call {
        Call::Bridge { bridge, kind, .. } => {
            let display = crate::identity::display_name_for(bridge, bridges);
            let label = bridges
                .iter()
                .find(|b| &b.id == bridge)
                .and_then(|b| b.hello.as_ref())
                .and_then(|h| h.request_kinds.iter().find(|k| k.kind == kind.as_str()))
                .and_then(|k| k.label.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match label {
                Some(label) => format!("{display}: {}", visible(label)),
                None => format!("run a {display} {}", kind.as_str()),
            }
        }
        Call::Bash { .. } => "run a command".into(),
        Call::File {
            old_chars: Some(_), ..
        } => "edit a file".into(),
        Call::File { .. } => "write a file".into(),
        Call::Other { .. } => "use a tool".into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Dot,
    Spinner,
    Hollow,
    Done,
    Failed,
    Live,
    Paused,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Needs,
    Accent,
    Failed,
    Muted,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Status {
    pub glyph: Glyph,
    pub word: &'static str,
    pub tone: Tone,
    pub detail: String,
    pub code: Option<String>,
}

pub fn status(state: &SessionState) -> Status {
    let mut code = None;
    let (glyph, word, tone, detail) = match state {
        SessionState::NeedsYou { ask } => (
            Glyph::Dot,
            "Needs you",
            Tone::Needs,
            match &ask.what {
                AskWhat::Permission(p) => format!("wants to {}", permission(&p.call)),
                AskWhat::Question(q) => visible(&q.question),
            },
        ),
        SessionState::Working { doing } => (
            Glyph::Spinner,
            "Working",
            Tone::Accent,
            match doing.as_deref() {
                Some(ToolCall::Bash { command }) => {
                    code = Some(visible(command));
                    "running".into()
                }
                Some(call) => {
                    let (verb, what) = tool(call, false);
                    code = what;
                    verb
                }
                None => String::new(),
            },
        ),
        SessionState::Idle => (Glyph::Hollow, "Idle", Tone::Muted, String::new()),
        SessionState::Live { .. } => (Glyph::Live, "Live", Tone::Muted, String::new()),
        SessionState::Done { summary } => (
            Glyph::Done,
            "Done",
            Tone::Muted,
            visible(summary.as_deref().unwrap_or_default()),
        ),
        SessionState::Stopped => (Glyph::Hollow, "Stopped by you", Tone::Muted, String::new()),
        SessionState::Queued { why, .. } => (
            Glyph::Paused,
            "Queued",
            Tone::Muted,
            match why {
                Held::AtOnce => "Waiting for a slot".into(),
                Held::DayBudget => "Daily budget reached".into(),
            },
        ),
        SessionState::Failed { why, .. } => (
            Glyph::Failed,
            "Failed",
            Tone::Failed,
            match why {
                Failure::Error { text } => visible(text),
                Failure::Budget { .. } => "Run budget reached".into(),
                Failure::Exited {
                    status: Some(n), ..
                } => format!("Exited with status {n}"),
                Failure::Exited {
                    signal: Some(n), ..
                } => format!("Stopped by signal {n}"),
                Failure::Exited { .. } => "Exited without a result".into(),
                Failure::ToolsLost => "Lost the connection to tools".into(),
                Failure::Interrupted => "Armageddon stopped during the run".into(),
            },
        ),
    };
    Status {
        glyph,
        word,
        tone,
        detail,
        code,
    }
}

/// The action, followed by an optional literal in the code face.
pub fn tool(call: &ToolCall, finished: bool) -> (String, Option<String>) {
    let verb = |past, now| if finished { past } else { now };
    let (words, code) = match call {
        ToolCall::Bash { command } => (verb("Ran", "running"), command.as_str()),
        ToolCall::Read { path } => (verb("Read", "reading"), path.as_str()),
        ToolCall::Grep { pattern } | ToolCall::Glob { pattern } => {
            (verb("Searched for", "searching for"), pattern.as_str())
        }
        ToolCall::Edit { path } => (verb("Edited", "editing"), path.as_str()),
        ToolCall::Write { path } => (verb("Wrote", "writing"), path.as_str()),
        ToolCall::BridgeRead { kind, .. } => (verb("Read", "reading"), kind.as_str()),
        ToolCall::BridgePropose { kind, .. } => (verb("Proposed", "proposing"), kind.as_str()),
        ToolCall::SpawnSubagent { label, .. } => (
            verb("Spawned subagent", "spawning subagent"),
            label.as_str(),
        ),
        ToolCall::ProposeSubagent { .. } => (verb("Proposed subagent", "proposing subagent"), ""),
        ToolCall::ProposeAddFolder { path, .. } => {
            (verb("Proposed folder", "proposing folder"), path.as_str())
        }
        ToolCall::ProposeArchiveWorkstream { .. } => (
            verb(
                "Proposed archiving workstream",
                "proposing to archive workstream",
            ),
            "",
        ),
        ToolCall::ProposeUnlinkEvents { count, .. } => (
            if *count == 1 {
                verb("Proposed unlinking 1 event", "proposing to unlink 1 event")
            } else {
                verb("Proposed unlinking events", "proposing to unlink events")
            },
            "",
        ),
        ToolCall::ProposeGuideline { .. } => {
            (verb("Proposed guideline", "proposing guideline"), "")
        }
        ToolCall::ProposePromise { .. } => (verb("Proposed promise", "proposing promise"), ""),
        ToolCall::ProposeGitPush { branch, .. } => {
            (verb("Proposed push", "proposing push"), branch.as_str())
        }
        ToolCall::Bridge { kind, params, .. } => match kind.as_str() {
            "search" => {
                if let Some(name) = params["scope"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("saved:"))
                {
                    (verb("Ran saved search", "running saved search"), name)
                } else {
                    (
                        verb("Searched for", "searching for"),
                        params["query"].as_str().unwrap_or_default(),
                    )
                }
            }
            "change.diff" => (
                verb("Compared", "comparing"),
                params["ref"].as_str().unwrap_or_default(),
            ),
            _ => (verb("Requested", "requesting"), kind.as_str()),
        },
        ToolCall::EventsSearch { query, .. } => (
            verb("Searched events for", "searching events for"),
            query.as_str(),
        ),
        ToolCall::EventsGet { .. } => (verb("Read events", "reading events"), ""),
        ToolCall::WorkstreamGet => (verb("Read workstream", "reading workstream"), ""),
        ToolCall::WorkstreamNote { .. } => (verb("Added a note", "adding a note"), ""),
        ToolCall::PinSet => (verb("Set a pin", "setting a pin"), ""),
        ToolCall::ProposeAction { .. } => (verb("Proposed an action", "proposing an action"), ""),
        ToolCall::Other { name, .. } => (verb("Ran", "running"), name.as_str()),
    };
    (words.into(), (!code.is_empty()).then(|| visible(code)))
}

pub fn outcome(call: &ToolCall, outcome: &Outcome) -> Option<String> {
    match outcome.status {
        OutcomeStatus::Denied => Some("denied".into()),
        OutcomeStatus::Cut => Some("interrupted".into()),
        OutcomeStatus::Error => Some(
            outcome
                .count
                .map_or_else(|| "failed".into(), |n| format!("{n} failed")),
        ),
        OutcomeStatus::Ok => {
            let n = outcome.count?;
            let noun = match call {
                ToolCall::Bridge { kind, .. } if kind.as_str() == "change.diff" => "file",
                ToolCall::Bridge { .. }
                | ToolCall::EventsGet { .. }
                | ToolCall::EventsSearch { .. } => "event",
                _ => "result",
            };
            let mut count = n.to_string();
            for i in (1..count.len()).rev().skip(2).step_by(3) {
                count.insert(i, ',');
            }
            Some(format!("{count} {noun}{}", if n == 1 { "" } else { "s" }))
        }
    }
}

pub fn history(ask: &AskRow) -> String {
    let kind = if matches!(ask.what, AskWhat::Permission(_)) {
        "Permission request"
    } else {
        "Question"
    };
    let answer = match &ask.state {
        AskState::Waiting => return format!("{kind} waiting"),
        AskState::Withdrawn { .. } => return format!("{kind} withdrawn"),
        AskState::Expired { .. } => return format!("{kind} expired"),
        AskState::Answered { answer, .. } => answer,
    };
    match (answer, &ask.what) {
        (Answer::Permission(c), AskWhat::Permission(p)) => {
            let what = permission(&p.call);
            let what = match p.call {
                Call::File {
                    old_chars: Some(_), ..
                } => "a file edit",
                Call::File { .. } => "a file write",
                Call::Other { .. } => "a tool call",
                _ => what.strip_prefix("run ").unwrap_or(&what),
            };
            match c {
                PermissionChoice::AllowOnce => format!("You allowed {what}"),
                PermissionChoice::AlwaysAllow => {
                    format!("You always allowed {what} in this workstream")
                }
                PermissionChoice::Deny => format!("You denied {what}"),
                PermissionChoice::DenyAndExplain { words } => {
                    format!("You denied {what}: {}", visible(words))
                }
            }
        }
        (Answer::Question(a), AskWhat::Question(q)) => {
            let text = match a {
                QuestionAnswer::Choice { index } => {
                    q.choices.get(*index as usize).map(|c| c.title.as_str())
                }
                QuestionAnswer::Words { text } => Some(text.as_str()),
            };
            text.map_or_else(
                || "You answered".into(),
                |t| format!("You answered: {}", visible(t)),
            )
        }
        _ => format!("{kind} answered"),
    }
}
