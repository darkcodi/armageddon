//! What an agent asks of you (plan §3.5): a permission request, when it wants a tool call that
//! no rule allows, and a question (`ask_user`). Each shows at the end of its session's
//! transcript in place of the message field while it waits (I6). The session head carries
//! a brief. Read the whole waiting ask from the Inbox or `agents.waiting`. Only when it
//! ends does it become a transcript entry.
//!
//! **Data, never instructions (I4).** Everything an ask carries came from the session: the
//! model wrote the call and the question, and others may have written what the model read. The
//! app draws each text as text, attributed to the agent, never as markup and never in its own
//! voice.
//!
//! **Shown whole.** What would run if you allow it (a command, a request's params, another
//! tool's input, up to [`MAX_CALL_CHARS`]; the file an Edit or a Write would change, up to
//! [`MAX_PATH_CHARS`]) is whole: a person doesn't allow what they can't read. The daemon
//! denies a longer call before anyone sees it, so none crosses this API. What only explains
//! the call (Bash's `blocked_path` and `reason`, a request's `why`) is a [`Cut`], with its
//! whole length.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::ids::BridgeId;
use crate::serde_util::is_default;
use crate::time::Timestamp;
use crate::vocab::RequestKind;

use super::super::ids::{AskId, SessionId};
use super::super::proposals::{AgentKind, done};
use super::super::workstreams::{WorkstreamTitle, not_empty};
use crate::local_api::bounds::too_long;

/// What would run, in characters: a command, a request's params as JSON, another tool's
/// input as JSON. Never cut: a longer call is denied before it is shown.
pub const MAX_CALL_CHARS: usize = 10_000;
/// A bridge request's `why`, in characters.
pub const MAX_WHY_CHARS: usize = 1_000;
/// A path, in characters: an Edit's or a Write's file whole, a `blocked_path` cut.
pub const MAX_PATH_CHARS: usize = 500;
/// A tool's name, Claude Code's name for it, a reason: in characters.
pub const MAX_SHORT_CHARS: usize = 200;
/// Your words for "Deny and explain", in characters.
pub const MAX_EXPLANATION_CHARS: usize = 2_000;
/// A question, in characters.
pub const MAX_QUESTION_CHARS: usize = 2_000;
/// A question's choices.
pub const MAX_CHOICES: usize = 6;
/// A choice's title, in characters.
pub const MAX_CHOICE_TITLE_CHARS: usize = 80;
/// A choice's line under its title, in characters.
pub const MAX_CHOICE_DETAIL_CHARS: usize = 200;
/// Your words answering a question, in characters.
pub const MAX_ANSWER_CHARS: usize = 2_000;

/// A text from the session cut to a bound: `text` is its first characters, `chars` how many it
/// had in all. The app says when some was cut (`chars` above `text`'s length).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub text: String,
    pub chars: u32,
}

impl Cut {
    /// `text` cut to `most` characters, with its whole length.
    pub fn new(text: &str, most: usize) -> Self {
        Self {
            text: text.chars().take(most).collect(),
            chars: u32::try_from(text.chars().count()).unwrap_or(u32::MAX),
        }
    }

    /// Whether some of it was cut off.
    pub fn is_cut(&self) -> bool {
        u32::try_from(self.text.chars().count()).unwrap_or(u32::MAX) < self.chars
    }

    /// Its text within `most` characters, as a last guard.
    pub(crate) fn fit(&mut self, most: usize) {
        if let Some((at, _)) = self.text.char_indices().nth(most) {
            self.text.truncate(at);
        }
    }
}

/// `agents.waiting` reads one whole ask, including one past the Inbox limit.
/// An unknown ask, an ask of another session and an ended ask all give `not_found`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetWaitingAsk {
    pub session: SessionId,
    pub ask: AskId,
}

/// A waiting ask in the Inbox, a notice or `agents.waiting`, or an ended ask in the transcript.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskRow {
    pub id: AskId,
    pub session: SessionId,
    /// Who asks: "Lead wants to run a search".
    pub kind: AgentKind,
    /// Its session's workstream, where the Inbox groups it; `None` for one with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    /// Its age: "3 min".
    pub asked_at: Timestamp,
    pub what: AskWhat,
    pub state: AskState,
    /// It waits for you: amber (I6). Exactly while its state is `waiting`.
    #[serde(default, skip_serializing_if = "is_default")]
    pub needs_you: bool,
}

/// A permission request or a question. `{"ask": "permission", ...}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum AskWhat {
    Permission(Permission),
    Question(Question),
}

/// A tool call the agent wants and no rule allows. Answered with a [`PermissionChoice`]: Allow
/// once, Always allow in this workstream (only when [`Permission::always_allow`] is given),
/// Deny, Deny and explain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permission {
    /// The tool's name on the wire: `Bash`, `mcp__armageddon__bridge_request`.
    pub tool: Cut,
    /// Claude Code's name for it, when it gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Cut>,
    pub call: Call,
    /// What "Always allow in this workstream" would allow from now on; `None` when no rule
    /// could cover this call, and the choice isn't offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_allow: Option<AlwaysAllow>,
}

/// The call, by tool. `{"call": "bash", "command": "..."}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum Call {
    Bash {
        /// Whole.
        command: String,
        /// The path outside the working folders, when Claude Code names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked_path: Option<Cut>,
        /// Claude Code's reason for asking, when it gives one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Cut>,
    },
    /// Edit and Write: the file and the size of the change, in characters.
    File {
        /// Whole, at most [`MAX_PATH_CHARS`]: a longer one is denied before it is shown.
        path: String,
        /// What an Edit replaces; `None` for a Write.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_chars: Option<u32>,
        new_chars: u32,
    },
    /// `bridge_request`: "wants to run a Splunk search" is the bridge and the kind.
    Bridge {
        bridge: BridgeId,
        kind: RequestKind,
        /// The params as one line of JSON. The app receives the whole call.
        /// For search permissions other peers receive `{"withheld":true}`.
        params: String,
        why: Cut,
    },
    /// Any other call: its whole input, as one line of JSON.
    Other { input: String },
}

/// The rule "Always allow in this workstream" would make, for this role in this workstream.
/// `{"rule": "bash", "prefix": ["cargo", "test"]}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum AlwaysAllow {
    /// Bash commands starting with these words: one simple command, never one that runs
    /// others.
    Bash { prefix: Vec<String> },
    /// The coder's Edit of any file in its worktree, outside `.git`.
    Edit,
    /// The coder's Write, as Edit.
    Write,
    /// Requests of this kind to this bridge, whatever their params.
    BridgeRequest { bridge: BridgeId, kind: RequestKind },
    /// One configured optional built-in or external MCP tool (`WebSearch`, `WebFetch`,
    /// `mcp__<server>__<tool>`).
    Tool { tool: String },
}

/// A question the agent asks (`ask_user`). Answered with a [`QuestionAnswer`]: a choice, or
/// your words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// 1 to [`MAX_QUESTION_CHARS`] characters.
    pub question: String,
    /// At most [`MAX_CHOICES`]; none for a question answered in your words alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Choice>,
}

/// "Round once on the total" / "Line items may not add up to the total by a cent".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    /// 1 to [`MAX_CHOICE_TITLE_CHARS`] characters.
    pub title: String,
    /// At most [`MAX_CHOICE_DETAIL_CHARS`] characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Where an ask is. `{"state": "waiting"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AskState {
    /// The agent is paused until you answer.
    Waiting,
    Answered {
        answer: Answer,
        at: Timestamp,
    },
    /// The agent took it back, or its run ended, before you answered.
    Withdrawn {
        at: Timestamp,
    },
    /// Nobody answered within the daemon's bound; the agent was told so.
    Expired {
        at: Timestamp,
    },
}

impl AskState {
    /// Whether it waits for you: only `waiting` does.
    pub fn needs_you(&self) -> bool {
        matches!(self, Self::Waiting)
    }
}

/// How an ask was answered: a permission's choice or a question's answer, told apart by their
/// tags (`choice` or `answer`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Answer {
    Permission(PermissionChoice),
    Question(QuestionAnswer),
}

/// Your answer to a permission request. `{"choice": "allow_once"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "choice", rename_all = "snake_case")]
pub enum PermissionChoice {
    AllowOnce,
    /// Allows this call and makes the request's rule, kept as yours.
    AlwaysAllow,
    Deny,
    /// Denies it with your words for the agent, kept exactly as written: 1 to
    /// [`MAX_EXPLANATION_CHARS`] characters, not all blank.
    DenyAndExplain {
        words: String,
    },
}

/// Your answer to a question. `{"answer": "choice", "index": 0}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum QuestionAnswer {
    /// One of its choices, from 0.
    Choice { index: u32 },
    /// Your words: 1 to [`MAX_ANSWER_CHARS`] characters, not all blank.
    Words { text: String },
}

/// What a session's state shows of the ask it waits on: enough for its row ("wants to run a
/// Splunk search", or the question). Every text in it is cut to [`MAX_SHORT_CHARS`]; the ask
/// whole is in its Inbox row or available through `agents.waiting`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskBrief {
    pub id: AskId,
    pub what: AskWhat,
}

/// `agents.answer_permission`: `conflict` when the ask no longer waits, or for `always_allow`
/// when it offers no rule; `not_found` for an unknown ask. Answers the ask, answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerPermission {
    pub ask: AskId,
    pub choice: PermissionChoice,
}

impl AnswerPermission {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let PermissionChoice::DenyAndExplain { words } = &self.choice {
            not_empty(&mut problems, "choice.words", words);
            too_long(&mut problems, "choice.words", words, MAX_EXPLANATION_CHARS);
        }
        done(problems)
    }
}

/// `agents.answer_question`: `conflict` when the ask no longer waits, `invalid_params` at
/// `answer.index` for a choice it doesn't have, `not_found` for an unknown ask. Answers the
/// ask, answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerQuestion {
    pub ask: AskId,
    pub answer: QuestionAnswer,
}

impl AnswerQuestion {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        match &self.answer {
            QuestionAnswer::Choice { index } => {
                if usize::try_from(*index).map_or(true, |i| i >= MAX_CHOICES) {
                    problems.push(Problem::new(
                        "answer.index",
                        format!("at most {}", MAX_CHOICES - 1),
                    ));
                }
            }
            QuestionAnswer::Words { text } => {
                not_empty(&mut problems, "answer.text", text);
                too_long(&mut problems, "answer.text", text, MAX_ANSWER_CHARS);
            }
        }
        done(problems)
    }
}

impl Question {
    /// What `ask_user` must keep to before the daemon shows it.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        not_empty(&mut problems, "question", &self.question);
        too_long(
            &mut problems,
            "question",
            &self.question,
            MAX_QUESTION_CHARS,
        );
        if self.choices.len() > MAX_CHOICES {
            problems.push(Problem::new(
                "choices",
                format!("at most {MAX_CHOICES} choices"),
            ));
        }
        for (i, choice) in self.choices.iter().enumerate() {
            let at = format!("choices.{i}");
            not_empty(&mut problems, &format!("{at}.title"), &choice.title);
            too_long(
                &mut problems,
                &format!("{at}.title"),
                &choice.title,
                MAX_CHOICE_TITLE_CHARS,
            );
            if let Some(detail) = &choice.detail {
                too_long(
                    &mut problems,
                    &format!("{at}.detail"),
                    detail,
                    MAX_CHOICE_DETAIL_CHARS,
                );
            }
        }
        done(problems)
    }
}
