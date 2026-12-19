//! The agents' bounds: what the daemon refuses, what `fit` cuts, and that the largest answers
//! come within a line.

use serde_json::{Value, json};

use super::asks::*;
use super::live::*;
use super::settings::*;
use super::transcript::*;
use super::*;
use crate::error::Problem;
use crate::local_api::bounds::json_len;
use crate::local_api::inbox::{Notice, NoticeKind};
use crate::local_api::topics::{Snapshot, Subscribed, Topic};
use crate::local_api::wire::MAX_LINE;

const T: &str = "2026-12-15T11:24:00Z";
const SES: &str = "ses_01JFN000000000000000CODER2";
const ASK: &str = "ask_01JFQ000000000000ROUNDING1";

/// A character JSON writes as six bytes (`\u0001`): the most a character can cost.
fn worst(chars: usize) -> String {
    "\u{1}".repeat(chars)
}

fn of<V: serde::de::DeserializeOwned>(value: Value) -> V {
    serde_json::from_value(value).unwrap()
}

fn paths(result: Result<(), Vec<Problem>>) -> Vec<String> {
    result
        .err()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.path)
        .collect()
}

#[test]
fn deny_and_explain_takes_1_to_2000_characters_not_all_blank() {
    let answer = |words: String| AnswerPermission {
        ask: ASK.parse().unwrap(),
        choice: PermissionChoice::DenyAndExplain { words },
    };
    assert_eq!(answer("x".repeat(2_000)).check(), Ok(()));
    assert_eq!(paths(answer("x".repeat(2_001)).check()), ["choice.words"]);
    assert_eq!(paths(answer(" \n".into()).check()), ["choice.words"]);
    assert_eq!(paths(answer(String::new()).check()), ["choice.words"]);
    for choice in [
        PermissionChoice::AllowOnce,
        PermissionChoice::AlwaysAllow,
        PermissionChoice::Deny,
    ] {
        let answer = AnswerPermission {
            ask: ASK.parse().unwrap(),
            choice,
        };
        assert_eq!(answer.check(), Ok(()));
    }
}

#[test]
fn a_question_is_answered_by_one_of_six_choices_or_1_to_2000_characters() {
    let answer = |answer| AnswerQuestion {
        ask: ASK.parse().unwrap(),
        answer,
    };
    assert_eq!(answer(QuestionAnswer::Choice { index: 5 }).check(), Ok(()));
    assert_eq!(
        paths(answer(QuestionAnswer::Choice { index: 6 }).check()),
        ["answer.index"]
    );
    assert_eq!(
        paths(answer(QuestionAnswer::Choice { index: u32::MAX }).check()),
        ["answer.index"]
    );
    let words = |text: String| answer(QuestionAnswer::Words { text });
    assert_eq!(words("x".repeat(2_000)).check(), Ok(()));
    assert_eq!(paths(words("x".repeat(2_001)).check()), ["answer.text"]);
    assert_eq!(paths(words("  ".into()).check()), ["answer.text"]);
}

#[test]
fn a_message_takes_1_to_20000_characters() {
    let message = |text: String| SendMessage {
        session: SES.parse().unwrap(),
        text,
    };
    assert_eq!(message("é".repeat(20_000)).check(), Ok(()));
    assert_eq!(paths(message("é".repeat(20_001)).check()), ["text"]);
    assert_eq!(paths(message("\t".into()).check()), ["text"]);
}

#[test]
fn a_question_keeps_to_what_ask_user_may_ask() {
    let choice = |title: &str, detail: Option<String>| Choice {
        title: title.into(),
        detail,
    };
    let mut question = Question {
        question: "x".repeat(2_000),
        choices: vec![choice("a", Some("d".repeat(200))); 6],
    };
    question.choices[0].title = "t".repeat(80);
    assert_eq!(question.check(), Ok(()));

    question.question = "x".repeat(2_001);
    question.choices.push(choice("seventh", None));
    question.choices[0].title = "t".repeat(81);
    question.choices[1].title = " ".into();
    question.choices[2].detail = Some("d".repeat(201));
    assert_eq!(
        paths(question.check()),
        [
            "question",
            "choices",
            "choices.0.title",
            "choices.1.title",
            "choices.2.detail"
        ]
    );
    let empty = Question {
        question: String::new(),
        choices: Vec::new(),
    };
    assert_eq!(paths(empty.check()), ["question"]);
}

#[test]
fn live_started_names_a_process() {
    let started = |pid| LiveStarted {
        session: SES.parse().unwrap(),
        live: "live_01JFQ0000000000000000LIVE1".parse().unwrap(),
        pid,
    };
    assert_eq!(started(2).check(), Ok(()));
    assert_eq!(started(u32::MAX).check(), Ok(()));
    assert_eq!(paths(started(1).check()), ["pid"]);
    assert_eq!(paths(started(0).check()), ["pid"]);
}

fn handover() -> LiveHandover {
    LiveHandover {
        live: "live_01JFQ0000000000000000LIVE1".parse().unwrap(),
        program: "/usr/bin/claude".into(),
        args: vec!["--resume".into(), "0d6b8f3e".into()],
        cwd: "/home/sam/src/pay/api".into(),
        env: vec![
            ("PATH".into(), "/usr/bin".into()),
            ("_A1".into(), String::new()),
        ],
    }
}

#[test]
fn a_handover_is_bounded_and_runs_nothing_it_cannot_name() {
    assert_eq!(handover().check(), Ok(()));

    let mut h = handover();
    h.args = vec!["a".into(); MAX_ARGS];
    assert_eq!(h.check(), Ok(()));
    h.args.push("a".into());
    assert_eq!(paths(h.check()), ["args"]);

    let mut h = handover();
    h.args = vec!["a".repeat(MAX_ARGS_BYTES / 2); 2];
    assert_eq!(h.check(), Ok(()));
    h.args[1].push('a');
    assert_eq!(paths(h.check()), ["args"]);

    let mut h = handover();
    h.program = "claude".into();
    h.cwd = format!("/{}", "a".repeat(MAX_PATH_BYTES));
    h.args[1] = "a\0b".into();
    assert_eq!(paths(h.check()), ["program", "cwd", "args.1"]);

    let mut h = handover();
    h.env = vec![("A".into(), String::new()); MAX_ENV];
    assert_eq!(h.check(), Ok(()));
    h.env.push(("B".into(), String::new()));
    assert_eq!(paths(h.check()), ["env"]);

    // Names and values together: a service's environment, never one without end.
    let mut h = handover();
    h.env = vec![("A".into(), "v".repeat(MAX_ENV_BYTES / 2 - 1)); 2];
    assert_eq!(h.check(), Ok(()));
    h.env[1].0.push('B');
    assert_eq!(paths(h.check()), ["env"]);

    let mut h = handover();
    h.env = vec![
        ("1A".into(), String::new()),
        ("A-B".into(), String::new()),
        (String::new(), String::new()),
        ("A=B".into(), String::new()),
        ("OK".into(), "a\0".into()),
    ];
    assert_eq!(
        paths(h.check()),
        ["env.0.0", "env.1.0", "env.2.0", "env.3.0", "env.4.1"]
    );
}

fn settings() -> AgentSettings {
    AgentSettings {
        investigator_ask: Vec::new(),
        triage_timing: TriageTiming::default(),
        revision: 4,
        roles: AgentRole::ALL
            .iter()
            .map(|&role| RoleSettings {
                role,
                model: "opus".parse().unwrap(),
                at_once: 1,
                per_run_micros: None,
                per_day_micros: None,
            })
            .collect(),
        total: TotalSettings {
            at_once: 6,
            per_day_micros: None,
        },
    }
}

#[test]
fn the_settings_hold_each_role_once_within_the_governor_s_bounds() {
    let put = |settings| PutAgentSettings { settings };
    assert_eq!(put(settings()).check(), Ok(()));

    let mut s = settings();
    s.roles[0].at_once = 0;
    s.roles[1].at_once = MAX_ROLE_AT_ONCE;
    s.roles[2].per_run_micros = Some(MIN_BUDGET_MICROS);
    s.roles[3].per_run_micros = Some(MAX_RUN_BUDGET_MICROS);
    s.roles[4].per_day_micros = Some(MAX_DAY_BUDGET_MICROS);
    s.total.at_once = MAX_TOTAL_AT_ONCE;
    s.total.per_day_micros = Some(MIN_BUDGET_MICROS);
    assert_eq!(put(s).check(), Ok(()));

    let mut s = settings();
    s.roles[1].at_once = MAX_ROLE_AT_ONCE + 1;
    s.roles[2].per_run_micros = Some(MIN_BUDGET_MICROS - 1);
    s.roles[3].per_run_micros = Some(MAX_RUN_BUDGET_MICROS + 1);
    s.roles[4].per_day_micros = Some(MAX_DAY_BUDGET_MICROS + 1);
    s.total.at_once = 0;
    s.total.per_day_micros = Some(0);
    assert_eq!(
        paths(put(s).check()),
        [
            "settings.roles.1.at_once",
            "settings.roles.2.per_run_micros",
            "settings.roles.3.per_run_micros",
            "settings.roles.4.per_day_micros",
            "settings.total.at_once",
            "settings.total.per_day_micros"
        ]
    );

    let mut s = settings();
    s.total.at_once = MAX_TOTAL_AT_ONCE + 1;
    s.roles[6] = s.roles[0].clone();
    assert_eq!(
        paths(put(s).check()),
        [
            "settings.roles.6.role",
            "settings.roles",
            "settings.total.at_once"
        ]
    );
}

#[test]
fn a_model_is_a_short_name_claude_code_takes() {
    for good in [
        "opus",
        "claude-opus-5-5",
        "claude-sonnet-5-5[1m]",
        "us.anthropic.x:0",
    ] {
        assert!(good.parse::<ModelName>().is_ok(), "{good}");
    }
    // A leading dash would read as a flag of claude's.
    for bad in [
        "",
        "opus 5",
        "opus\n",
        "--dangerously-skip-permissions",
        "-x",
        ".x",
        &"a".repeat(101),
    ] {
        assert!(bad.parse::<ModelName>().is_err(), "{bad:?}");
    }
    assert!("a".repeat(100).parse::<ModelName>().is_ok());
}

#[test]
fn a_session_s_topic_is_agent_and_its_id() {
    let topic: Topic = format!("agent:{SES}").parse().unwrap();
    assert_eq!(topic, Topic::Agent(SES.parse().unwrap()));
    assert_eq!(topic.to_string(), format!("agent:{SES}"));
    assert_eq!("agents".parse::<Topic>().unwrap(), Topic::Agents);
    assert!("agent:".parse::<Topic>().is_err());
    assert!("agent:ses_1".parse::<Topic>().is_err());
    assert!(
        "agent:ws_01JFW000000000000000CHK231"
            .parse::<Topic>()
            .is_err()
    );
}

fn largest_call() -> Call {
    Call::Bash {
        command: worst(MAX_CALL_CHARS),
        blocked_path: Some(Cut::new(&worst(MAX_PATH_CHARS), MAX_PATH_CHARS)),
        reason: Some(Cut::new(&worst(MAX_SHORT_CHARS), MAX_SHORT_CHARS)),
    }
}

/// The largest ask there is: a whole command of [`MAX_CALL_CHARS`], every text at its bound,
/// every character six bytes of JSON.
pub(crate) fn largest_ask() -> AskRow {
    AskRow {
        id: ASK.parse().unwrap(),
        session: SES.parse().unwrap(),
        role: AgentRole::Coder,
        workstream: Some(WorkstreamTitle {
            id: "ws_01JFW000000000000000000BMN".parse().unwrap(),
            title: worst(MAX_LABEL_CHARS),
        }),
        asked_at: T.parse().unwrap(),
        what: AskWhat::Permission(Permission {
            tool: Cut::new(&worst(MAX_SHORT_CHARS), MAX_SHORT_CHARS),
            display_name: Some(Cut::new(&worst(MAX_SHORT_CHARS), MAX_SHORT_CHARS)),
            call: largest_call(),
            always_allow: Some(AlwaysAllow::Bash {
                prefix: vec![worst(1); MAX_CALL_CHARS / 2],
            }),
        }),
        state: AskState::Answered {
            answer: Answer::Permission(PermissionChoice::DenyAndExplain {
                words: worst(MAX_EXPLANATION_CHARS),
            }),
            at: T.parse().unwrap(),
        },
        needs_you: false,
    }
}

fn largest_session() -> SessionBrief {
    let mut ask = largest_ask();
    ask.what = AskWhat::Question(Question {
        question: worst(MAX_QUESTION_CHARS),
        choices: vec![
            Choice {
                title: worst(MAX_CHOICE_TITLE_CHARS),
                detail: Some(worst(MAX_CHOICE_DETAIL_CHARS)),
            };
            MAX_CHOICES
        ],
    });
    let mut permission = largest_ask();
    permission.state = AskState::Waiting;
    SessionBrief {
        id: SES.parse().unwrap(),
        role: AgentRole::Coder,
        automatic_review: false,
        automatic_incident: false,
        workstream: Some(WorkstreamTitle {
            id: "ws_01JFW000000000000000000BMN".parse().unwrap(),
            title: worst(MAX_LABEL_CHARS),
        }),
        model: "a".repeat(100).parse().unwrap(),
        state: SessionState::NeedsYou {
            ask: Box::new(AskBrief::of(&permission)),
        },
        started_at: T.parse().unwrap(),
        ended_at: Some(T.parse().unwrap()),
        ran_ms: u64::MAX,
        running_since: Some(T.parse().unwrap()),
        cost_micros: Some(u64::MAX),
    }
}

fn largest_entries() -> Vec<Entry> {
    let entry = |what| Entry {
        n: u64::MAX,
        at: T.parse().unwrap(),
        what,
    };
    let line = DiffLine {
        old: Some(u32::MAX),
        new: Some(u32::MAX),
        text: worst(MAX_DIFF_LINE_CHARS),
    };
    vec![
        entry(EntryWhat::Words {
            text: worst(MAX_WORDS_CHARS),
        }),
        entry(EntryWhat::You {
            text: worst(MAX_MESSAGE_CHARS),
        }),
        entry(EntryWhat::Ask {
            ask: Box::new(largest_ask()),
        }),
        entry(EntryWhat::Tool {
            call: ToolCall::Bash {
                command: worst(MAX_COMMAND_CHARS),
            },
            outcome: Some(Outcome {
                status: OutcomeStatus::Error,
                count: Some(u64::MAX),
                exit: Some(i32::MIN),
            }),
            took_ms: Some(u64::MAX),
        }),
        entry(EntryWhat::Diff(Diff {
            path: worst(MAX_TOOL_PATH_CHARS),
            source: DiffSource::Change {
                label: worst(MAX_LABEL_CHARS),
            },
            hunks: (0..MAX_DIFF_HUNKS)
                .map(|_| Hunk {
                    lines: vec![line.clone(); MAX_DIFF_LINES / MAX_DIFF_HUNKS],
                })
                .collect(),
            cut: true,
        })),
    ]
}

#[test]
fn the_largest_entry_fits_a_page_whole() {
    for entry in largest_entries() {
        let mut fitted = entry.clone();
        fitted.fit();
        assert_eq!(fitted, entry, "at its bounds, fit changes nothing");
        let mut page = TranscriptPage {
            entries: vec![entry],
            next: Some("c".repeat(512).parse().unwrap()),
        };
        assert_eq!(page.fit(), 0);
        assert!(json_len(&page) <= MAX_PAGE_BYTES);
    }
}

#[test]
fn a_session_of_the_largest_entries_is_within_a_line_its_oldest_left_out() {
    let entries: Vec<_> = largest_entries()
        .into_iter()
        .cycle()
        .take(SESSION_ENTRIES as usize)
        .collect();
    let mut session = AgentSession {
        head: largest_session(),
        entries,
        next: None,
    };
    let left_out = session.fit();
    assert!(left_out > 0);
    assert_eq!(
        session.entries.len() + left_out as usize,
        SESSION_ENTRIES as usize
    );
    assert!(json_len(&session) <= MAX_PAGE_BYTES);
    let id = session.head.id.clone();
    let line = Subscribed::new(u64::MAX, &Snapshot::Agent(id, Box::new(session))).unwrap();
    assert!(json_len(&line) + 64 <= MAX_LINE);
}

#[test]
fn the_largest_agents_list_is_within_a_line() {
    // Past MAX_CURRENT, the oldest current ones are counted; past the bytes, the oldest
    // ended ones go first, and every current one kept stays.
    let mut list = AgentList {
        current: vec![largest_session(); MAX_CURRENT + 10],
        current_more: 0,
        earlier: vec![largest_session(); 3_000],
        next: Some("c".repeat(512).parse().unwrap()),
    };
    let earlier_left = list.fit();
    assert_eq!(list.current.len(), MAX_CURRENT);
    assert_eq!(list.current_more, 10);
    assert!(earlier_left > 0);
    assert_eq!(list.earlier.len() + earlier_left as usize, 3_000);
    assert!(json_len(&list) <= MAX_PAGE_BYTES);
    let line = Subscribed::new(u64::MAX, &Snapshot::Agents(Box::new(list))).unwrap();
    assert!(json_len(&line) + 64 <= MAX_LINE);

    let mut page = AgentPage {
        sessions: vec![largest_session(); 200],
        next: None,
    };
    let left = page.fit();
    assert_eq!(page.sessions.len() + left as usize, 200);
    assert!(json_len(&page) <= MAX_PAGE_BYTES);
}

fn small_list(n: usize, current_more: u32) -> AgentList {
    let mut session: SessionBrief = of(json!({"id": SES, "role": "coder", "model": "short",
        "state": {"state": "idle"}, "started_at": T, "ran_ms": 0}));
    let mut current = vec![session.clone(); n];
    current[0].ran_ms = 1;
    session.state = SessionState::Stopped;
    AgentList {
        current,
        current_more,
        earlier: vec![session],
        next: None,
    }
}

#[test]
fn omitted_current_sessions_at_the_cap() {
    for room in 0..=3 {
        let mut list = small_list(MAX_CURRENT + 2, u32::MAX - room);
        assert_eq!(list.fit(), 0);
        assert_eq!(
            list,
            small_list(MAX_CURRENT, u32::MAX - room.saturating_sub(2))
        );
    }
}

#[test]
fn omitted_current_sessions_at_the_byte_budget() {
    for room in 0..=3 {
        let mut list = small_list(3, u32::MAX - room);
        let mut expected = small_list(1, u32::MAX - room.saturating_sub(2));
        expected.earlier.clear();
        assert_eq!(list.fit_with_budget(json_len(&expected)), 1);
        assert_eq!(list, expected);
    }
}

#[test]
fn omitted_current_sessions_count_towards_the_budget() {
    for (n, before, after) in [(2, 0, 1), (2, 9, 10), (3, 9, 11)] {
        let mut expected = small_list(1, after);
        expected.earlier.clear();
        let mut list = small_list(n, before);
        let budget = json_len(&expected);
        assert_eq!(list.fit_with_budget(budget), 1);
        assert_eq!(list, expected);
        assert_eq!(list.fit_with_budget(budget), 0);
    }
}

#[test]
fn omitted_current_sessions_include_the_new_count_in_the_budget() {
    let mut list = small_list(3, 0);
    let mut two = small_list(2, 0);
    two.earlier.clear();
    let budget = json_len(&two) + 1;
    assert_eq!(list.fit_with_budget(budget), 1);
    assert!(json_len(&list) <= budget);
    assert_eq!((list.current.len(), list.current_more), (1, 2));
}

#[test]
fn fit_cuts_what_came_over_its_bounds() {
    let mut entry = Entry {
        n: 1,
        at: T.parse().unwrap(),
        what: EntryWhat::Words {
            text: "w".repeat(MAX_WORDS_CHARS + 5),
        },
    };
    entry.fit();
    let EntryWhat::Words { text } = &entry.what else {
        panic!("another variant")
    };
    assert_eq!(text.chars().count(), MAX_WORDS_CHARS);
    assert!(text.ends_with('…'));

    let line = |n| DiffLine {
        old: Some(n),
        new: None,
        text: "l".repeat(MAX_DIFF_LINE_CHARS + 1),
    };
    let mut diff = Entry {
        n: 2,
        at: T.parse().unwrap(),
        what: EntryWhat::Diff(Diff {
            path: "p".repeat(MAX_TOOL_PATH_CHARS + 1),
            source: DiffSource::Worktree,
            hunks: (0..MAX_DIFF_HUNKS as u32 + 3)
                .map(|n| Hunk {
                    lines: vec![line(n); 20],
                })
                .collect(),
            cut: false,
        }),
    };
    diff.fit();
    let EntryWhat::Diff(diff) = &diff.what else {
        panic!("another variant")
    };
    assert!(diff.cut);
    assert_eq!(diff.path.chars().count(), MAX_TOOL_PATH_CHARS);
    let lines: usize = diff.hunks.iter().map(|h| h.lines.len()).sum();
    assert_eq!(lines, MAX_DIFF_LINES, "the first lines, up to the bound");
    assert_eq!(diff.hunks.len(), MAX_DIFF_LINES / 20, "no hunk left empty");
    assert!(
        diff.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .all(|l| l.text.chars().count() == MAX_DIFF_LINE_CHARS)
    );

    let mut call = ToolCall::Bridge {
        bridge: "splunk".parse().unwrap(),
        kind: "search".parse().unwrap(),
        params: json!({"query": "q".repeat(5_000)}),
        params_cut: false,
    };
    call.fit();
    let ToolCall::Bridge {
        params, params_cut, ..
    } = &call
    else {
        panic!("another variant")
    };
    assert!(*params_cut);
    assert!(json_len(params) <= crate::local_api::bounds::GIST_BYTES);
}

#[test]
fn a_brief_of_an_ask_is_short_and_offers_nothing() {
    let mut ask = largest_ask();
    ask.what = AskWhat::Permission(Permission {
        tool: Cut::new("Bash", MAX_SHORT_CHARS),
        display_name: None,
        call: Call::Bash {
            command: "c".repeat(MAX_CALL_CHARS),
            blocked_path: Some(Cut::new(&"p".repeat(MAX_PATH_CHARS), MAX_PATH_CHARS)),
            reason: None,
        },
        always_allow: Some(AlwaysAllow::Edit),
    });
    let brief = AskBrief::of(&ask);
    let AskWhat::Permission(p) = &brief.what else {
        panic!("another variant")
    };
    assert_eq!(p.always_allow, None);
    let Call::Bash {
        command,
        blocked_path,
        ..
    } = &p.call
    else {
        panic!("another variant")
    };
    assert_eq!(command.chars().count(), MAX_SHORT_CHARS);
    assert_eq!(
        blocked_path.as_ref().unwrap().text.chars().count(),
        MAX_SHORT_CHARS
    );
    assert_eq!(blocked_path.as_ref().unwrap().chars, MAX_PATH_CHARS as u32);

    // A question's brief: the question cut, no choices.
    let mut question = largest_ask();
    question.what = AskWhat::Question(Question {
        question: "q".repeat(MAX_QUESTION_CHARS),
        choices: vec![
            Choice {
                title: "t".into(),
                detail: None,
            };
            2
        ],
    });
    let AskWhat::Question(q) = AskBrief::of(&question).what else {
        panic!("another variant")
    };
    assert_eq!(q.question.chars().count(), MAX_SHORT_CHARS);
    assert!(q.choices.is_empty());

    // An ask's own call is never cut: what would run is shown whole.
    let mut whole = ask.clone();
    whole.fit();
    assert_eq!(whole, ask);
}

/// The file an Edit or a Write would change is what you allow: whole in the ask, cut only in
/// its brief.
#[test]
fn a_file_ask_shows_its_path_whole() {
    let mut ask = largest_ask();
    ask.what = AskWhat::Permission(Permission {
        tool: Cut::new("Write", MAX_SHORT_CHARS),
        display_name: None,
        call: Call::File {
            path: worst(MAX_PATH_CHARS),
            old_chars: None,
            new_chars: u32::MAX,
        },
        always_allow: Some(AlwaysAllow::Write),
    });
    let mut whole = ask.clone();
    whole.fit();
    assert_eq!(whole, ask);
    let AskWhat::Permission(Permission {
        call: Call::File { path, .. },
        ..
    }) = AskBrief::of(&ask).what
    else {
        panic!("another variant")
    };
    assert_eq!(path.chars().count(), MAX_SHORT_CHARS);
    assert!(path.ends_with('…'));
}

#[test]
fn an_other_tool_s_name_is_cut_to_its_bound() {
    let mut call = ToolCall::Other {
        name: "n".repeat(MAX_TOOL_NAME_CHARS + 1),
        input: json!({}),
        input_cut: false,
    };
    call.fit();
    let ToolCall::Other { name, .. } = &call else {
        panic!("another variant")
    };
    assert_eq!(name.chars().count(), MAX_TOOL_NAME_CHARS);
    assert!(name.ends_with('…'));
    let mut fits = ToolCall::Other {
        name: "n".repeat(MAX_TOOL_NAME_CHARS),
        input: json!({}),
        input_cut: false,
    };
    let before = fits.clone();
    fits.fit();
    assert_eq!(fits, before);
}

#[test]
fn a_cut_knows_its_whole_length() {
    let cut = Cut::new("abcdé", 3);
    assert_eq!(
        cut,
        Cut {
            text: "abc".into(),
            chars: 5
        }
    );
    assert!(cut.is_cut());
    assert!(!Cut::new("abc", 3).is_cut());
}

#[test]
fn a_proposal_s_notice_reads_and_writes_as_it_always_has() {
    let brief = json!({"id": "prop_01JFP000000000000000000005", "created_at": T,
        "what": {"type": "action", "bridge": "slack", "kind": "message.react", "revision": 1,
            "gist": {"emoji": "eyes"}},
        "state": {"state": "pending"}, "needs_you": true});
    let old = json!({"at": T, "what": "sent", "proposal": brief});
    let notice: Notice = of(old.clone());
    assert!(matches!(
        &notice,
        Notice::About {
            what: NoticeKind::Sent,
            ..
        }
    ));
    assert_eq!(serde_json::to_value(&notice).unwrap(), old);
    assert_eq!(notice.at(), T.parse().unwrap());
    let made = Notice::about(NoticeKind::Sent, T.parse().unwrap(), of(brief.clone()));
    assert_eq!(made, notice);

    let asked = Notice::asked(T.parse().unwrap(), largest_ask());
    let value = serde_json::to_value(&asked).unwrap();
    assert_eq!(value["what"], "asked");
    assert_eq!(of::<Notice>(value), asked);

    // Neither shape alone: a proposal's kind with an ask, or `asked` with a proposal.
    let mixed = json!({"at": T, "what": "asked", "proposal": brief});
    assert!(serde_json::from_value::<Notice>(mixed).is_err());
}

#[test]
fn too_many_roles_stop_before_individual_checks() {
    let mut s = settings();
    s.roles[0].at_once = u32::MAX;
    s.roles.push(s.roles[0].clone());
    assert_eq!(
        paths(PutAgentSettings { settings: s }.check()),
        ["settings.roles"]
    );
}

#[test]
fn investigator_asks_are_optional_and_each_bridge_occurs_once() {
    let mut s = settings();
    let old = serde_json::to_value(&s).unwrap();
    assert!(old.get("investigator_ask").is_none());
    assert_eq!(of::<AgentSettings>(old), s);
    s.investigator_ask.push("jira".parse().unwrap());
    assert_eq!(of::<AgentSettings>(json!(s)), s);
    assert!(
        PutAgentSettings {
            settings: s.clone()
        }
        .check()
        .is_ok()
    );
    s.investigator_ask.push("jira".parse().unwrap());
    assert_eq!(
        paths(PutAgentSettings { settings: s }.check()),
        ["settings.investigator_ask"]
    );
}

#[test]
fn triage_timing_defaults_round_trip_and_bounds() {
    assert_eq!(
        TriageTiming::default(),
        TriageTiming {
            debounce_seconds: DEFAULT_TRIAGE_DEBOUNCE_SECS,
            cooldown_seconds: DEFAULT_TRIAGE_COOLDOWN_SECS,
            fast_lane_cooldown_seconds: Some(DEFAULT_TRIAGE_FAST_LANE_COOLDOWN_SECS),
        }
    );

    // Legacy JSON omitting fields deserializes to the defaults (including Some(30)).
    assert_eq!(of::<TriageTiming>(json!({})), TriageTiming::default());

    // Explicit `None` must serialize as `null` so it round-trips as `None` rather than `Some(30)`.
    let disabled_fast = TriageTiming {
        debounce_seconds: DEFAULT_TRIAGE_DEBOUNCE_SECS,
        cooldown_seconds: DEFAULT_TRIAGE_COOLDOWN_SECS,
        fast_lane_cooldown_seconds: None,
    };
    let wire = serde_json::to_value(&disabled_fast).unwrap();
    assert_eq!(
        wire,
        json!({
            "debounce_seconds": 20,
            "cooldown_seconds": 300,
            "fast_lane_cooldown_seconds": null
        })
    );
    assert_eq!(of::<TriageTiming>(wire), disabled_fast);

    // Legacy AgentSettings JSON without `triage_timing` defaults cleanly, default
    // `triage_timing` is omitted on serialization, and non-default `triage_timing`
    // (including fast_lane = None) round-trips intact.
    let mut s = settings();
    let default_wire = serde_json::to_value(&s).unwrap();
    assert!(default_wire.get("triage_timing").is_none());
    assert_eq!(of::<AgentSettings>(default_wire), s);

    s.triage_timing = disabled_fast;
    let custom_wire = serde_json::to_value(&s).unwrap();
    assert_eq!(
        custom_wire["triage_timing"]["fast_lane_cooldown_seconds"],
        Value::Null
    );
    assert_eq!(of::<AgentSettings>(custom_wire), s);

    // Boundary checks: valid extremes pass.
    for timing in [
        TriageTiming {
            debounce_seconds: MIN_TRIAGE_DEBOUNCE_SECS,
            cooldown_seconds: 0,
            fast_lane_cooldown_seconds: None,
        },
        TriageTiming {
            debounce_seconds: MAX_TRIAGE_DEBOUNCE_SECS,
            cooldown_seconds: MAX_TRIAGE_COOLDOWN_SECS,
            fast_lane_cooldown_seconds: Some(MAX_TRIAGE_COOLDOWN_SECS),
        },
        TriageTiming {
            debounce_seconds: DEFAULT_TRIAGE_DEBOUNCE_SECS,
            cooldown_seconds: 10,
            fast_lane_cooldown_seconds: Some(0),
        },
    ] {
        let mut s = settings();
        s.triage_timing = timing;
        assert_eq!(PutAgentSettings { settings: s }.check(), Ok(()));
    }

    // Invalid bounds report their exact paths.
    let mut s = settings();
    s.triage_timing = TriageTiming {
        debounce_seconds: MIN_TRIAGE_DEBOUNCE_SECS - 1,
        cooldown_seconds: MAX_TRIAGE_COOLDOWN_SECS + 1,
        fast_lane_cooldown_seconds: Some(MAX_TRIAGE_COOLDOWN_SECS + 1),
    };
    assert_eq!(
        paths(PutAgentSettings { settings: s }.check()),
        [
            "settings.triage_timing.debounce_seconds",
            "settings.triage_timing.cooldown_seconds",
            "settings.triage_timing.fast_lane_cooldown_seconds",
        ]
    );

    let mut s = settings();
    s.triage_timing.debounce_seconds = MAX_TRIAGE_DEBOUNCE_SECS + 1;
    assert_eq!(
        paths(PutAgentSettings { settings: s }.check()),
        ["settings.triage_timing.debounce_seconds"]
    );
}

mod assistant_wire {
    use super::{Entry, EntryWhat, SES, T, Value, json, json_len, of, paths};
    use crate::local_api::agents::assistant::*;
    use crate::local_api::{Params, Request};

    const PROP: &str = "prop_01JFP000000000000000000001";
    const WS: &str = "ws_01JFW000000000000000CHK231";

    #[test]
    fn a_first_question_and_followups_keep_exact_text_and_explicit_context() {
        let none: Assistant = of(json!({}));
        assert!(none.session.is_none());
        for selection in [
            json!({"selection":"none"}),
            json!({"selection":"proposal","id":PROP,"revision":1}),
            json!({"selection":"workstream","id":WS}),
        ] {
            let request = json!({"key":"fresh","turn":{"turn":"question",
                "text":"  界\nwhy?  ","selection":selection}});
            let mut ask: Ask = of(request.clone());
            assert!(ask.check().is_ok());
            assert_eq!(serde_json::to_value(&ask).unwrap(), request);
            ask.expected_session = Some(SES.parse().unwrap());
            let again: Ask = of(serde_json::to_value(&ask).unwrap());
            assert_eq!(again, ask);
            assert!(again.check().is_ok());
        }
        for turn in [
            json!({"turn":"question","text":"q"}),
            json!({"turn":"question","text":"q","selection":null}),
            json!({"turn":"walkthrough","proposal":PROP}),
            json!({"turn":"walkthrough","proposal":"bad","revision":1}),
        ] {
            assert!(serde_json::from_value::<Ask>(json!({"key":"k","turn":turn})).is_err());
        }
    }

    #[test]
    fn questions_and_walkthroughs_are_bounded_and_path_specific() {
        let mut ask: Ask = of(json!({"key":"  ","turn":{"turn":"question","text":"\t",
            "selection":{"selection":"proposal","id":PROP,"revision":0}}}));
        assert_eq!(
            paths(ask.check()),
            ["key", "turn.text", "turn.selection.revision"]
        );
        ask.key = "a".repeat(512).try_into().unwrap();
        ask.turn = AskTurn::Question {
            text: "é".repeat(MAX_QUESTION_CHARS),
            selection: AskSelection::None,
        };
        assert!(ask.check().is_ok());
        if let AskTurn::Question { text, .. } = &mut ask.turn {
            text.push('界');
        }
        assert_eq!(paths(ask.check()), ["turn.text"]);
        ask.turn = AskTurn::Walkthrough {
            proposal: PROP.parse().unwrap(),
            revision: 0,
        };
        assert_eq!(paths(ask.check()), ["turn.revision"]);
        ask.turn = AskTurn::Walkthrough {
            proposal: PROP.parse().unwrap(),
            revision: 1,
        };
        assert!(ask.check().is_ok());
        let back: Ask = of(serde_json::to_value(&ask).unwrap());
        assert_eq!(back, ask);
    }

    #[test]
    fn malformed_params_never_echo_the_input() {
        for (method, params) in [
            (
                "agents.ask",
                json!({"key":"k","turn":{"turn":"private-marker"}}),
            ),
            (
                "agents.ask",
                json!({"key":"k","turn":{"turn":"question","text":"q","selection":{"selection":"private-marker"}}}),
            ),
            (
                "agents.ask_details",
                json!({"session":SES,"entries":["private-marker"]}),
            ),
            ("agents.assistant", json!("private-marker")),
        ] {
            let r: Request = of(json!({"id":1,"method":method,"params":params}));
            let e = Params::parse(&r).unwrap_err();
            assert!(
                !serde_json::to_string(&e)
                    .unwrap()
                    .contains("private-marker")
            );
        }
    }

    #[test]
    fn only_a_numbered_persons_entry_is_a_receipt() {
        let mut receipt =
            json!({"session":SES,"entry":{"n":2,"at":T,"what":{"entry":"you","text":"why?"}}});
        let mut ok: AskReceipt = of(receipt.clone());
        assert_eq!(serde_json::to_value(&ok).unwrap(), receipt);
        ok.entry.what = EntryWhat::Words {
            text: "agent".into(),
        };
        assert!(serde_json::to_value(ok).is_err());
        receipt["entry"]["what"]["entry"] = json!("words");
        assert!(serde_json::from_value::<AskReceipt>(receipt.clone()).is_err());
        receipt["entry"]["what"]["entry"] = json!("you");
        receipt["entry"]["n"] = json!(0);
        assert!(serde_json::from_value::<AskReceipt>(receipt).is_err());
    }

    fn request(entries: Vec<u64>) -> GetAskDetails {
        GetAskDetails {
            session: SES.parse().unwrap(),
            entries,
        }
    }

    #[test]
    fn a_page_names_distinct_positive_numbers_and_only_its_own_session() {
        assert_eq!(paths(request(vec![]).check()), ["entries"]);
        assert_eq!(
            paths(request(vec![0, 5, 5]).check()),
            ["entries[0]", "entries[2]"]
        );
        assert_eq!(
            paths(request(vec![0; MAX_ASK_ENTRIES + 1]).check()),
            ["entries"]
        );
        assert!(request((1..=50).collect()).check().is_ok());
        let mut page: AskDetails = of(json!({"session":SES,"details":[
            {"detail":"question","n":1,"selection":{"selection":"workstream","id":WS}},
            {"detail":"answer","n":3,"question_n":1}
        ]}));
        assert!(page.check_for(&request(vec![3, 2, 1])).is_ok());
        assert!(page.check_for(&request(vec![2, 1])).is_err());
        page.details.remove(0);
        assert!(page.check_for(&request(vec![3])).is_ok());
        page.session = "ses_01JFN00000000000ASSISTANT1".parse().unwrap();
        assert!(page.check_for(&request(vec![3])).is_err());
        page.details.push(page.details[0].clone());
        assert!(serde_json::to_value(page).is_err());
    }

    fn answer() -> Value {
        json!({"detail":"answer","n":4,"question_n":1})
    }
    fn bad(details: Value) {
        assert!(
            serde_json::from_value::<AskDetails>(json!({"session":SES,"details":details})).is_err()
        );
    }

    #[test]
    fn no_repeated_entries_answers_or_impossible_revisions() {
        bad(json!([answer(), answer()]));
        bad(json!([answer(),{"detail":"answer","n":5,"question_n":1}]));
        bad(json!([answer(),{"detail":"answer","n":5,"question_n":4}]));
        bad(json!([{"detail":"walkthrough","n":1,"proposal":PROP,"revision":0}]));
        bad(json!([{"detail":"question","n":0,"selection":{"selection":"none"}}]));
        bad(
            json!([{"detail":"question","n":1,"selection":{"selection":"proposal","id":PROP,"revision":0}}]),
        );
        for q in [0, 4, 5] {
            bad(json!([{"detail":"answer","n":4,"question_n":q}]));
        }
        bad(json!(vec![answer(); MAX_ASK_ENTRIES + 1]));
    }

    #[test]
    fn citations_use_exact_targets_and_stay_bounded() {
        let mut a = answer();
        let event =
            json!({"citation":"event","bridge":"jira","id":"jira:issue:PAY-57","revision":1});
        let mut other = event.clone();
        other["bridge"] = json!("other");
        a["citations"] = json!([event, other]);
        let _: AskDetails = of(json!({"session":SES,"details":[a]}));
        for citations in [
            json!([event, event]),
            json!([{"citation":"event","bridge":"jira","id":"jira:issue:PAY-57","revision":0}]),
            json!([{"citation":"proposal","id":PROP,"revision":0}]),
            json!([{"citation":"url","url":"https://example.invalid"}]),
            json!(vec![event; MAX_CITATIONS + 1]),
        ] {
            a["citations"] = citations;
            bad(json!([a]));
        }
    }

    #[test]
    fn walkthrough_order_and_scalar_ranges_refer_to_completed_words() {
        let mut a = answer();
        let review: Vec<_> = StepKind::REVIEW
            .iter()
            .enumerate()
            .map(|(i, kind)| json!({"kind":kind,"start":i,"end":i+1}))
            .collect();
        a["steps"] = json!(review);
        let w = json!({"detail":"walkthrough","n":1,"proposal":PROP,"revision":2});
        let page: AskDetails = of(json!({"session":SES,"details":[w,a]}));
        let mut entry: Entry = of(json!({"n":4,"at":T,"what":{"entry":"words","text":"界éabc"}}));
        assert!(page.details[1].matches_entry(&entry));
        entry.what = EntryWhat::Words {
            text: "界éab".into(),
        };
        assert!(!page.details[1].matches_entry(&entry));
        entry.what = EntryWhat::You {
            text: "界éabc".into(),
        };
        assert!(!page.details[1].matches_entry(&entry));
        a["steps"][0]["kind"] = json!("before_and_after");
        a["steps"][1]["kind"] = json!("mr_changes");
        bad(json!([a]));
        a["steps"] = json!(&review[..4]);
        bad(json!([a]));
        a["steps"] = json!([{"kind":"summary","start":0,"end":MAX_STEP_CHARS}]);
        let _: AskDetails = of(json!({"session":SES,"details":[w,a]}));
        for end in [0, MAX_STEP_CHARS + 1] {
            a["steps"][0]["end"] = json!(end);
            bad(json!([a]));
        }
        a["steps"] =
            json!([{"kind":"summary","start":0,"end":4},{"kind":"reason","start":3,"end":5}]);
        bad(json!([a]));
        a["steps"] = json!(vec![review[0].clone(); MAX_STEPS + 1]);
        bad(json!([a]));
        bad(json!([w, answer()]));
    }

    #[test]
    fn the_largest_citation_page_fits_the_budget() {
        let citations: Vec<_> = (0..MAX_CITATIONS)
            .map(|i| {
                json!({
                    "citation":"event","bridge":"x".repeat(40),
                    "id":format!("x:y:{i:02}{}", "\\".repeat(506)), "revision":u32::MAX
                })
            })
            .collect();
        let details: Vec<_> = (0..MAX_ASK_ENTRIES)
            .map(|i| {
                json!({
                    "detail":"answer","n":u64::MAX-i as u64,"question_n":i+1,"citations":citations
                })
            })
            .collect();
        let page: AskDetails = of(json!({"session":SES,"details":details}));
        assert!(json_len(&page) <= MAX_ASK_DETAILS_BYTES);
        assert!(json_len(&page) < super::MAX_LINE);
    }
}

#[test]
fn automatic_review_is_explicit_even_for_the_same_reviewer_role() {
    let mut session = largest_session();
    session.role = AgentRole::Reviewer;
    session.workstream = None;
    session.state = SessionState::Working { doing: None };
    let old = serde_json::to_value(&session).unwrap();
    assert!(old.get("automatic_review").is_none());
    assert_eq!(of::<SessionBrief>(old.clone()), session);

    let mut bound = old.clone();
    bound["automatic_review"] = json!(true);
    let mut brief: SessionBrief = of(bound.clone());
    brief.fit();
    assert_ne!(brief, session);
    assert_eq!(serde_json::to_value(&brief).unwrap(), bound);
    for unsupported in [json!("false"), json!(null), json!(42)] {
        bound["automatic_review"] = unsupported;
        assert!(serde_json::from_value::<SessionBrief>(bound.clone()).is_err());
    }
}

#[test]
fn an_automatic_incident_is_distinct_from_an_interactive_investigation() {
    let mut session = largest_session();
    session.role = AgentRole::Investigator;
    session.state = SessionState::Working { doing: None };
    let old = serde_json::to_value(&session).unwrap();
    assert!(old.get("automatic_incident").is_none());
    assert_eq!(of::<SessionBrief>(old.clone()), session);

    let mut bound = old;
    bound["automatic_incident"] = json!(true);
    let mut brief: SessionBrief = of(bound.clone());
    brief.fit();
    assert_ne!(brief, session);
    assert_eq!(serde_json::to_value(&brief).unwrap(), bound);
    for unsupported in [json!("false"), json!(null), json!(42)] {
        bound["automatic_incident"] = unsupported;
        assert!(serde_json::from_value::<SessionBrief>(bound.clone()).is_err());
    }
}
