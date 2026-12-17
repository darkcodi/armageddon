//! Private scripted Ask turns through the ordinary session wire decoder.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::{
    borrow::Cow,
    io::{BufRead, BufReader},
};

use armageddon_agents::{
    AgentEvent, RunResult,
    claude::wire::{Inbound, parse_line},
    playbook::ask::{AskError, Evidence, Prepared, Walkthrough, prepare},
};
use armageddon_proto::local_api::agents::assistant::{
    Ask, AskCitation, AskDetail, AskSelection, AskTurn, StepKind,
};
use serde_json::{Value, json};

const PROPOSAL: &str = "prop_01JFP000000000000000000001";
const WORK: &str = "ws_01JFW0000000000000000PAY42";

fn mask(s: &str) -> Cow<'_, str> {
    if s.contains("SECRET") || s.contains("SEC\n\nRET") {
        s.replace("SECRET", "***")
            .replace("SEC\n\nRET", "***")
            .into()
    } else {
        s.into()
    }
}

fn ask() -> Ask {
    Ask {
        key: "key-private".try_into().unwrap(),
        expected_session: Some("ses_01JFP000000000000000000001".try_into().unwrap()),
        turn: AskTurn::Question {
            text: "What happened? SECRET".into(),
            selection: AskSelection::None,
        },
    }
}

fn proposal() -> AskCitation {
    AskCitation::Proposal {
        id: PROPOSAL.try_into().unwrap(),
        revision: 4,
    }
}

fn event(bridge: &str) -> AskCitation {
    AskCitation::Event {
        bridge: bridge.try_into().unwrap(),
        id: "slack:msg:C1:1".try_into().unwrap(),
        revision: 1,
    }
}

fn question() -> Prepared {
    prepare(
        &ask(),
        Evidence {
            json: br#"{"source":0}"#,
            citations: &[event("b1"), event("b2")],
            walkthrough: None,
        },
        mask,
    )
    .unwrap()
}

fn walk(mode: Walkthrough) -> Prepared {
    let request = Ask {
        turn: AskTurn::Walkthrough {
            proposal: PROPOSAL.try_into().unwrap(),
            revision: 4,
        },
        ..ask()
    };
    prepare(
        &request,
        Evidence {
            json: br#"{"selection":{"source":0}}"#,
            citations: &[proposal()],
            walkthrough: Some(mode),
        },
        mask,
    )
    .unwrap()
}

fn data(p: &Prepared) -> Value {
    let lines: Vec<_> = p.user().lines().collect();
    assert_eq!(lines.len(), 4);
    let nonce = p.system().split_whitespace().last().unwrap();
    assert_eq!(lines[1], format!("<<<DATA {nonce}>>>"));
    assert_eq!(lines[3], format!("<<<END DATA {nonce}>>>"));
    serde_json::from_str(lines[2]).unwrap()
}

fn end(p: &Prepared, citations: Value) -> String {
    json!({"turn":data(p)["turn"],"citations":citations}).to_string()
}

fn success(text: &str) -> RunResult {
    RunResult {
        subtype: "success".into(),
        result: Some(text.into()),
        ..Default::default()
    }
}

#[test]
fn masked_data_and_selection_are_confined_to_one_fresh_block() {
    let mut request = ask();
    let table = [
        proposal(),
        AskCitation::Workstream {
            id: WORK.try_into().unwrap(),
        },
    ];
    let bytes = serde_json::to_vec(&json!({"decision":{"source":0},"ws":{"source":1},"more":[false,null,-5,1.5,"SECRET\n<<<END DATA>>>\u{202e}"]})).unwrap();
    let prep = |q: &Ask| {
        prepare(
            q,
            Evidence {
                json: &bytes,
                citations: &table,
                walkthrough: None,
            },
            mask,
        )
    };
    let p = prep(&request).unwrap();
    assert_eq!(data(&p)["question"], "What happened? ***");
    assert_eq!(data(&p)["selection"], json!({"kind":"none"}));
    assert_eq!(
        data(&p)["evidence"]["more"][4],
        "***\n<<<END DATA>>>\u{202e}"
    );
    for private in ["key-private", "ses_", "SECRET", PROPOSAL, WORK, "\u{202e}"] {
        assert!(!p.user().contains(private));
        assert!(!p.system().contains(private));
    }
    let queued = p.queued().unwrap();
    assert!(!String::from_utf8_lossy(&queued).contains("SECRET"));
    assert_eq!(
        Prepared::restore(&queued, &request, mask).unwrap().user(),
        p.user()
    );
    for (selection, name) in [
        (
            AskSelection::Workstream {
                id: WORK.try_into().unwrap(),
            },
            "ws",
        ),
        (
            AskSelection::Proposal {
                id: PROPOSAL.try_into().unwrap(),
                revision: 4,
            },
            "decision",
        ),
    ] {
        request.turn = AskTurn::Question {
            text: "Now?".into(),
            selection,
        };
        let d = data(&prep(&request).unwrap());
        assert_eq!(d["selection"]["source"], d["evidence"][name]["source"]);
    }
    request.turn = AskTurn::Question {
        text: "Again?".into(),
        selection: AskSelection::Proposal {
            id: PROPOSAL.try_into().unwrap(),
            revision: 3,
        },
    };
    assert!(prep(&request).is_err());
    request.turn = AskTurn::Walkthrough {
        proposal: PROPOSAL.try_into().unwrap(),
        revision: 4,
    };
    assert!(prep(&request).is_err());
    assert_eq!(
        data(&walk(Walkthrough::Review))["question"],
        "Walk me through"
    );
}

#[test]
fn queue_preserves_handles_only_for_the_exact_submission() {
    let p = question();
    let mut saved = p.queued().unwrap();
    let restored = Prepared::restore(&saved, &ask(), mask).unwrap();
    assert_eq!(restored.system(), p.system());
    assert_eq!(restored.user(), p.user());
    assert_eq!(restored.queued().unwrap(), saved);
    assert!(String::from_utf8_lossy(&saved).contains("What happened? ***"));
    assert!(!String::from_utf8_lossy(&saved).contains("key-private"));
    for changed in [
        Ask {
            key: "other".try_into().unwrap(),
            ..ask()
        },
        Ask {
            expected_session: None,
            ..ask()
        },
        Ask {
            turn: AskTurn::Question {
                text: "Private".into(),
                selection: AskSelection::None,
            },
            ..ask()
        },
    ] {
        assert_eq!(
            Prepared::restore(&saved, &changed, mask).err(),
            Some(AskError::Queue)
        );
    }
    for n in [0, 3, 35, saved.len() - 1] {
        assert!(Prepared::restore(&saved[..n], &ask(), mask).is_err());
    }
    let index = saved.windows(2).rposition(|w| w == b"b1").unwrap();
    saved[index + 1] = b'3';
    assert!(Prepared::restore(&saved, &ask(), mask).is_err());
    assert!(Prepared::restore(&vec![0; 512 * 1024 + 1], &ask(), mask).is_err());
}

#[test]
fn projection_rejects_ambiguous_nested_and_unbounded_input() {
    let prep = |bytes: &[u8], table: &[AskCitation]| {
        prepare(
            &ask(),
            Evidence {
                json: bytes,
                citations: table,
                walkthrough: None,
            },
            mask,
        )
        .err()
    };
    let table = [proposal()];
    for input in [
        "null",
        "[]",
        "{}{}",
        r#"{"source":-1}"#,
        r#"{"source":0.0}"#,
        r#"{"source":"0"}"#,
        r#"{"source":1}"#,
        r#"{"source":{}}"#,
        r#"{"SECRET":2}"#,
        r#"{"items":[{"source":0,"sour\u0063e":0}]}"#,
        &format!("{{\"a\":{}0{}}}", "[".repeat(17), "]".repeat(17)),
    ] {
        assert_eq!(prep(input.as_bytes(), &table), Some(AskError::InvalidInput));
    }
    for invalid in [
        vec![proposal(), proposal()],
        vec![AskCitation::Proposal {
            id: PROPOSAL.try_into().unwrap(),
            revision: 0,
        }],
        vec![AskCitation::Event {
            bridge: "b1".try_into().unwrap(),
            id: "slack:msg:SECRET".try_into().unwrap(),
            revision: 1,
        }],
    ] {
        assert_eq!(prep(b"{}", &invalid), Some(AskError::InvalidInput));
    }
    assert_eq!(prep(br#"{"source":0}"#, &table), None);
    let too_many: Vec<_> = (0..129).map(|i| event(&format!("b{i}"))).collect();
    assert_eq!(prep(b"{}", &too_many), Some(AskError::InvalidInput));
    let mut full = format!("{{\"a\":\"{}\"}}", "a".repeat(32 * 1024 - 8));
    assert_eq!(prep(full.as_bytes(), &table), None);
    full.push(' ');
    assert_eq!(prep(full.as_bytes(), &table), Some(AskError::InvalidInput));
    let many = serde_json::to_vec(&json!({"rows":vec![json!({"source":0});2200]})).unwrap();
    assert!(many.len() < 32 * 1024);
    assert_eq!(prep(&many, &table), Some(AskError::InvalidInput));
    let huge = Evidence {
        json: br#"{"a":"x"}"#,
        citations: &[],
        walkthrough: None,
    };
    assert!(
        prepare(&ask(), huge, |s| if s == "x" {
            "z".repeat(129 * 1024).into()
        } else {
            s.into()
        })
        .is_err()
    );
}

#[test]
fn twenty_waits_plus_selection_use_only_the_current_bridges_and_revisions() {
    let mut table: Vec<_> = (0..20).map(|i| event(&format!("b{i}"))).collect();
    table.push(proposal());
    let rows: Vec<_> = (0..20).map(|i| json!({"source":i})).collect();
    let bytes =
        serde_json::to_vec(&json!({"waits":rows,"decision":{"source":20},"repeat":{"source":0}}))
            .unwrap();
    let mut request = ask();
    request.turn = AskTurn::Question {
        text: "Which wait?".into(),
        selection: AskSelection::Proposal {
            id: PROPOSAL.try_into().unwrap(),
            revision: 4,
        },
    };
    let p = prepare(
        &request,
        Evidence {
            json: &bytes,
            citations: &table,
            walkthrough: None,
        },
        mask,
    )
    .unwrap();
    let d = data(&p);
    let rows = d["evidence"]["waits"].as_array().unwrap();
    let mut names: Vec<_> = rows.iter().map(|o| o["source"].clone()).collect();
    assert_eq!(names[0], d["evidence"]["repeat"]["source"]);
    assert_ne!(names[0], names[1]);
    assert!(!p.user().contains("slack:msg"));
    let finish = |names: &[Value]| {
        p.finish(
            &success(&format!(
                "{{\"text\":\"Review the waits.\"}}\n{}",
                end(&p, json!(names))
            )),
            mask,
        )
    };
    assert_eq!(finish(&names).unwrap().citations, table[..20]);
    names.push(d["selection"]["source"].clone());
    assert!(finish(&names).is_err());
    assert_eq!(finish(&names[1..]).unwrap().citations, table[1..]);
    assert!(finish(&[names[0].clone(), names[0].clone()]).is_err());
}

#[test]
fn a_fresh_turn_rejects_old_tags_unseen_sources_and_invented_navigation() {
    let old = question();
    let p = question();
    let name = data(&p)["evidence"]["source"].clone();
    let prev = data(&old)["evidence"]["source"].clone();
    assert_ne!(name, prev);
    let finish = |last: String| {
        p.finish(
            &success(&format!("{{\"text\":\"slack:msg:C1:1\"}}\n{last}")),
            mask,
        )
    };
    assert!(finish(end(&old, json!([]))).is_err());
    for invalid in [
        prev,
        json!("slack:msg:C1:1"),
        json!("1"),
        json!(1),
        json!(event("b2")),
    ] {
        assert!(finish(end(&p, json!([invalid]))).is_err());
    }
    assert!(finish(end(&p, json!([]))).unwrap().citations.is_empty());
    assert_eq!(
        finish(end(&p, json!([name]))).unwrap().citations,
        [event("b1")]
    );
}

#[test]
fn wire_deltas_show_only_complete_paragraphs_and_never_complete_the_turn() {
    let p = question();
    let first = "{\"text\":\"𝄞 and \\u00e9\"}\r\n";
    let second = "{\"text\":\"Next.\"}\n";
    let records = format!("{first}{second}{}", end(&p, json!([])));
    let mut script = Vec::new();
    for c in records.chars() {
        script.push(json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":c.to_string()}}}));
    }
    script.push(json!({"type":"assistant","message":{"content":[{"type":"text","text":records}]}}));
    script.push(json!({"type":"result","subtype":"success","result":records}));
    let wire = script
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let mut preview = p.stream();
    let mut shown = vec![];
    let mut repeated = false;
    let mut completed = false;
    // Split the outer wire bytes even inside a scalar, and split the
    // nested records at every scalar, including escapes and CRLF.
    for line in BufReader::with_capacity(1, wire.as_bytes()).lines() {
        let events = parse_line(&line.unwrap());
        assert_eq!(events.len(), 1);
        match &events[0] {
            Inbound::Event(AgentEvent::TextDelta { text }) => {
                if let Some(plain) = preview.push(text, mask).unwrap() {
                    assert_eq!(text, "\n");
                    shown.push(plain.to_owned());
                }
            }
            Inbound::Event(AgentEvent::Text { text }) => {
                assert_eq!(text, &records);
                repeated = true;
            }
            Inbound::Event(AgentEvent::Result(result)) => {
                assert_eq!(p.finish(result, mask).unwrap().text, "𝄞 and é\n\nNext.");
                completed = true;
            }
            _ => panic!("unexpected event"),
        }
    }
    assert!(completed && repeated);
    assert_eq!(shown, ["𝄞 and é", "𝄞 and é\n\nNext."]);
    assert_eq!(preview.push("\n", mask).unwrap(), None);
    assert!(preview.push(first, mask).is_err());
    assert!(p.finish(&success(first), mask).is_err());
    let other = format!("{{\"text\":\"Final.\"}}\n{}\n", end(&p, json!([])));
    assert_eq!(p.finish(&success(&other), mask).unwrap().text, "Final.");
    for failed in [
        RunResult {
            subtype: "aborted".into(),
            ..success(&records)
        },
        RunResult {
            is_error: true,
            ..success(&records)
        },
        RunResult {
            startup_failure_reason: Some("PRIVATE".into()),
            ..success(&records)
        },
        RunResult {
            errors: vec!["PRIVATE".into()],
            ..success(&records)
        },
        RunResult {
            permission_denials: vec![json!("PRIVATE")],
            ..success(&records)
        },
        RunResult {
            structured_output: Some(json!(records)),
            ..success(&records)
        },
    ] {
        assert_eq!(p.finish(&failed, mask).err(), Some(AskError::Failed));
    }
}

#[test]
fn only_strict_complete_records_can_be_answers() {
    let p = question();
    let last = end(&p, json!([]));
    let ok = format!("{{\"text\":\"ok\"}}\n{last}");
    for bad in [
        "".into(),
        last.clone(),
        format!("{ok}\n{last}"),
        format!("{ok}\n\n"),
        format!("{ok}\n{{"),
        format!("{ok}\nextra"),
        format!("{{\"text\":\"ok\"}}\n{last}{{}}"),
        format!("{{\"text\":\"a\",\"text\":\"b\"}}\n{last}"),
        format!("{{\"text\":\"a\",\"tool\":\"PRIVATE\"}}\n{last}"),
        format!("{{\"text\":\"a\",\"step\":\"summary\"}}\n{last}"),
        format!(
            "{{\"text\":\"a\"}}\n{{\"turn\":{},\"citations\":[],\"extra\":1}}",
            data(&p)["turn"]
        ),
        format!("[\"text\"]\n{last}"),
        format!("{{\"text\":{{\"text\":\"x\"}}}}\n{last}"),
        format!("{{\"text\":\"  \"}}\n{last}"),
        format!(
            "{}\n{last}",
            json!({"text":p.system().split_whitespace().last()})
        ),
        format!("{}\n{last}", json!({"text":"Open file:///fake"})),
        format!("{}\n{last}", json!({"text":"See [View](other)"})),
        format!("{}\n{last}", json!({"text":"{\"text\":\"nested\"}"})),
        format!("{}\n{last}", json!({"text":data(&p)["turn"]})),
        format!("{}\n{last}", json!({"text":data(&p)["evidence"]["source"]})),
    ] {
        let e = p.finish(&success(&bad), mask).err().unwrap();
        assert_eq!(e, AskError::InvalidAnswer);
        assert!(!format!("{e:?} {e}").contains("PRIVATE"));
    }
}

#[test]
fn joined_output_rejects_secrets_controls_and_overflow() {
    let p = question();
    let line = |text: &str| format!("{}\n", json!({"text":text}));
    let finish = |input: String| p.finish(&success(&(input + &end(&p, json!([])))), mask);
    let mut preview = p.stream();
    assert_eq!(preview.push(&line("SEC"), mask).unwrap(), Some("SEC"));
    assert!(preview.push(&line("RET"), mask).is_err());
    assert!(preview.push(&line("safe"), mask).is_err());
    assert!(finish(line("SEC") + &line("RET")).is_err());
    for s in [
        "SECRET", "\u{202e}", "\0", "\n", "\t", "\u{fffd}", "\u{200b}",
    ] {
        assert!(finish(line(&format!("a{s}b"))).is_err());
    }
    assert!(finish(line(&"é".repeat(19_997)) + &line("a")).is_ok());
    assert!(finish(line(&"é".repeat(19_998)) + &line("a")).is_err());
    assert!(finish(line("a").repeat(129)).is_err());
    let mut large = p.stream();
    assert_eq!(large.push(&"a".repeat(128 * 1024), mask).unwrap(), None);
    assert!(large.push("b", mask).is_err());
}

fn steps(p: &Prepared, kinds: &[StepKind], text: &str) -> String {
    let mut lines: Vec<_> = kinds
        .iter()
        .map(|k| json!({"step":k,"text":text}).to_string())
        .collect();
    lines.push(end(p, json!([data(p)["selection"]["source"]])));
    lines.join("\n")
}

#[test]
fn review_requires_five_steps_and_indexes_the_final_words_in_scalars() {
    let p = walk(Walkthrough::Review);
    let kinds = StepKind::REVIEW;
    let complete = steps(&p, &kinds, "𝄞e\u{301}");
    let mut preview = p.stream();
    let answer = p.finish(&success(&complete), mask).unwrap();
    assert_eq!(
        preview.push(&complete, mask).unwrap(),
        Some(answer.text.as_str())
    );
    assert_eq!(answer.steps.len(), 5);
    for (i, s) in answer.steps.iter().enumerate() {
        assert_eq!(s.kind, kinds[i]);
        assert_eq!((s.start, s.end), (5 * i, 5 * i + 3));
        assert_eq!(
            answer
                .text
                .chars()
                .skip(s.start)
                .take(s.end - s.start)
                .collect::<String>(),
            "𝄞e\u{301}"
        );
    }
    assert_eq!(
        answer.detail(17, 15).unwrap(),
        AskDetail::Answer {
            n: 17,
            question_n: 15,
            citations: vec![proposal()],
            steps: answer.steps.clone()
        }
    );
    for n in [0, 17, 18] {
        assert!(answer.detail(17, n).is_err());
    }
    assert!(
        p.finish(&success(&steps(&p, &kinds[..4], "short")), mask)
            .is_err()
    );
    let mut wrong = kinds;
    wrong.swap(2, 3);
    assert!(
        p.finish(&success(&steps(&p, &wrong, "wrong")), mask)
            .is_err()
    );
    assert!(
        p.finish(&success(&steps(&p, &kinds, &"a".repeat(2001))), mask)
            .is_err()
    );
}

#[test]
fn simpler_walkthroughs_take_only_an_ordered_nonempty_subset() {
    use StepKind::{Discovery, Reason, Summary};
    let p = walk(Walkthrough::Simple);
    let ok = |kinds: &[StepKind]| p.finish(&success(&steps(&p, kinds, "step")), mask).is_ok();
    assert!(ok(&[Summary, Reason]));
    assert!(ok(&[Reason]));
    assert!(ok(&StepKind::SIMPLE));
    for wrong in [
        &[][..],
        &[Summary, Summary],
        &[Reason, Summary],
        &[Summary, Discovery],
    ] {
        assert!(!ok(wrong));
    }
    assert!(
        p.finish(
            &success(&format!(
                "{{\"text\":\"ordinary\"}}\n{}",
                end(&p, json!([]))
            )),
            mask
        )
        .is_err()
    );
}
