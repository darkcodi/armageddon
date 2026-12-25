//! Calls to the person's own MCP servers in a chat.
use super::*;
use domain::{Call, Task};

fn call(id: Id, server: &str, tool: &str, ok: Option<bool>) -> Call {
    Call {
        id,
        stream: 5,
        task: 10,
        server: server.into(),
        tool: tool.into(),
        input: format!("{{ \"input of\": {id} }}"),
        ok,
        ..Default::default()
    }
}

/// A chat with a turn that made these calls.
fn chat(status: &str, calls: Vec<Call>) -> Harness {
    let mut s = state();
    s.next = 1000;
    s.tasks.push(Task {
        id: 10,
        stream: 5,
        role: "Lead".into(),
        status: status.into(),
        ..Default::default()
    });
    s.calls = calls.into();
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    h.frame(vec![]);
    h
}

fn texts(h: &mut Harness) -> Vec<String> {
    h.frame(vec![]).into_iter().map(|(text, _)| text).collect()
}

fn count(h: &mut Harness, text: &str) -> usize {
    texts(h).iter().filter(|t| *t == text).count()
}

#[test]
fn a_call_is_one_line_that_opens_to_its_input() {
    let mut other = call(12, "linear", "other_chat", Some(true));
    other.stream = 6;
    let one = call(11, "linear", "list_issues", Some(true));
    let mut h = chat("Completed", vec![one, other]);
    let input = "{ \"input of\": 11 }";
    assert_eq!(count(&mut h, "Completed"), 1);
    assert_eq!(count(&mut h, input), 0);
    assert!(!texts(&mut h).iter().any(|t| t.contains("other_chat")));
    h.label("linear: list_issues");
    assert_eq!(count(&mut h, input), 1);
    h.label("linear: list_issues");
    assert_eq!(count(&mut h, input), 0);
}

#[test]
fn calls_in_a_row_to_one_server_share_a_card() {
    let mut calls: Vec<_> = (100..250)
        .map(|id| call(id, "linear", &format!("tool_{id}"), Some(true)))
        .collect();
    calls.push(call(250, "notes", "add", Some(true)));
    calls.push(call(252, "linear", "after_message", Some(true)));
    calls.push(call(253, "linear", "last", Some(true)));
    let mut h = chat("Completed", calls);
    for (id, text) in [(20, "First words"), (251, "Words between")] {
        h.state.messages.push(Message {
            id,
            stream: 5,
            author: "You".into(),
            text: text.into(),
            ..Default::default()
        });
    }
    let all = texts(&mut h);
    let place = |text: &str| all.iter().position(|t| t == text).expect(text);
    let order = [
        "First words",
        "·  150 calls",
        "notes: add",
        "Words between",
        "·  2 calls",
    ];
    assert!(order.map(place).is_sorted(), "{all:?}");
    // They count as one row of the chat, which shows the last hundred.
    assert!(!all.iter().any(|t| t == "Show earlier activity"));

    h.label("·  2 calls");
    assert_eq!(count(&mut h, "after_message"), 1);
    assert_eq!(count(&mut h, "tool_100"), 0);
    h.label("last");
    assert_eq!(count(&mut h, "{ \"input of\": 253 }"), 1);
    assert_eq!(count(&mut h, "{ \"input of\": 252 }"), 0);
}

#[test]
fn a_card_says_what_runs_or_else_what_did_not_work() {
    let calls = |ends: [Option<bool>; 3]| {
        let ends = ends.into_iter().enumerate();
        ends.map(|(i, ok)| call(20 + i as Id, "linear", "list_issues", ok))
            .collect()
    };
    let (yes, no) = (Some(true), Some(false));
    for (status, ends, says) in [
        ("Running", [yes, no, None], "In progress"),
        ("Using linear: list_issues", [None; 3], "In progress"),
        ("Completed", [yes; 3], "Completed"),
        ("Completed", [no, yes, no], "2 failed"),
        ("Completed", [no; 3], "Failed"),
        // The turn ended without their results.
        ("Interrupted", [yes, None, None], "2 stopped"),
        ("Stopped", [no, yes, None], "1 failed"),
    ] {
        let mut h = chat(status, calls(ends));
        assert_eq!(count(&mut h, says), 1, "{status} {ends:?}");
    }
}

#[test]
fn a_call_takes_the_place_of_the_card_that_allowed_it() {
    const CARD: &str = "Allow this tool call once?";
    let asked = Call {
        permission: Some(12),
        ..call(11, "linear", "create_issue", None)
    };
    let mut h = chat("Waiting for permission", vec![asked]);
    h.state.proposals.push(Proposal {
        id: 12,
        stream: 5,
        revision: 1,
        change: Change::Permission(10),
        target: "Lead · linear: create_issue".into(),
        ..Default::default()
    });
    h.state.messages.push(Message {
        id: 13,
        stream: 5,
        author: "Proposal".into(),
        proposal: Some(12),
        ..Default::default()
    });
    // Until then only the card above the composer shows.
    assert_eq!(count(&mut h, CARD), 1);
    assert_eq!(count(&mut h, "linear: create_issue"), 0);

    for (status, ok, says) in [
        (Status::Approved, None, "In progress"),
        (Status::Approved, Some(true), "Completed"),
        (Status::Approved, Some(false), "Failed"),
        (Status::Rejected, Some(false), "Rejected"),
    ] {
        h.state.proposals[0].status = status;
        h.state.calls[0].ok = ok;
        assert_eq!(count(&mut h, CARD), 0, "{says}");
        assert_eq!(count(&mut h, "linear: create_issue"), 1, "{says}");
        assert_eq!(count(&mut h, says), 1, "{says}");
    }
}

/// A model may name any tool, and what it sends can hide a part of itself.
#[test]
fn a_call_spells_out_hidden_characters() {
    let mut odd = call(11, "linear", "list\u{202e}seussi", Some(true));
    odd.input = "pay\u{200b}ments".into();
    let mut h = chat("Completed", vec![odd]);
    let line = texts(&mut h);
    let line = line.iter().find(|t| t.starts_with("linear: ")).unwrap();
    assert!(!line.contains('\u{202e}'), "{line}");
    let line = line.clone();
    h.label(&line);
    let all = texts(&mut h);
    assert!(
        all.iter()
            .any(|t| t.starts_with("pay") && t.ends_with("ments"))
    );
    assert!(!all.iter().any(|t| t.contains('\u{200b}')), "{all:?}");
}
