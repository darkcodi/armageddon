use std::fmt::Debug;

use super::*;
use armageddon_proto::local_api::{MemoryId, RuleId};
use rusqlite::types::Value;
use serde_json::json;

fn t(hm: &str) -> jiff::Timestamp {
    format!("2026-12-17T{hm}:00Z").parse().unwrap()
}

fn store() -> Store {
    Store::open_in_memory().unwrap()
}

fn part(v: serde_json::Value) -> RulePart {
    serde_json::from_value(v).unwrap()
}

fn hide() -> RulePart {
    part(json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}))
}

fn never() -> RulePart {
    part(json!({"does": "never", "bridge": "slack", "target": "slack:channel:C024BE91L"}))
}

fn add(s: &mut Store, name: &str, at: &str) -> Rule {
    s.add_rule(
        &AddRule {
            name: name.to_owned(),
            does: hide(),
            enabled: true,
        },
        t(at),
    )
    .unwrap()
    .0
}

fn remember(s: &mut Store, text: &str, at: &str) -> Memory {
    s.add_memory(
        &AddMemory {
            text: text.to_owned(),
        },
        t(at),
    )
    .unwrap()
}

fn rid(s: &str) -> RuleId {
    RuleId::try_from(s).unwrap()
}

fn mid(s: &str) -> MemoryId {
    MemoryId::try_from(s).unwrap()
}

fn edit(id: &RuleId, version: u32, name: Option<&str>, does: Option<RulePart>) -> EditRule {
    EditRule {
        id: id.clone(),
        version,
        name: name.map(str::to_owned),
        does,
    }
}

fn enable(id: &RuleId, version: u32, enabled: bool) -> SetRuleEnabled {
    SetRuleEnabled {
        id: id.clone(),
        version,
        enabled,
    }
}

fn remove(id: &RuleId, version: u32) -> RemoveRule {
    RemoveRule {
        id: id.clone(),
        version,
    }
}

fn undo(id: &RuleId, version: u32) -> UndoRule {
    UndoRule {
        id: id.clone(),
        version,
    }
}

fn history(s: &Store, id: &RuleId) -> RuleHistory {
    s.rule_history(&GetRuleHistory { id: id.clone() }).unwrap()
}

fn memory_history(s: &Store, id: &MemoryId) -> MemoryHistory {
    s.memory_history(&GetMemoryHistory { id: id.clone() })
        .unwrap()
}

#[track_caller]
fn refused<T: Debug>(r: Result<T, CallError>, code: ApiErrorCode, path: Option<&str>) -> String {
    match r {
        Err(CallError::Refused(e)) => {
            assert_eq!(e.code, code, "{e:?}");
            assert_eq!(e.details.path.as_deref(), path, "{e:?}");
            e.message
        }
        other => panic!("{other:?}"),
    }
}

/// The store as SQL sees it: each table's rows in order, for "nothing was written".
fn dump(s: &Store) -> Vec<String> {
    let mut out = Vec::new();
    for (table, order) in [
        ("rules", "seq"),
        ("rule_versions", "rule, version"),
        ("memories", "seq"),
        ("memory_versions", "memory, version"),
    ] {
        let mut stmt = s
            .connection()
            .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .unwrap();
        let n = stmt.column_count();
        let rows = stmt
            .query_map([], |r| {
                Ok((0..n)
                    .map(|i| format!("{:?}", r.get::<_, Value>(i).unwrap()))
                    .collect::<Vec<_>>()
                    .join("|"))
            })
            .unwrap();
        for row in rows {
            out.push(format!("{table}: {}", row.unwrap()));
        }
    }
    out
}

#[test]
fn a_rule_or_memory_is_added_at_its_first_version_and_listed_in_the_order_added() {
    let mut s = store();
    assert_eq!(s.rules_book().unwrap(), RuleBook::default());
    let first = add(&mut s, "Hide formatting findings", "10:00");
    assert!(first.id.as_str().starts_with("rule_"), "{first:?}");
    assert_eq!(
        first,
        Rule {
            id: first.id.clone(),
            name: "Hide formatting findings".to_owned(),
            does: hide(),
            origin: RuleOrigin::YouSaid {
                at: Timestamp::from(t("10:00"))
            },
            enabled: true,
            applied: 0,
            version: 1,
            updated_at: Timestamp::from(t("10:00")),
            removed: false,
        }
    );
    let (off, _) = s
        .add_rule(
            &AddRule {
                name: "Never post in #random".to_owned(),
                does: never(),
                enabled: false,
            },
            t("10:01"),
        )
        .unwrap();
    assert!(!off.enabled);
    assert!(
        !history(&s, &off.id).versions[0].enabled,
        "its first version is off too"
    );
    let fact = remember(&mut s, "The release train leaves on Thursdays", "10:02");
    assert!(fact.id.as_str().starts_with("mem_"), "{fact:?}");
    assert_eq!(
        fact,
        Memory {
            id: fact.id.clone(),
            text: "The release train leaves on Thursdays".to_owned(),
            origin: MemoryOrigin::YouSaid {
                at: Timestamp::from(t("10:02"))
            },
            version: 1,
            updated_at: Timestamp::from(t("10:02")),
            removed: false,
        }
    );
    let book = s.rules_book().unwrap();
    assert_eq!(book.rules, [first.clone(), off]);
    assert_eq!(book.memories, std::slice::from_ref(&fact));
    book.check().unwrap();
    assert_eq!(
        history(&s, &first.id).versions,
        [RuleVersion {
            version: 1,
            name: first.name.clone(),
            does: hide(),
            enabled: true,
            removed: false,
            change: Change::Added,
            at: Timestamp::from(t("10:00")),
        }]
    );
    assert_eq!(
        memory_history(&s, &fact.id).versions,
        [MemoryVersion {
            version: 1,
            text: fact.text.clone(),
            removed: false,
            change: Change::Added,
            at: Timestamp::from(t("10:02")),
        }]
    );
}

#[test]
fn each_change_is_the_next_version_and_history_lists_them_newest_first() {
    let mut s = store();
    let rule = add(&mut s, "Hide formatting findings", "10:00");
    let id = rule.id.clone();
    let (v2, _) = s
        .edit_rule(&edit(&id, 1, Some("Hide nits"), None), t("10:01"))
        .unwrap();
    assert_eq!((v2.version, v2.name.as_str()), (2, "Hide nits"));
    assert_eq!(v2.updated_at, Timestamp::from(t("10:01")));
    assert_eq!(v2.origin, rule.origin, "the origin is the first version's");
    let (v3, _) = s
        .edit_rule(&edit(&id, 2, None, Some(never())), t("10:02"))
        .unwrap();
    assert_eq!(
        (v3.version, &v3.does, v3.name.as_str()),
        (3, &never(), "Hide nits")
    );
    let (v4, _) = s
        .edit_rule(&edit(&id, 3, Some("Both"), Some(hide())), t("10:03"))
        .unwrap();
    assert_eq!(
        (v4.version, &v4.does, v4.name.as_str()),
        (4, &hide(), "Both")
    );
    let (v5, _) = s
        .set_rule_enabled(&enable(&id, 4, false), t("10:04"))
        .unwrap();
    assert_eq!((v5.version, v5.enabled), (5, false));
    let (v6, _) = s
        .set_rule_enabled(&enable(&id, 5, true), t("10:05"))
        .unwrap();
    assert_eq!((v6.version, v6.enabled), (6, true));
    let (v7, _) = s.remove_rule(&remove(&id, 6), t("10:06")).unwrap();
    assert_eq!((v7.version, v7.removed), (7, true));
    assert!(s.rules_book().unwrap().rules.is_empty(), "listed nowhere");
    let (v8, _) = s.undo_rule(&undo(&id, 7), t("10:07")).unwrap();
    assert_eq!((v8.version, v8.removed), (8, false));
    assert_eq!(s.rules_book().unwrap().rules, std::slice::from_ref(&v8));

    let h = history(&s, &id);
    h.check().unwrap();
    assert_eq!(h.more, 0);
    let changes: Vec<_> = h
        .versions
        .iter()
        .map(|v| (v.version, v.change.clone()))
        .collect();
    assert_eq!(
        changes,
        [
            (8, Change::Undone { to: 6 }),
            (7, Change::Removed),
            (6, Change::Enabled),
            (5, Change::Disabled),
            (4, Change::Edited),
            (3, Change::Edited),
            (2, Change::Edited),
            (1, Change::Added),
        ]
    );
    // Each version is what the rule was after it.
    let v = |n: u32| h.versions.iter().find(|v| v.version == n).unwrap().clone();
    assert_eq!(
        (v(3).name.as_str(), v(3).does.clone()),
        ("Hide nits", never())
    );
    assert_eq!(
        (v(5).enabled, v(5).at),
        (false, Timestamp::from(t("10:04")))
    );
    assert!(v(7).removed && v(7).enabled);
    assert_eq!(
        (v(8).name, v(8).does, v(8).enabled, v(8).removed),
        ("Both".to_owned(), hide(), true, false)
    );

    let fact = remember(&mut s, "Dana is the PM for PAY", "11:00");
    let m2 = s
        .edit_memory(
            &EditMemory {
                id: fact.id.clone(),
                version: 1,
                text: "Sam is the PM for PAY".to_owned(),
            },
            t("11:01"),
        )
        .unwrap();
    assert_eq!((m2.version, m2.text.as_str()), (2, "Sam is the PM for PAY"));
    let m3 = s
        .remove_memory(
            &RemoveMemory {
                id: fact.id.clone(),
                version: 2,
            },
            t("11:02"),
        )
        .unwrap();
    assert_eq!((m3.version, m3.removed), (3, true));
    assert!(s.rules_book().unwrap().memories.is_empty());
    let m4 = s
        .undo_memory(
            &UndoMemory {
                id: fact.id.clone(),
                version: 3,
            },
            t("11:03"),
        )
        .unwrap();
    assert_eq!(
        (m4.version, m4.removed, m4.text.as_str()),
        (4, false, "Sam is the PM for PAY")
    );
    let h = memory_history(&s, &fact.id);
    h.check().unwrap();
    let changes: Vec<_> = h
        .versions
        .iter()
        .map(|v| (v.version, v.change.clone(), v.text.as_str(), v.removed))
        .collect();
    assert_eq!(
        changes,
        [
            (4, Change::Undone { to: 2 }, "Sam is the PM for PAY", false),
            (3, Change::Removed, "Sam is the PM for PAY", true),
            (2, Change::Edited, "Sam is the PM for PAY", false),
            (1, Change::Added, "Dana is the PM for PAY", false),
        ]
    );
}

#[test]
fn undo_restores_the_version_before_and_undoing_an_undo_restores_what_was_undone() {
    let mut s = store();
    let id = add(&mut s, "One", "10:00").id;
    let message = refused(
        s.undo_rule(&undo(&id, 1), t("10:01")),
        ApiErrorCode::InvalidParams,
        Some("version"),
    );
    assert_eq!(message, "There's no earlier version to go back to.");
    s.edit_rule(&edit(&id, 1, Some("Two"), None), t("10:01"))
        .unwrap();
    let (back, _) = s.undo_rule(&undo(&id, 2), t("10:02")).unwrap();
    assert_eq!((back.version, back.name.as_str()), (3, "One"));
    let (again, _) = s.undo_rule(&undo(&id, 3), t("10:03")).unwrap();
    assert_eq!((again.version, again.name.as_str()), (4, "Two"));
    assert_eq!(
        history(&s, &id).versions[0].change,
        Change::Undone { to: 2 }
    );
    // Undoing a removal of a rule that was off brings it back off.
    s.set_rule_enabled(&enable(&id, 4, false), t("10:04"))
        .unwrap();
    s.remove_rule(&remove(&id, 5), t("10:05")).unwrap();
    let (back, _) = s.undo_rule(&undo(&id, 6), t("10:06")).unwrap();
    assert_eq!((back.removed, back.enabled), (false, false));
    // Undoing that undo removes it again.
    let (gone, _) = s.undo_rule(&undo(&id, 7), t("10:07")).unwrap();
    assert!(gone.removed);
    assert!(s.rules_book().unwrap().rules.is_empty());

    let m = remember(&mut s, "One", "11:00").id;
    let message = refused(
        s.undo_memory(
            &UndoMemory {
                id: m.clone(),
                version: 1,
            },
            t("11:01"),
        ),
        ApiErrorCode::InvalidParams,
        Some("version"),
    );
    assert_eq!(message, "There's no earlier version to go back to.");
    s.edit_memory(
        &EditMemory {
            id: m.clone(),
            version: 1,
            text: "Two".to_owned(),
        },
        t("11:01"),
    )
    .unwrap();
    let back = s
        .undo_memory(
            &UndoMemory {
                id: m.clone(),
                version: 2,
            },
            t("11:02"),
        )
        .unwrap();
    assert_eq!((back.version, back.text.as_str()), (3, "One"));
    let again = s
        .undo_memory(&UndoMemory { id: m, version: 3 }, t("11:03"))
        .unwrap();
    assert_eq!((again.version, again.text.as_str()), (4, "Two"));
}

#[test]
fn a_write_that_changes_nothing_makes_no_version() {
    let mut s = store();
    let rule = add(&mut s, "Hide formatting findings", "10:00");
    let id = rule.id.clone();
    assert_eq!(
        s.set_rule_enabled(&enable(&id, 1, true), t("10:01"))
            .unwrap()
            .0,
        rule
    );
    assert_eq!(
        s.edit_rule(
            &edit(&id, 1, Some("Hide formatting findings"), Some(hide())),
            t("10:01")
        )
        .unwrap()
        .0,
        rule
    );
    assert_eq!(
        s.edit_rule(&edit(&id, 1, None, Some(hide())), t("10:01"))
            .unwrap()
            .0,
        rule
    );
    // The version is checked first.
    refused(
        s.set_rule_enabled(&enable(&id, 2, true), t("10:01")),
        ApiErrorCode::Conflict,
        None,
    );
    let fact = remember(&mut s, "Fact", "10:02");
    assert_eq!(
        s.edit_memory(
            &EditMemory {
                id: fact.id.clone(),
                version: 1,
                text: "Fact".to_owned(),
            },
            t("10:03"),
        )
        .unwrap(),
        fact
    );
    assert_eq!(history(&s, &id).versions.len(), 1);
    assert_eq!(memory_history(&s, &fact.id).versions.len(), 1);
}

#[test]
fn a_write_on_another_version_is_a_conflict_and_writes_nothing() {
    let mut s = store();
    let id = add(&mut s, "One", "10:00").id;
    s.edit_rule(&edit(&id, 1, Some("Two"), None), t("10:01"))
        .unwrap();
    let m = remember(&mut s, "One", "10:02").id;
    s.edit_memory(
        &EditMemory {
            id: m.clone(),
            version: 1,
            text: "Two".to_owned(),
        },
        t("10:03"),
    )
    .unwrap();
    let before = dump(&s);
    for stale in [1, 3] {
        let at = t("10:04");
        for message in [
            refused(
                s.edit_rule(&edit(&id, stale, Some("Three"), None), at),
                ApiErrorCode::Conflict,
                None,
            ),
            refused(
                s.set_rule_enabled(&enable(&id, stale, false), at),
                ApiErrorCode::Conflict,
                None,
            ),
            refused(
                s.remove_rule(&remove(&id, stale), at),
                ApiErrorCode::Conflict,
                None,
            ),
            refused(
                s.undo_rule(&undo(&id, stale), at),
                ApiErrorCode::Conflict,
                None,
            ),
        ] {
            assert_eq!(message, "The rule changed since you saw it.");
        }
        for message in [
            refused(
                s.edit_memory(
                    &EditMemory {
                        id: m.clone(),
                        version: stale,
                        text: "Three".to_owned(),
                    },
                    at,
                ),
                ApiErrorCode::Conflict,
                None,
            ),
            refused(
                s.remove_memory(
                    &RemoveMemory {
                        id: m.clone(),
                        version: stale,
                    },
                    at,
                ),
                ApiErrorCode::Conflict,
                None,
            ),
            refused(
                s.undo_memory(
                    &UndoMemory {
                        id: m.clone(),
                        version: stale,
                    },
                    at,
                ),
                ApiErrorCode::Conflict,
                None,
            ),
        ] {
            assert_eq!(message, "The memory changed since you saw it.");
        }
    }
    assert_eq!(dump(&s), before);
}

#[test]
fn an_unknown_or_removed_id_is_not_found_save_to_its_undo_and_history() {
    let mut s = store();
    let at = t("10:00");
    let nobody = rid("rule_00000000000000000000000000");
    refused(
        s.edit_rule(&edit(&nobody, 1, Some("x"), None), at),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.set_rule_enabled(&enable(&nobody, 1, true), at),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.remove_rule(&remove(&nobody, 1), at),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.undo_rule(&undo(&nobody, 2), at),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.rule_history(&GetRuleHistory { id: nobody }),
        ApiErrorCode::NotFound,
        None,
    );
    let none = mid("mem_00000000000000000000000000");
    let text = "x".to_owned();
    refused(
        s.edit_memory(
            &EditMemory {
                id: none.clone(),
                version: 1,
                text,
            },
            at,
        ),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.remove_memory(
            &RemoveMemory {
                id: none.clone(),
                version: 1,
            },
            at,
        ),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.undo_memory(
            &UndoMemory {
                id: none.clone(),
                version: 2,
            },
            at,
        ),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.memory_history(&GetMemoryHistory { id: none }),
        ApiErrorCode::NotFound,
        None,
    );

    let id = add(&mut s, "One", "10:00").id;
    s.remove_rule(&remove(&id, 1), t("10:01")).unwrap();
    let m = remember(&mut s, "One", "10:02").id;
    s.remove_memory(
        &RemoveMemory {
            id: m.clone(),
            version: 1,
        },
        t("10:03"),
    )
    .unwrap();
    let before = dump(&s);
    let at = t("10:04");
    refused(
        s.edit_rule(&edit(&id, 2, Some("x"), None), at),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.set_rule_enabled(&enable(&id, 2, false), at),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.remove_rule(&remove(&id, 2), at),
        ApiErrorCode::NotFound,
        None,
    );
    let text = "x".to_owned();
    refused(
        s.edit_memory(
            &EditMemory {
                id: m.clone(),
                version: 2,
                text,
            },
            at,
        ),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.remove_memory(
            &RemoveMemory {
                id: m.clone(),
                version: 2,
            },
            at,
        ),
        ApiErrorCode::NotFound,
        None,
    );
    assert_eq!(dump(&s), before);
    assert_eq!(history(&s, &id).versions.len(), 2);
    assert_eq!(memory_history(&s, &m).versions.len(), 2);
    assert!(!s.undo_rule(&undo(&id, 2), at).unwrap().0.removed);
    assert!(
        !s.undo_memory(&UndoMemory { id: m, version: 2 }, at)
            .unwrap()
            .removed
    );
}

#[test]
fn what_a_call_doesnt_check_out_is_refused_at_its_path_and_writes_nothing() {
    let mut s = store();
    let at = t("10:00");
    let id = add(&mut s, "One", "10:00").id;
    let m = remember(&mut s, "One", "10:00").id;
    let before = dump(&s);
    let blank = AddRule {
        name: " ".to_owned(),
        does: hide(),
        enabled: true,
    };
    refused(
        s.add_rule(&blank, at),
        ApiErrorCode::InvalidParams,
        Some("name"),
    );
    let shown = AddRule {
        name: "Hide".to_owned(),
        does: part(json!({"does": "hide", "kind": "change.comment", "findings": ["security"]})),
        enabled: true,
    };
    refused(
        s.add_rule(&shown, at),
        ApiErrorCode::InvalidParams,
        Some("does.findings[0]"),
    );
    refused(
        s.edit_rule(&edit(&id, 1, None, None), at),
        ApiErrorCode::InvalidParams,
        Some("name"),
    );
    refused(
        s.edit_rule(
            &edit(&id, 1, None, Some(part(json!({"does": "later"})))),
            at,
        ),
        ApiErrorCode::InvalidParams,
        Some("does"),
    );
    let long = "x".repeat(MAX_MEMORY_CHARS_FOR_TEST + 1);
    refused(
        s.add_memory(&AddMemory { text: long.clone() }, at),
        ApiErrorCode::InvalidParams,
        Some("text"),
    );
    refused(
        s.edit_memory(
            &EditMemory {
                id: m,
                version: 1,
                text: long,
            },
            at,
        ),
        ApiErrorCode::InvalidParams,
        Some("text"),
    );
    assert_eq!(dump(&s), before);
}

const MAX_MEMORY_CHARS_FOR_TEST: usize = armageddon_proto::local_api::rules::MAX_MEMORY_CHARS;

#[test]
fn room_is_a_hundred_rules_and_a_hundred_memories_not_removed() {
    let mut s = store();
    let mut rules = Vec::new();
    let mut memories = Vec::new();
    for n in 0..MAX_RULES {
        rules.push(add(&mut s, &format!("Rule {n}"), "10:00").id);
    }
    for n in 0..MAX_MEMORIES {
        memories.push(remember(&mut s, &format!("Fact {n}"), "10:00").id);
    }
    let before = dump(&s);
    let at = t("10:01");
    let one_more = AddRule {
        name: "One more".to_owned(),
        does: hide(),
        enabled: true,
    };
    let message = refused(
        s.add_rule(&one_more, at),
        ApiErrorCode::InvalidParams,
        Some("name"),
    );
    assert_eq!(
        message,
        "There's room for 100 rules. Remove one to add another."
    );
    let message = refused(
        s.add_memory(
            &AddMemory {
                text: "One more".to_owned(),
            },
            at,
        ),
        ApiErrorCode::InvalidParams,
        Some("text"),
    );
    assert_eq!(
        message,
        "There's room for 100 memories. Remove one to add another."
    );
    assert_eq!(dump(&s), before);

    // A removed one leaves its room, which its undo needs back.
    s.remove_rule(&remove(&rules[0], 1), at).unwrap();
    s.remove_memory(
        &RemoveMemory {
            id: memories[0].clone(),
            version: 1,
        },
        at,
    )
    .unwrap();
    let (taken, _) = s.add_rule(&one_more, at).unwrap();
    s.add_memory(
        &AddMemory {
            text: "One more".to_owned(),
        },
        at,
    )
    .unwrap();
    let before = dump(&s);
    let message = refused(
        s.undo_rule(&undo(&rules[0], 2), at),
        ApiErrorCode::InvalidParams,
        Some("id"),
    );
    assert_eq!(
        message,
        "There's room for 100 rules. Remove one to bring this back."
    );
    let message = refused(
        s.undo_memory(
            &UndoMemory {
                id: memories[0].clone(),
                version: 2,
            },
            at,
        ),
        ApiErrorCode::InvalidParams,
        Some("id"),
    );
    assert_eq!(
        message,
        "There's room for 100 memories. Remove one to bring this back."
    );
    assert_eq!(dump(&s), before);
    // An edit, or an undo that doesn't bring one back, needs no room.
    s.edit_rule(&edit(&rules[1], 1, Some("Renamed"), None), at)
        .unwrap();
    s.undo_rule(&undo(&rules[1], 2), at).unwrap();
    s.edit_memory(
        &EditMemory {
            id: memories[1].clone(),
            version: 1,
            text: "Renamed".to_owned(),
        },
        at,
    )
    .unwrap();
    s.undo_memory(
        &UndoMemory {
            id: memories[1].clone(),
            version: 2,
        },
        at,
    )
    .unwrap();
    // With room again, the undo brings it back.
    s.remove_rule(&remove(&taken.id, 1), at).unwrap();
    assert!(!s.undo_rule(&undo(&rules[0], 2), at).unwrap().0.removed);
    assert_eq!(s.rules_book().unwrap().rules.len(), MAX_RULES);
}

#[test]
fn history_holds_fifty_newest_and_counts_the_rest() {
    let mut s = store();
    let id = add(&mut s, "Toggle", "10:00").id;
    for v in 1..=60 {
        s.set_rule_enabled(&enable(&id, v, v % 2 == 0), t("10:01"))
            .unwrap();
    }
    let h = history(&s, &id);
    h.check().unwrap();
    assert_eq!(h.versions.len(), MAX_HISTORY);
    assert_eq!((h.versions[0].version, h.versions[49].version), (61, 12));
    assert_eq!(h.more, 11);
    let m = remember(&mut s, "Fact", "10:00").id;
    for v in 1..=50 {
        s.edit_memory(
            &EditMemory {
                id: m.clone(),
                version: v,
                text: format!("Fact {v}"),
            },
            t("10:01"),
        )
        .unwrap();
    }
    let h = memory_history(&s, &m);
    h.check().unwrap();
    assert_eq!(
        (h.versions.len(), h.versions[0].version, h.more),
        (50, 51, 1)
    );
}

// ---------------------------------------------------------------------------------------------
// V49 as SQL sees it.

fn sql(c: &Connection, statement: &str) -> rusqlite::Result<usize> {
    c.execute(statement, [])
}

#[track_caller]
fn aborts(r: rusqlite::Result<usize>, why: &str) {
    let e = r.unwrap_err().to_string();
    assert!(e.contains(why), "{e}");
}

#[track_caller]
fn takes(r: rusqlite::Result<usize>) {
    assert_eq!(r.unwrap(), 1);
}

const CHECK: &str = "CHECK constraint failed";
const HIDE: &str = r#"{"does":"hide","kind":"change.comment","findings":["formatting"]}"#;
const YOU: &str = r#"{"origin":"you_said","at":"2026-12-17T10:00:00Z"}"#;

/// A rule row `n` as SQL would add it, with `over` in place of its columns.
fn raw_rule(c: &Connection, n: u32, over: &[(&str, &str)]) -> rusqlite::Result<usize> {
    let mut cols = [
        ("id", format!("'rule_{n:026}'")),
        ("version", "1".to_owned()),
        ("name", "'x'".to_owned()),
        ("does", format!("'{HIDE}'")),
        ("origin", format!("'{YOU}'")),
        ("enabled", "1".to_owned()),
        ("removed", "0".to_owned()),
        ("applied", "0".to_owned()),
        ("change", r#"'{"change":"added"}'"#.to_owned()),
        ("updated_at", "1".to_owned()),
    ];
    for (col, value) in over {
        cols.iter_mut().find(|(c, _)| c == col).unwrap().1 = (*value).to_owned();
    }
    let names: Vec<_> = cols.iter().map(|(c, _)| *c).collect();
    let values: Vec<_> = cols.iter().map(|(_, v)| v.as_str()).collect();
    sql(
        c,
        &format!(
            "INSERT INTO rules ({}) VALUES ({})",
            names.join(", "),
            values.join(", ")
        ),
    )
}

fn raw_memory(c: &Connection, n: u32, over: &[(&str, &str)]) -> rusqlite::Result<usize> {
    let mut cols = [
        ("id", format!("'mem_{n:026}'")),
        ("version", "1".to_owned()),
        ("text", "'x'".to_owned()),
        ("origin", format!("'{YOU}'")),
        ("removed", "0".to_owned()),
        ("change", r#"'{"change":"added"}'"#.to_owned()),
        ("updated_at", "1".to_owned()),
    ];
    for (col, value) in over {
        cols.iter_mut().find(|(c, _)| c == col).unwrap().1 = (*value).to_owned();
    }
    let names: Vec<_> = cols.iter().map(|(c, _)| *c).collect();
    let values: Vec<_> = cols.iter().map(|(_, v)| v.as_str()).collect();
    sql(
        c,
        &format!(
            "INSERT INTO memories ({}) VALUES ({})",
            names.join(", "),
            values.join(", ")
        ),
    )
}

fn versions(c: &Connection, table: &str) -> Vec<Vec<Value>> {
    let mut stmt = c
        .prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))
        .unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| {
        Ok((0..n).map(|i| r.get::<_, Value>(i).unwrap()).collect())
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

#[test]
fn a_rule_or_memory_starts_at_its_first_version() {
    let s = store();
    let c = s.connection();
    let first = "a rule starts at its first version";
    aborts(raw_rule(c, 1, &[("version", "2")]), first);
    aborts(raw_rule(c, 1, &[("removed", "1")]), first);
    for change in ["edited", "enabled", "disabled", "removed"] {
        let change = format!(r#"'{{"change":"{change}"}}'"#);
        aborts(raw_rule(c, 1, &[("change", &change)]), first);
    }
    takes(raw_rule(
        c,
        1,
        &[("change", r#"'{"change":"accepted","proposal":"prop_1"}'"#)],
    ));
    takes(raw_rule(c, 2, &[]));
    let first = "a memory starts at its first version";
    aborts(raw_memory(c, 1, &[("version", "2")]), first);
    aborts(raw_memory(c, 1, &[("removed", "1")]), first);
    aborts(
        raw_memory(c, 1, &[("change", r#"'{"change":"edited"}'"#)]),
        first,
    );
    takes(raw_memory(c, 1, &[]));
}

#[test]
fn versions_are_written_from_the_row_and_never_change() {
    let s = store();
    let c = s.connection();
    takes(raw_rule(c, 1, &[]));
    takes(raw_memory(c, 1, &[]));
    let added = text(r#"{"change":"added"}"#);
    assert_eq!(
        versions(c, "rule_versions"),
        [vec![
            Value::Integer(1),
            Value::Integer(1),
            text("x"),
            text(HIDE),
            Value::Integer(1),
            Value::Integer(0),
            added.clone(),
            Value::Integer(1),
        ]]
    );
    assert_eq!(
        versions(c, "memory_versions"),
        [vec![
            Value::Integer(1),
            Value::Integer(1),
            text("x"),
            Value::Integer(0),
            added.clone(),
            Value::Integer(1),
        ]]
    );
    takes(sql(
        c,
        r#"UPDATE rules SET version=2, name='y', enabled=0, change='{"change":"edited"}', updated_at=2"#,
    ));
    takes(sql(c, "UPDATE rules SET applied=3"));
    takes(sql(c, "UPDATE rules SET version=version, applied=4"));
    takes(sql(
        c,
        r#"UPDATE memories SET version=2, text='y', removed=1, change='{"change":"removed"}', updated_at=2"#,
    ));
    let rules = versions(c, "rule_versions");
    assert_eq!(rules.len(), 2, "applied alone is no version: {rules:?}");
    assert_eq!(
        rules[1],
        [
            Value::Integer(1),
            Value::Integer(2),
            text("y"),
            text(HIDE),
            Value::Integer(0),
            Value::Integer(0),
            text(r#"{"change":"edited"}"#),
            Value::Integer(2),
        ]
    );
    assert_eq!(
        versions(c, "memory_versions")[1],
        [
            Value::Integer(1),
            Value::Integer(2),
            text("y"),
            Value::Integer(1),
            text(r#"{"change":"removed"}"#),
            Value::Integer(2),
        ]
    );
    let fixed = "a version is what it was";
    for table in ["rule_versions", "memory_versions"] {
        aborts(
            sql(c, &format!("UPDATE {table} SET at=9 WHERE version=1")),
            fixed,
        );
        aborts(
            sql(c, &format!("DELETE FROM {table} WHERE version=1")),
            fixed,
        );
    }
}

#[test]
fn what_a_rule_or_memory_is_never_changes_and_it_is_kept() {
    let s = store();
    let c = s.connection();
    takes(raw_rule(c, 1, &[]));
    takes(raw_memory(c, 1, &[]));
    let other = r#"'{"origin":"you_said","at":"2026-12-17T11:00:00Z"}'"#;
    for (table, why) in [
        ("rules", "a rule is the one it was"),
        ("memories", "a memory is the one it was"),
    ] {
        for set in [
            "seq=9".to_owned(),
            "id='x_1'".to_owned(),
            format!("origin={other}"),
        ] {
            aborts(
                sql(
                    c,
                    &format!(
                        r#"UPDATE {table} SET {set}, version=2, change='{{"change":"edited"}}'"#
                    ),
                ),
                why,
            );
        }
    }
    aborts(
        sql(c, "DELETE FROM rules"),
        "a rule is removed, never deleted",
    );
    aborts(
        sql(c, "DELETE FROM memories"),
        "a memory is removed, never deleted",
    );
}

#[test]
fn a_rule_or_memory_changes_only_by_its_next_version() {
    let s = store();
    let c = s.connection();
    takes(raw_rule(c, 1, &[]));
    takes(raw_memory(c, 1, &[]));
    let next = "a rule changes by its next version";
    let edited = r#"change='{"change":"edited"}'"#;
    aborts(
        sql(c, &format!("UPDATE rules SET version=3, {edited}")),
        next,
    );
    // Each shown column alone, without the next version.
    for set in [
        "name='y'".to_owned(),
        format!("does='{}'", r#"{"does":"guide"}"#),
        "enabled=0".to_owned(),
        "removed=1".to_owned(),
        edited.to_owned(),
        "updated_at=2".to_owned(),
    ] {
        aborts(sql(c, &format!("UPDATE rules SET {set}")), next);
    }
    for change in [
        r#"'{"change":"added"}'"#,
        r#"'{"change":"accepted","proposal":"prop_1"}'"#,
    ] {
        aborts(
            sql(c, &format!("UPDATE rules SET version=2, change={change}")),
            next,
        );
    }
    takes(sql(c, &format!("UPDATE rules SET version=2, {edited}")));
    aborts(
        sql(c, &format!("UPDATE rules SET version=1, {edited}")),
        next,
    );
    takes(sql(c, "UPDATE rules SET applied=2"));
    aborts(
        sql(c, "UPDATE rules SET applied=1"),
        "applied never goes down",
    );
    takes(sql(c, "UPDATE rules SET applied=2"));

    let next = "a memory changes by its next version";
    aborts(
        sql(c, &format!("UPDATE memories SET version=3, {edited}")),
        next,
    );
    for set in ["text='y'", "removed=1", edited, "updated_at=2"] {
        aborts(sql(c, &format!("UPDATE memories SET {set}")), next);
    }
    aborts(
        sql(
            c,
            r#"UPDATE memories SET version=2, change='{"change":"added"}'"#,
        ),
        next,
    );
    takes(sql(c, &format!("UPDATE memories SET version=2, {edited}")));
    aborts(
        sql(c, &format!("UPDATE memories SET version=1, {edited}")),
        next,
    );
}

#[test]
fn room_holds_in_sql_on_adding_and_on_coming_back() {
    let s = store();
    let c = s.connection();
    for n in 0..100 {
        takes(raw_rule(c, n, &[]));
        takes(raw_memory(c, n, &[]));
    }
    aborts(raw_rule(c, 100, &[]), "no room for this rule");
    aborts(raw_memory(c, 100, &[]), "no room for this memory");
    let removed = r#"removed=1, version=2, change='{"change":"removed"}'"#;
    let back = r#"removed=0, version=3, change='{"change":"undone","to":1}'"#;
    takes(sql(c, &format!("UPDATE rules SET {removed} WHERE seq=1")));
    takes(sql(
        c,
        &format!("UPDATE memories SET {removed} WHERE seq=1"),
    ));
    takes(raw_rule(c, 100, &[]));
    takes(raw_memory(c, 100, &[]));
    aborts(
        sql(c, &format!("UPDATE rules SET {back} WHERE seq=1")),
        "no room for this rule",
    );
    aborts(
        sql(c, &format!("UPDATE memories SET {back} WHERE seq=1")),
        "no room for this memory",
    );
    // Coming back is checked only for one removed: an edit of a full book is fine.
    takes(sql(
        c,
        r#"UPDATE rules SET name='y', version=2, change='{"change":"edited"}' WHERE seq=2"#,
    ));
    takes(sql(
        c,
        r#"UPDATE memories SET text='y', version=2, change='{"change":"edited"}' WHERE seq=2"#,
    ));
    // Naming `removed` without bringing one back, as the store's writes do.
    takes(sql(
        c,
        r#"UPDATE rules SET removed=0, version=3, change='{"change":"edited"}' WHERE seq=2"#,
    ));
    takes(sql(
        c,
        r#"UPDATE memories SET removed=0, version=3, change='{"change":"edited"}' WHERE seq=2"#,
    ));
    takes(sql(c, &format!("UPDATE rules SET {removed} WHERE seq=3")));
    takes(sql(
        c,
        &format!("UPDATE memories SET {removed} WHERE seq=3"),
    ));
    takes(sql(c, &format!("UPDATE rules SET {back} WHERE seq=1")));
    takes(sql(c, &format!("UPDATE memories SET {back} WHERE seq=1")));
}

#[test]
fn a_rule_or_memory_row_holds_together() {
    let s = store();
    let c = s.connection();
    let rules: &[&[(&str, &str)]] = &[
        &[("version", "0")],
        &[("version", "4294967296")],
        &[("does", "'{'")],
        &[("does", r#"'{"kind":"x"}'"#)],
        &[("origin", "'{'")],
        &[("origin", r#"'{"at":1}'"#)],
        &[("enabled", "2")],
        &[("removed", "2")],
        &[("applied", "-1")],
        &[("applied", "4294967296")],
        &[("change", "'{'")],
        &[("change", r#"'{"change":"other"}'"#)],
        &[("change", r#"'{"change":"accepted"}'"#)],
        &[("change", r#"'{"change":"added","proposal":"prop_1"}'"#)],
        &[("change", r#"'{"change":"added","to":1}'"#)],
        &[("change", r#"'{"change":"accepted","proposal":1}'"#)],
        &[("version", "2"), ("change", r#"'{"change":"undone"}'"#)],
    ];
    for (n, over) in rules.iter().enumerate() {
        let r = raw_rule(c, u32::try_from(n).unwrap(), over);
        let e = r.unwrap_err().to_string();
        assert!(
            e.contains(CHECK)
                || e.contains("a rule starts at its first version")
                || e.contains("malformed JSON"),
            "{over:?}: {e}"
        );
    }
    let memories: &[&[(&str, &str)]] = &[
        &[("version", "0")],
        &[("origin", r#"'{"at":1}'"#)],
        &[("removed", "2")],
        &[("change", r#"'{"change":"enabled"}'"#)],
        &[("change", r#"'{"change":"accepted","proposal":"prop_1"}'"#)],
        &[("change", r#"'{"change":"added","to":1}'"#)],
        &[("change", r#"'{"change":"added","proposal":"prop_1"}'"#)],
    ];
    for (n, over) in memories.iter().enumerate() {
        let r = raw_memory(c, u32::try_from(n).unwrap(), over);
        let e = r.unwrap_err().to_string();
        assert!(
            e.contains(CHECK)
                || e.contains("a memory starts at its first version")
                || e.contains("malformed JSON"),
            "{over:?}: {e}"
        );
    }
    // An undo names a version before its own; accepted names its card.
    takes(raw_rule(c, 50, &[("applied", "4294967295")]));
    takes(raw_memory(c, 50, &[]));
    for set in [
        r#"removed=2, version=2, change='{"change":"removed"}'"#,
        r#"enabled=2, version=2, change='{"change":"enabled"}'"#,
        r#"version=2, change='{"change":"other"}'"#,
        r#"version=2, change='{"change":"undone"}'"#,
    ] {
        aborts(sql(c, &format!("UPDATE rules SET {set}")), CHECK);
    }
    for set in [
        r#"removed=2, version=2, change='{"change":"removed"}'"#,
        r#"version=2, change='{"change":"enabled"}'"#,
        r#"version=2, change='{"change":"undone"}'"#,
        r#"version=2, change='{"change":"edited","to":1}'"#,
        r#"version=2, change='{"change":"edited","proposal":"p"}'"#,
    ] {
        aborts(sql(c, &format!("UPDATE memories SET {set}")), CHECK);
    }
    for to in ["0", "2", r#""1""#, "1.0"] {
        let set = format!(r#"version=2, change='{{"change":"undone","to":{to}}}'"#);
        aborts(sql(c, &format!("UPDATE rules SET {set}")), CHECK);
        aborts(sql(c, &format!("UPDATE memories SET {set}")), CHECK);
    }
    aborts(
        sql(
            c,
            r#"UPDATE rules SET version=2, change='{"change":"edited","to":1}'"#,
        ),
        CHECK,
    );
    aborts(
        sql(
            c,
            r#"UPDATE rules SET version=2, change='{"change":"edited","proposal":"p"}'"#,
        ),
        CHECK,
    );
    takes(sql(
        c,
        r#"UPDATE rules SET version=2, change='{"change":"undone","to":1}'"#,
    ));
    takes(sql(
        c,
        r#"UPDATE memories SET version=2, change='{"change":"undone","to":1}'"#,
    ));
}

#[test]
fn drafter_guidance_matches_enabled_guides_and_live_memories_in_order() {
    let mut s = store();
    let slack: BridgeId = "slack".try_into().unwrap();
    let email: BridgeId = "email".try_into().unwrap();
    let reply: ActionKind = "message.reply".try_into().unwrap();
    let comment: ActionKind = "change.comment".try_into().unwrap();

    let add_part = |s: &mut Store, name: &str, does: RulePart, enabled: bool| {
        s.add_rule(
            &AddRule {
                name: name.to_owned(),
                does,
                enabled,
            },
            t("10:00"),
        )
        .unwrap()
        .0
    };

    let g_all = add_part(
        &mut s,
        "All drafts concise",
        RulePart::Guide {
            bridge: None,
            kind: None,
        },
        true,
    );
    let _g_disabled = add_part(
        &mut s,
        "Disabled guide",
        RulePart::Guide {
            bridge: None,
            kind: None,
        },
        false,
    );
    let g_removed = add_part(
        &mut s,
        "Removed guide",
        RulePart::Guide {
            bridge: None,
            kind: None,
        },
        true,
    );
    s.remove_rule(&remove(&g_removed.id, 1), t("10:01"))
        .unwrap();
    let g_slack = add_part(
        &mut s,
        "Slack casual tone",
        RulePart::Guide {
            bridge: Some(slack.clone()),
            kind: None,
        },
        true,
    );
    let _g_email = add_part(
        &mut s,
        "Email formal tone",
        RulePart::Guide {
            bridge: Some(email.clone()),
            kind: None,
        },
        true,
    );
    let g_reply = add_part(
        &mut s,
        "Replies stay short",
        RulePart::Guide {
            bridge: None,
            kind: Some(reply.clone()),
        },
        true,
    );
    let _g_comment = add_part(
        &mut s,
        "Comments cite lines",
        RulePart::Guide {
            bridge: None,
            kind: Some(comment.clone()),
        },
        true,
    );
    let g_both = add_part(
        &mut s,
        "Slack replies have no sign-off",
        RulePart::Guide {
            bridge: Some(slack.clone()),
            kind: Some(reply.clone()),
        },
        true,
    );
    // Non-guide rules are excluded.
    let _hide = add(&mut s, "Hide formatting", "10:00");
    let _never = add_part(
        &mut s,
        "Never general",
        part(json!({"does": "never", "bridge": "slack", "target": "slack:channel:C1"})),
        true,
    );
    let _ask = add_part(
        &mut s,
        "Ask on slack",
        part(
            json!({"does": "ask", "bridge": "slack", "kind": "message.reply", "scope": "channel:C1"}),
        ),
        true,
    );

    let m1 = remember(&mut s, "I lead payments.", "10:00");
    let m_removed = remember(&mut s, "Old team.", "10:00");
    s.remove_memory(
        &RemoveMemory {
            id: m_removed.id,
            version: 1,
        },
        t("10:01"),
    )
    .unwrap();
    let m2 = remember(&mut s, "Prefer UTC timestamps.", "10:02");

    let got = s.drafter_guidance(&slack, &reply).unwrap();
    assert_eq!(
        got.rules,
        vec![
            (g_all.id.clone(), "All drafts concise".to_owned()),
            (g_slack.id.clone(), "Slack casual tone".to_owned()),
            (g_reply.id.clone(), "Replies stay short".to_owned()),
            (
                g_both.id.clone(),
                "Slack replies have no sign-off".to_owned(),
            ),
        ]
    );
    assert_eq!(got.memories, vec![m1.text, m2.text]);

    // Email replies get all-drafts + email + message.reply (not slack-scoped).
    let email_got = s.drafter_guidance(&email, &reply).unwrap();
    let email_names: Vec<&str> = email_got.rules.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(
        email_names,
        vec![
            "All drafts concise",
            "Email formal tone",
            "Replies stay short",
        ]
    );

    // applied_by_ids increments once per distinct id, never bumps version, and caps at u32::MAX.
    applied_by_ids(
        s.connection(),
        &[g_all.id.clone(), g_all.id.clone(), g_slack.id.clone()],
    )
    .unwrap();
    let book = s.rules_book().unwrap();
    let by_id = |id: &RuleId| book.rules.iter().find(|r| &r.id == id).unwrap();
    assert_eq!((by_id(&g_all.id).applied, by_id(&g_all.id).version), (1, 1));
    assert_eq!(
        (by_id(&g_slack.id).applied, by_id(&g_slack.id).version),
        (1, 1)
    );
    assert_eq!(by_id(&g_reply.id).applied, 0);

    sql(
        s.connection(),
        &format!(
            "UPDATE rules SET applied = 4294967295 WHERE id = '{}'",
            g_all.id.as_str()
        ),
    )
    .unwrap();
    applied_by_ids(s.connection(), std::slice::from_ref(&g_all.id)).unwrap();
    assert_eq!(
        s.rules_book()
            .unwrap()
            .rules
            .iter()
            .find(|r| r.id == g_all.id)
            .unwrap()
            .applied,
        u32::MAX
    );
}
