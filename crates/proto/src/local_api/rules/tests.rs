use serde_json::{Value, json};

use super::*;
use crate::local_api::bounds::{MAX_PAGE_BYTES, json_len};
use crate::local_api::wire::MAX_LINE;

fn hide(findings: Value) -> Value {
    json!({"does": "hide", "kind": "change.comment", "bridge": "gitlab", "findings": findings})
}

fn rule(does: Value) -> Rule {
    serde_json::from_value(json!({"id": "rule_01JFR000000000000000FORMAT",
        "name": "Hide review findings about formatting", "does": does,
        "origin": {"origin": "you_said", "at": "2026-12-15T11:24:00Z"},
        "enabled": true, "applied": 0, "version": 1, "updated_at": "2026-12-15T11:24:00Z"}))
    .unwrap()
}

fn memory(origin: Value) -> Memory {
    serde_json::from_value(json!({"id": "mem_01JFM0000000000000000TRAIN",
        "text": "The release train leaves on Thursdays", "origin": origin,
        "version": 1, "updated_at": "2026-12-15T11:24:00Z"}))
    .unwrap()
}

fn paths(result: Result<(), Vec<Problem>>) -> Vec<String> {
    result.unwrap_err().into_iter().map(|p| p.path).collect()
}

#[test]
fn each_part_reads_checks_and_says_whether_it_hides() {
    let parts = [
        (hide(json!(["formatting", "style"])), true),
        (
            json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0999"}),
            true,
        ),
        (
            json!({"does": "ask", "bridge": "jira", "kind": "ticket.transition", "scope": "project:OPS"}),
            false,
        ),
        (
            json!({"does": "guide", "bridge": "slack", "kind": "message.reply"}),
            false,
        ),
        (json!({"does": "guide"}), false),
    ];
    for (does, hides) in parts {
        let rule = rule(does.clone());
        assert_eq!(serde_json::to_value(&rule.does).unwrap(), does);
        assert_eq!(rule.check(), Ok(()), "{does}");
        assert_eq!(rule.does.hides(), hides, "{does}");
    }
}

#[test]
fn correctness_and_security_can_never_be_hidden() {
    for category in ["correctness", "security"] {
        let found: FindingCategory = serde_json::from_value(json!(category)).unwrap();
        assert!(!found.hideable());
        let add: AddRule = serde_json::from_value(
            json!({"name": "Hide nitpicks", "does": hide(json!(["style", category]))}),
        )
        .unwrap();
        let problems = add.check().unwrap_err();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].path, "does.findings[1]");
        assert_eq!(
            problems[0].message,
            "correctness and security findings are always shown"
        );
    }
    for category in [
        "performance",
        "tests",
        "docs",
        "naming",
        "formatting",
        "style",
    ] {
        let found: FindingCategory = serde_json::from_value(json!(category)).unwrap();
        assert!(found.hideable() && found.problem().is_none(), "{category}");
        assert_eq!(serde_json::to_value(&found).unwrap(), json!(category));
    }
    let unknown: FindingCategory = serde_json::from_value(json!("future_sensitive")).unwrap();
    assert!(matches!(unknown, FindingCategory::Other(_)));
    assert!(
        !unknown.hideable(),
        "unknown finding categories default to not hideable"
    );
}

#[test]
fn each_bound_is_refused_at_its_path() {
    let long = |n: usize| "x".repeat(n);
    let mut cases: Vec<(Result<(), Vec<Problem>>, &str)> = Vec::new();
    for (name, _) in [
        ("", 0),
        ("   ", 0),
        (&*long(MAX_RULE_NAME_CHARS + 1), 0),
        ("two\nlines", 0),
        ("hidden\u{202e}", 0),
    ] {
        let mut r = rule(hide(json!(["formatting"])));
        r.name = name.to_owned();
        cases.push((r.check(), "name"));
        let add = AddRule {
            name: name.to_owned(),
            does: r.does.clone(),
            enabled: true,
        };
        cases.push((add.check(), "name"));
    }
    // One past the bound: refused at the list, whatever else.
    let over = rule(hide(json!(vec![json!("style"); MAX_HIDE_FINDINGS + 1])));
    assert_eq!(paths(over.check())[0], "does.findings");
    for (findings, at) in [
        (json!([]), "does.findings"),
        (json!(["naming", "naming"]), "does.findings[1]"),
        (json!(["security"]), "does.findings[0]"),
        (json!(["vibes"]), "does.findings[0]"),
    ] {
        cases.push((rule(hide(findings)).check(), at));
    }
    cases.push((rule(json!({"does": "teleport"})).check(), "does"));
    let mut r = rule(hide(json!(["formatting"])));
    r.version = 0;
    cases.push((r.check(), "version"));
    let mut r = rule(hide(json!(["formatting"])));
    r.origin = RuleOrigin::Other;
    cases.push((r.check(), "origin"));
    let id: RuleId = "rule_01JFR000000000000000FORMAT".try_into().unwrap();
    let edit = |name: Option<&str>, version| EditRule {
        id: id.clone(),
        version,
        name: name.map(str::to_owned),
        does: None,
    };
    cases.push((edit(None, 1).check(), "name"));
    cases.push((edit(Some(""), 1).check(), "name"));
    cases.push((edit(Some("ok"), 0).check(), "version"));
    for text in ["", &*long(MAX_MEMORY_CHARS + 1), "a\tb"] {
        cases.push((
            AddMemory {
                text: text.to_owned(),
            }
            .check(),
            "text",
        ));
        let mut m = memory(json!({"origin": "learned", "edits": 4}));
        m.text = text.to_owned();
        cases.push((m.check(), "text"));
    }
    let edit = EditMemory {
        id: "mem_01JFM0000000000000000TRAIN".try_into().unwrap(),
        version: 0,
        text: "ok".into(),
    };
    cases.push((edit.check(), "version"));
    let place = |label: &str| {
        json!({"origin": "from", "place": {"label": label, "ref": "slack:channel:C0123"},
            "at": "2026-12-10T12:00:00Z"})
    };
    cases.push((
        memory(place(&long(MAX_LABEL_CHARS + 1))).check(),
        "origin.place.label",
    ));
    cases.push((memory(json!({"origin": "dreamt"})).check(), "origin"));
    for (result, at) in cases {
        assert_eq!(paths(result), [at], "{at}");
    }
    // At their bounds, fine.
    let mut r = rule(hide(json!(vec![json!("style"); 1])));
    r.name = "é".repeat(MAX_RULE_NAME_CHARS);
    assert_eq!(r.check(), Ok(()));
    let mut m = memory(place(&long(MAX_LABEL_CHARS)));
    m.text = "é".repeat(MAX_MEMORY_CHARS);
    assert_eq!(m.check(), Ok(()));
}

#[test]
fn a_list_holds_each_once_never_removed_and_within_its_bound() {
    let r = rule(hide(json!(["formatting"])));
    let m = memory(json!({"origin": "learned", "edits": 12}));
    let book = |rules: Vec<Rule>, memories: Vec<Memory>| RuleBook { rules, memories };
    assert_eq!(book(vec![r.clone()], vec![m.clone()]).check(), Ok(()));
    assert_eq!(
        paths(book(vec![r.clone(), r.clone()], vec![]).check()),
        ["rules[1].id"]
    );
    assert_eq!(
        paths(book(vec![], vec![m.clone(), m.clone()]).check()),
        ["memories[1].id"]
    );
    let mut gone = r.clone();
    gone.removed = true;
    assert_eq!(
        paths(book(vec![gone], vec![]).check()),
        ["rules[0].removed"]
    );
    let mut gone = m.clone();
    gone.removed = true;
    assert_eq!(
        paths(book(vec![], vec![gone]).check()),
        ["memories[0].removed"]
    );
    let mut bad = r.clone();
    bad.name.clear();
    assert_eq!(paths(book(vec![bad], vec![]).check()), ["rules[0].name"]);
    let numbered = |n: usize| -> Rule {
        let mut r = r.clone();
        r.id = format!("rule_01JFR00000000000000000{n:04}")
            .try_into()
            .unwrap();
        r
    };
    let full: Vec<Rule> = (0..MAX_RULES).map(numbered).collect();
    assert_eq!(book(full.clone(), vec![]).check(), Ok(()));
    let mut over = full;
    over.push(numbered(MAX_RULES));
    assert_eq!(paths(book(over, vec![]).check()), ["rules"]);
}

#[test]
fn history_is_newest_first_and_bounded() {
    let version = |n: u32| -> RuleVersion {
        serde_json::from_value(json!({"version": n, "name": "Never post in #random",
            "does": {"does": "never", "bridge": "slack", "target": "slack:channel:C0999"},
            "enabled": true, "change": {"change": "edited"}, "at": "2026-12-15T11:24:00Z"}))
        .unwrap()
    };
    let history = |versions: Vec<u32>| RuleHistory {
        versions: versions.into_iter().map(version).collect(),
        more: 0,
    };
    assert_eq!(history(vec![3, 2, 1]).check(), Ok(()));
    assert_eq!(
        history((1..=MAX_HISTORY as u32).rev().collect()).check(),
        Ok(())
    );
    for bad in [
        vec![],
        vec![1, 2],
        vec![2, 2],
        vec![1, 0],
        (1..=MAX_HISTORY as u32 + 1).rev().collect(),
    ] {
        assert_eq!(paths(history(bad.clone()).check()), ["versions"], "{bad:?}");
    }
    let undone: Change = serde_json::from_value(json!({"change": "undone", "to": 2})).unwrap();
    assert_eq!(undone, Change::Undone { to: 2 });
}

#[test]
fn a_newer_part_category_origin_or_change_reads() {
    let part: RulePart =
        serde_json::from_value(json!({"does": "summarise", "every": "week"})).unwrap();
    assert_eq!(part, RulePart::Other);
    let found: FindingCategory = serde_json::from_value(json!("licensing")).unwrap();
    assert_eq!(found, FindingCategory::Other("licensing".into()));
    assert_eq!(serde_json::to_value(&found).unwrap(), json!("licensing"));
    assert!(found.problem().is_some());
    let origin: RuleOrigin = serde_json::from_value(json!({"origin": "team"})).unwrap();
    assert_eq!(origin, RuleOrigin::Other);
    let origin: MemoryOrigin = serde_json::from_value(json!({"origin": "calendar"})).unwrap();
    assert_eq!(origin, MemoryOrigin::Other);
    let change: Change = serde_json::from_value(json!({"change": "merged"})).unwrap();
    assert_eq!(change, Change::Other);
}

#[test]
fn a_rule_is_added_on_unless_said_otherwise() {
    let add: AddRule =
        serde_json::from_value(json!({"name": "Ask before moving OPS tickets", "does":
        {"does": "ask", "bridge": "jira", "kind": "ticket.transition", "scope": "project:OPS"}}))
        .unwrap();
    assert!(add.enabled);
    assert!(serde_json::to_value(&add).unwrap().get("enabled").is_none());
    let off = AddRule {
        enabled: false,
        ..add
    };
    assert_eq!(serde_json::to_value(&off).unwrap()["enabled"], json!(false));
}

#[test]
fn a_card_carries_the_rule_it_adds_and_a_packet_its_finding() {
    use crate::local_api::proposals::{Packet, Suggestion};
    let card: Suggestion = serde_json::from_value(json!({"suggestion": "rule.add",
        "name": "Naming-only review findings", "dismissed": 5, "since": "2026-12-14T00:00:00Z",
        "rule": {"name": "Hide naming-only review findings", "does": hide(json!(["naming"]))}}))
    .unwrap();
    let Suggestion::RuleAdd {
        rule: Some(rule), ..
    } = &card
    else {
        panic!("{card:?}")
    };
    let mut problems = Vec::new();
    rule.check_at(&mut problems, "what.rule");
    assert_eq!(problems, []);
    let unhideable = NewRule {
        does: serde_json::from_value(hide(json!(["security"]))).unwrap(),
        ..rule.clone()
    };
    unhideable.check_at(&mut problems, "what.rule");
    assert_eq!(problems[0].path, "what.rule.does.findings[0]");
    // An older card, without its rule, still reads.
    let old: Suggestion = serde_json::from_value(json!({"suggestion": "rule.add",
        "name": "Naming-only review findings", "dismissed": 5, "since": "2026-12-14T00:00:00Z"}))
    .unwrap();
    assert!(matches!(old, Suggestion::RuleAdd { rule: None, .. }));

    let packet = |finding: Option<&str>| -> Packet {
        let mut p = json!({"why_now": "Sam asked for a review",
            "provenance": {"by": "agent", "kind": "subagent", "session": "ses_01JFN00000000000000REVIEW1"},
            "prepared_at": "2026-12-15T11:20:00Z"});
        if let Some(f) = finding {
            p["finding"] = json!(f);
        }
        serde_json::from_value(p).unwrap()
    };
    assert_eq!(packet(None).finding, None);
    assert_eq!(packet(Some("naming")).check(), Ok(()));
    assert_eq!(
        packet(Some("naming")).finding,
        Some(FindingCategory::Naming)
    );
    assert_eq!(paths(packet(Some("vibes")).check()), ["packet.finding"]);
}

#[test]
fn the_largest_book_is_never_cut() {
    let worst = |n: usize| -> (Rule, Memory) {
        let mut r = rule(
            json!({"does": "hide", "kind": "change.comment", "bridge": "gitlab",
            "findings": ["performance", "tests", "docs", "naming", "formatting", "style"]}),
        );
        r.id = format!("rule_01JFR00000000000000000{n:04}")
            .try_into()
            .unwrap();
        r.name = "😀".repeat(MAX_RULE_NAME_CHARS);
        r.applied = u32::MAX;
        r.version = u32::MAX;
        let mut m = memory(
            json!({"origin": "from", "place": {"label": "😀".repeat(MAX_LABEL_CHARS),
            "ref": format!("slack:channel:{}", "C".repeat(480)),
            "url": format!("https://example.com/{}", "x".repeat(MAX_LINK_BYTES - 20))},
            "at": "2026-12-10T12:00:00Z"}),
        );
        m.id = format!("mem_01JFM00000000000000000{n:04}")
            .try_into()
            .unwrap();
        m.text = "😀".repeat(MAX_MEMORY_CHARS);
        (r, m)
    };
    let (rules, memories): (Vec<Rule>, Vec<Memory>) =
        (0..MAX_RULES.max(MAX_MEMORIES)).map(worst).unzip();
    let book = RuleBook { rules, memories };
    assert_eq!(book.check(), Ok(()));
    assert!(json_len(&book) < MAX_PAGE_BYTES.min(MAX_LINE) / 4);
}
