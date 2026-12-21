use std::fmt::Debug;

use super::*;
use armageddon_proto::local_api::pins::{
    Button, Buttons, CheckItem, Checklist, Choice, MAX_PIN_BYTES,
};

fn t(hm: &str) -> jiff::Timestamp {
    format!("2026-12-17T{hm}:00Z").parse().unwrap()
}

fn ses(n: u32) -> SessionId {
    SessionId::try_from(format!("ses_{n:026}").as_str()).unwrap()
}

fn bid(s: &str) -> BlockId {
    BlockId::try_from(s).unwrap()
}

const WS: &str = "ws_00000000000000000000000001";

fn store() -> Store {
    let s = Store::open_in_memory().unwrap();
    s.connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'PAY-42 Refund rounding', 'doing', 0, 0)",
            [WS],
        )
        .unwrap();
    s
}

/// Session `n`, working, as `kind`.
fn session(s: &Store, n: u32, kind: &str) {
    s.connection()
        .execute(
            "INSERT INTO agent_sessions (id, kind, capability, cwd, claude_session_id, model, state, state_name,
               started_at, ran_ms, host)
             VALUES (?1, ?2, 'read_only', '', ?1, '', '{\"state\":\"working\"}', 'working', 0, 0, '{}')",
            params![ses(n).as_str(), kind],
        )
        .unwrap();
}

fn end(s: &Store, n: u32) {
    s.connection()
        .execute(
            "UPDATE agent_sessions SET state='{\"state\":\"done\"}', state_name='done',
               ended_at=1 WHERE id=?1",
            [ses(n).as_str()],
        )
        .unwrap();
}

/// Queued again, as a message to an ended session does.
fn again(s: &Store, n: u32) {
    s.connection()
        .execute(
            "UPDATE agent_sessions SET state='{\"state\":\"queued\"}', state_name='queued',
               ended_at=NULL WHERE id=?1",
            [ses(n).as_str()],
        )
        .unwrap();
}

fn text(s: &str) -> Block {
    Block::Text {
        markdown: s.to_owned(),
    }
}

fn choice(id: &str, question: &str, choices: &[&str]) -> Block {
    Block::Choice(Choice {
        id: bid(id),
        question: question.to_owned(),
        choices: choices.iter().map(|&c| c.to_owned()).collect(),
        chosen: None,
    })
}

fn buttons(id: &str, labels: &[&str]) -> Block {
    Block::Buttons(Buttons {
        id: bid(id),
        buttons: labels
            .iter()
            .enumerate()
            .map(|(n, &label)| Button {
                id: bid(&format!("b{n}")),
                label: label.to_owned(),
                primary: false,
                icon: None,
            })
            .collect(),
        awaits: true,
        pressed: None,
    })
}

fn checklist(id: &str, items: &[(&str, bool)]) -> Block {
    Block::Checklist(Checklist {
        id: bid(id),
        items: items
            .iter()
            .map(|&(item, done)| CheckItem {
                id: bid(item),
                text: item.to_owned(),
                done,
                note: None,
            })
            .collect(),
    })
}

fn input(id: &str) -> Block {
    Block::Input {
        id: bid(id),
        placeholder: "Note".to_owned(),
        button: "Send".to_owned(),
    }
}

fn pin_set(key: &str, blocks: Vec<Block>) -> SetPin {
    SetPin {
        key: bid(key),
        title: "Plan: fix test_proration".to_owned(),
        workstream: None,
        wide: false,
        until: None,
        blocks,
    }
}

fn set(s: &mut Store, n: u32, set: &SetPin, at: &str) -> Pin {
    let out = s.set_pin(&ses(n), set, t(at)).unwrap();
    let Some(PinsChange::Changed { pin }) = out.changes.last() else {
        panic!("{out:?}")
    };
    assert_eq!(pin.id, out.pin);
    *pin.clone()
}

fn press(s: &mut Store, pin: &Pin, block: &str, what: Press) -> Result<PinPress, CallError> {
    s.press_pin(
        &PressPin {
            pin: pin.id.clone(),
            version: pin.version,
            block: bid(block),
            press: what,
        },
        t("12:00"),
    )
}

fn pressed(s: &mut Store, pin: &Pin, block: &str, what: Press) -> Pin {
    let PinsChange::Changed { pin } = press(s, pin, block, what).unwrap().change else {
        panic!()
    };
    *pin
}

fn listed(s: &Store) -> Vec<Pin> {
    let list = s.pins().unwrap();
    list.check().unwrap();
    list.pins
}

#[track_caller]
fn refused<T: Debug>(r: Result<T, CallError>, code: ApiErrorCode, path: Option<&str>) {
    match r {
        Err(CallError::Refused(e)) => {
            assert_eq!(e.code, code, "{e:?}");
            assert_eq!(e.details.path.as_deref(), path, "{e:?}");
        }
        other => panic!("{other:?}"),
    }
}

fn shown_count(s: &Store) -> i64 {
    s.connection()
        .query_row("SELECT count(*) FROM pins WHERE gone IS NULL", [], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn a_set_makes_the_pin_or_its_next_version_in_the_order_first_set() {
    let mut s = store();
    session(&s, 1, "subagent");
    let mut a = pin_set("plan", vec![text("Step one")]);
    a.workstream = Some(WS.parse().unwrap());
    let first = set(&mut s, 1, &a, "10:00");
    assert_eq!((first.version, first.kind.clone()), (1, PinKind::Agent));
    assert_eq!(
        first.by,
        PinBy::Agent {
            kind: AgentKind::Subagent,
            session: ses(1)
        }
    );
    assert_eq!(
        first.workstream.as_ref().map(|w| w.title.as_str()),
        Some("PAY-42 Refund rounding")
    );
    set(&mut s, 1, &pin_set("notes", vec![text("Notes")]), "10:01");
    // A rename shows on the next set: the title is as it was set.
    s.connection()
        .execute("UPDATE workstreams SET title='Renamed'", [])
        .unwrap();
    assert_eq!(
        listed(&s)[0].workstream.as_ref().map(|w| w.title.as_str()),
        Some("PAY-42 Refund rounding")
    );
    let again = set(&mut s, 1, &a, "10:05");
    assert_eq!((again.id.clone(), again.version), (first.id.clone(), 2));
    assert_eq!(again.updated_at, Timestamp::from(t("10:05")));
    assert_eq!(
        again.workstream.map(|w| w.title),
        Some("Renamed".to_owned())
    );
    let list = listed(&s);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0].id, first.id, "it keeps its place");
    assert_eq!(s.pins_of_session(&ses(1)).unwrap().len(), 2);
    assert!(s.pins_of_session(&ses(2)).unwrap().is_empty());
}

#[test]
fn a_set_that_keeps_the_question_or_the_buttons_keeps_your_answer() {
    let mut s = store();
    session(&s, 1, "subagent");
    let q = || {
        choice(
            "round",
            "Round half-even or half-up?",
            &["Half-even", "Half-up"],
        )
    };
    let row = || buttons("plan", &["Ask for changes", "Approve"]);
    let pin = set(&mut s, 1, &pin_set("p", vec![q(), row()]), "10:00");
    assert!(pin.waits_on_you);
    let pin = pressed(&mut s, &pin, "round", Press::Choose { index: 1 });
    let pin = pressed(&mut s, &pin, "plan", Press::Button { id: bid("b1") });
    assert!(!pin.waits_on_you);
    let kept = set(&mut s, 1, &pin_set("p", vec![q(), row()]), "10:05");
    assert_eq!(kept.blocks, pin.blocks);
    assert!(!kept.waits_on_you);
    // A changed question, choices or buttons ask again.
    for blocks in [
        vec![
            choice("round", "Round half-up?", &["Half-even", "Half-up"]),
            row(),
        ],
        vec![
            choice("round", "Round half-even or half-up?", &["Half-even", "Up"]),
            row(),
        ],
        vec![q(), buttons("plan", &["Ask for changes", "Ship it"])],
    ] {
        let pin = set(&mut s, 1, &pin_set("p", vec![q(), row()]), "10:06");
        let pin = pressed(&mut s, &pin, "round", Press::Choose { index: 1 });
        let pin = pressed(&mut s, &pin, "plan", Press::Button { id: bid("b1") });
        assert!(!pin.waits_on_you);
        let asked = set(&mut s, 1, &pin_set("p", blocks.clone()), "10:07");
        assert!(asked.waits_on_you, "{blocks:?}");
        let answers = asked
            .blocks
            .iter()
            .filter(|b| match b {
                Block::Choice(c) => c.chosen.is_some(),
                Block::Buttons(r) => r.pressed.is_some(),
                _ => false,
            })
            .count();
        assert_eq!(
            answers, 1,
            "only the unchanged one keeps its answer: {blocks:?}"
        );
    }
    // An agent never sends one.
    let mut theirs = q();
    if let Block::Choice(c) = &mut theirs {
        c.chosen = Some(0);
    }
    refused(
        s.set_pin(&ses(1), &pin_set("p", vec![theirs]), t("10:08")),
        ApiErrorCode::InvalidParams,
        Some("blocks[0].chosen"),
    );
}

#[test]
fn your_tick_wins_over_the_next_set_and_the_set_after_may_change_it() {
    let mut s = store();
    session(&s, 1, "subagent");
    // A second list with an item of the same id: a tick is its own block's.
    let list = |a, b| {
        pin_set(
            "today",
            vec![
                checklist("todo", &[("a", a), ("b", b)]),
                checklist("later", &[("a", false)]),
            ],
        )
    };
    let done = |p: &Pin| {
        p.blocks
            .iter()
            .flat_map(|b| match b {
                Block::Checklist(l) => l.items.iter().map(|i| i.done).collect::<Vec<_>>(),
                _ => panic!(),
            })
            .collect::<Vec<_>>()
    };
    let pin = set(&mut s, 1, &list(false, true), "10:00");
    let pin = pressed(
        &mut s,
        &pin,
        "todo",
        Press::Tick {
            item: bid("a"),
            done: true,
        },
    );
    pressed(
        &mut s,
        &pin,
        "todo",
        Press::Tick {
            item: bid("b"),
            done: false,
        },
    );
    // The agent hadn't heard: its set keeps both ticks.
    let pin = set(&mut s, 1, &list(false, true), "10:01");
    assert_eq!(done(&pin), [true, false, false]);
    // It had now: the set after is its own.
    let pin = set(&mut s, 1, &list(false, true), "10:02");
    assert_eq!(done(&pin), [false, true, false]);
}

#[test]
fn a_set_is_refused_with_words_the_agent_can_act_on() {
    let mut s = store();
    session(&s, 1, "subagent");
    session(&s, 2, "subagent");
    for key in ["a", "b", "c", "d"] {
        set(&mut s, 1, &pin_set(key, vec![text(key)]), "10:00");
    }
    refused(
        s.set_pin(&ses(1), &pin_set("e", vec![text("e")]), t("10:01")),
        ApiErrorCode::InvalidParams,
        Some("key"),
    );
    // One of its four again is fine.
    set(&mut s, 1, &pin_set("a", vec![text("a2")]), "10:01");
    let mut late = pin_set("late", vec![text("x")]);
    late.until = Some(Timestamp::from(t("10:00")));
    refused(
        s.set_pin(&ses(2), &late, t("10:00")),
        ApiErrorCode::InvalidParams,
        Some("until"),
    );
    refused(
        s.set_pin(&ses(9), &pin_set("x", vec![text("x")]), t("10:00")),
        ApiErrorCode::NotFound,
        None,
    );
    let mut nowhere = pin_set("x", vec![text("x")]);
    nowhere.workstream = Some("ws_00000000000000000000000009".parse().unwrap());
    refused(
        s.set_pin(&ses(2), &nowhere, t("10:00")),
        ApiErrorCode::NotFound,
        None,
    );
    end(&s, 2);
    refused(
        s.set_pin(&ses(2), &pin_set("x", vec![text("x")]), t("10:00")),
        ApiErrorCode::Unavailable,
        None,
    );
    assert_eq!(shown_count(&s), 4);
}

#[test]
fn a_pin_you_unpinned_leaves_and_is_never_set_again() {
    let mut s = store();
    session(&s, 1, "subagent");
    let pin = set(&mut s, 1, &pin_set("p", vec![text("x")]), "10:00");
    assert_eq!(
        s.unpin_pin(
            &UnpinPin {
                pin: pin.id.clone()
            },
            t("10:01")
        )
        .unwrap(),
        PinsChange::Removed { id: pin.id.clone() }
    );
    assert!(listed(&s).is_empty());
    refused(
        s.unpin_pin(
            &UnpinPin {
                pin: pin.id.clone(),
            },
            t("10:02"),
        ),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        press(&mut s, &pin, "x", Press::Choose { index: 0 }),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.set_pin(&ses(1), &pin_set("p", vec![text("x")]), t("10:03")),
        ApiErrorCode::InvalidParams,
        Some("key"),
    );
    // It no longer takes room.
    for key in ["a", "b", "c", "d"] {
        set(&mut s, 1, &pin_set(key, vec![text(key)]), "10:04");
    }
}

/// What a restart reads: every owner's kept presses, oldest first, a page after a seq.
#[test]
fn pending_presses_reads_every_owners_presses_in_order_a_page_at_a_time() {
    let mut s = store();
    session(&s, 1, "subagent");
    session(&s, 2, "subagent");
    let one = set(&mut s, 1, &pin_set("p", vec![input("note")]), "10:00");
    let two = set(&mut s, 2, &pin_set("p", vec![input("note")]), "10:00");
    let words = |w: &str| Press::Input { text: w.to_owned() };
    let one = pressed(&mut s, &one, "note", words("a"));
    pressed(&mut s, &two, "note", words("b"));
    pressed(&mut s, &one, "note", words("c"));
    let owed = s.pending_presses(0, 10).unwrap();
    let seen: Vec<_> = owed
        .iter()
        .map(|o| (o.session.clone(), o.press.pressed.press.clone()))
        .collect();
    assert_eq!(
        seen,
        [
            (ses(1), words("a")),
            (ses(2), words("b")),
            (ses(1), words("c"))
        ]
    );
    assert_eq!(owed[0].press, s.presses_for(&ses(1)).unwrap()[0]);
    assert_eq!(owed[1].press.pin, two.id);
    // A page, then the page after it.
    let first = s.pending_presses(0, 2).unwrap();
    assert_eq!(first, owed[..2]);
    assert_eq!(s.pending_presses(first[1].press.seq, 2).unwrap(), owed[2..]);
    // A press told is no longer read.
    assert!(s.press_delivered(owed[1].press.seq).unwrap());
    assert_eq!(
        s.pending_presses(0, 10).unwrap(),
        [owed[0].clone(), owed[2].clone()]
    );
}

#[test]
fn a_press_is_the_next_version_kept_for_the_owner_until_told() {
    let mut s = store();
    session(&s, 1, "subagent");
    let blocks = vec![
        choice("q", "Which?", &["One", "Two"]),
        buttons("row", &["Retry"]),
        checklist("todo", &[("a", false)]),
        input("note"),
        text("No press"),
    ];
    let pin = set(&mut s, 1, &pin_set("p", blocks), "10:00");
    let presses = [
        ("q", Press::Choose { index: 1 }),
        ("row", Press::Button { id: bid("b0") }),
        (
            "todo",
            Press::Tick {
                item: bid("a"),
                done: true,
            },
        ),
        (
            "note",
            Press::Input {
                text: "Check the pool".to_owned(),
            },
        ),
    ];
    let mut now = pin.clone();
    for (n, (block, what)) in presses.iter().enumerate() {
        let out = press(&mut s, &now, block, what.clone()).unwrap();
        let PinsChange::Changed { pin: next } = out.change else {
            panic!()
        };
        assert_eq!(next.version, now.version + 1);
        assert_eq!(next.updated_at, pin.updated_at, "a press leaves it");
        assert_eq!(
            out.told,
            Some(PinTold {
                owner: ses(1),
                pressed: PinPressed {
                    key: bid("p"),
                    version: now.version,
                    block: bid(block),
                    press: what.clone(),
                    at: Timestamp::from(t("12:00")),
                },
            })
        );
        assert_eq!(listed(&s)[0], *next);
        now = *next;
        assert_eq!(s.presses_for(&ses(1)).unwrap().len(), n + 1);
    }
    assert!(!now.waits_on_you);
    let kept = s.presses_for(&ses(1)).unwrap();
    assert_eq!(
        kept.iter().map(|p| p.pressed.version).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert!(kept.iter().all(|p| p.pin == pin.id));
    assert!(s.press_delivered(kept[0].seq).unwrap());
    assert!(!s.press_delivered(kept[0].seq).unwrap());
    assert_eq!(s.presses_for(&ses(1)).unwrap().len(), 3);
    assert!(s.presses_for(&ses(2)).unwrap().is_empty());
    // At the version you saw, and only what the pin has.
    refused(
        press(&mut s, &pin, "q", Press::Choose { index: 0 }),
        ApiErrorCode::Conflict,
        None,
    );
    for (block, what, path) in [
        ("nope", Press::Choose { index: 0 }, "block"),
        ("q", Press::Choose { index: 2 }, "press.index"),
        ("row", Press::Button { id: bid("b9") }, "press.id"),
        (
            "todo",
            Press::Tick {
                item: bid("z"),
                done: true,
            },
            "press.item",
        ),
        ("q", Press::Button { id: bid("b0") }, "press.press"),
        (
            "note",
            Press::Input {
                text: String::new(),
            },
            "press.text",
        ),
    ] {
        refused(
            press(&mut s, &now, block, what),
            ApiErrorCode::InvalidParams,
            Some(path),
        );
    }
    refused(
        s.press_pin(
            &PressPin {
                pin: "pin_00000000000000000000000009".parse().unwrap(),
                version: 1,
                block: bid("q"),
                press: Press::Choose { index: 0 },
            },
            t("12:00"),
        ),
        ApiErrorCode::NotFound,
        None,
    );
    assert_eq!(listed(&s)[0], now, "nothing refused was written");
}

/// A built-in pin of `blocks`, by you, as the daemon will make one: no session, no key.
fn builtin(s: &Store, blocks: &[Block]) -> Pin {
    s.connection()
        .execute(
            "INSERT INTO pins (id, kind, by, title, wide, version, updated_at, blocks)
             VALUES (?1, 'today', '{\"by\":\"you\"}', 'Today', 0, 1, 0, ?2)",
            params![PIN, serde_json::to_string(blocks).unwrap()],
        )
        .unwrap();
    listed(s).pop().unwrap()
}

fn kept_presses(s: &Store) -> i64 {
    s.connection()
        .query_row("SELECT count(*) FROM pin_presses", [], |r| r.get(0))
        .unwrap()
}

/// A pin no agent owns takes your ticks, each its next version and yours alone: nothing is
/// kept for anyone, and its own refusals hold as for any pin.
#[test]
fn a_pin_no_agent_owns_takes_your_ticks_and_tells_no_one() {
    let mut s = store();
    let pin = builtin(
        &s,
        &[checklist("today", &[("dana", false), ("ops-7", false)])],
    );
    assert_eq!(pin.by, PinBy::You);
    let tick = |item: &str, done| Press::Tick {
        item: bid(item),
        done,
    };
    let out = press(&mut s, &pin, "today", tick("dana", true)).unwrap();
    assert_eq!(out.told, None);
    let PinsChange::Changed { pin: ticked } = out.change else {
        panic!()
    };
    assert_eq!(ticked.version, 2);
    let Block::Checklist(list) = &ticked.blocks[0] else {
        panic!()
    };
    assert_eq!(
        list.items.iter().map(|i| i.done).collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(listed(&s)[0], *ticked);
    assert_eq!(kept_presses(&s), 0, "no one to tell");

    let unticked = pressed(&mut s, &ticked, "today", tick("dana", false));
    assert_eq!(unticked.version, 3);
    refused(
        press(&mut s, &ticked, "today", tick("ops-7", true)),
        ApiErrorCode::Conflict,
        None,
    );
    refused(
        press(&mut s, &unticked, "today", tick("nobody", true)),
        ApiErrorCode::InvalidParams,
        Some("press.item"),
    );
    assert_eq!(listed(&s)[0], unticked, "nothing refused was written");
    assert_eq!(kept_presses(&s), 0);
}

/// Any other press on a pin no agent owns is refused at `press`, in words: nothing would read
/// it. Before its version or its block is looked at, since none of them could make it go.
#[test]
fn a_pin_no_agent_owns_takes_no_answers() {
    let mut s = store();
    let pin = builtin(
        &s,
        &[
            choice("q", "Which?", &["One", "Two"]),
            buttons("row", &["Retry"]),
            input("note"),
            checklist("today", &[("dana", false)]),
        ],
    );
    let mut stale = pin.clone();
    stale.version = 9;
    for (block, what) in [
        ("q", Press::Choose { index: 0 }),
        ("row", Press::Button { id: bid("b0") }),
        (
            "note",
            Press::Input {
                text: "Check the pool".to_owned(),
            },
        ),
    ] {
        for at in [&pin, &stale] {
            let e = press(&mut s, at, block, what.clone()).unwrap_err();
            let CallError::Refused(e) = &e else {
                panic!("{e:?}")
            };
            assert_eq!(e.message, "This pin takes no answers.", "{block}");
            refused(
                press(&mut s, at, block, what.clone()),
                ApiErrorCode::InvalidParams,
                Some("press"),
            );
        }
    }
    assert_eq!(listed(&s)[0], pin, "nothing was written");
    assert_eq!(kept_presses(&s), 0);
}

#[test]
fn a_pin_whose_owner_ended_takes_no_press_until_it_is_queued_again() {
    let mut s = store();
    session(&s, 1, "subagent");
    let pin = set(
        &mut s,
        1,
        &pin_set("p", vec![choice("q", "Which?", &["A", "B"])]),
        "10:00",
    );
    assert!(!pin.resting);
    assert!(pin.waits_on_you);
    end(&s, 1);
    refused(
        press(&mut s, &pin, "q", Press::Choose { index: 0 }),
        ApiErrorCode::Unavailable,
        None,
    );
    let mut expected_resting = pin.clone();
    expected_resting.resting = true;
    expected_resting.waits_on_you = false;
    assert_eq!(listed(&s), [expected_resting], "it stays, resting");
    assert!(s.presses_for(&ses(1)).unwrap().is_empty());
    again(&s, 1);
    assert_eq!(listed(&s), std::slice::from_ref(&pin), "back to waiting");
    press(&mut s, &pin, "q", Press::Choose { index: 0 }).unwrap();
}

#[test]
fn a_pin_leaves_at_its_until_and_a_set_brings_it_back() {
    let mut s = store();
    session(&s, 1, "subagent");
    let mut until = pin_set("p", vec![text("x")]);
    until.until = Some(Timestamp::from(t("11:00")));
    let pin = set(&mut s, 1, &until, "10:00");
    assert_eq!(s.next_wake().unwrap(), Some(Timestamp::from(t("11:00"))));
    assert!(s.wake(t("10:59")).unwrap().pins.is_empty());
    assert_eq!(
        s.wake(t("11:00")).unwrap().pins,
        [PinsChange::Removed { id: pin.id.clone() }]
    );
    assert!(listed(&s).is_empty());
    assert_eq!(s.next_wake().unwrap(), None);
    until.until = Some(Timestamp::from(t("12:00")));
    let back = set(&mut s, 1, &until, "11:30");
    assert_eq!((back.id, back.version), (pin.id, 2));
    // A store started after its until removes it at once.
    assert_eq!(s.resume(t("12:00")).unwrap().pins.len(), 1);
}

#[test]
fn a_set_that_needs_room_evicts_the_resting_pin_set_longest_ago() {
    let mut s = store();
    for n in 1..=8 {
        session(&s, n, "lead");
    }
    for n in 1..=7 {
        for key in ["a", "b", "c", "d"] {
            set(
                &mut s,
                n,
                &pin_set(key, vec![text(key)]),
                &format!("10:{n:02}"),
            );
        }
    }
    assert_eq!(shown_count(&s), i64::try_from(AGENT_ROOM).unwrap());
    // Nothing rests: the page is full.
    refused(
        s.set_pin(&ses(8), &pin_set("a", vec![text("a")]), t("11:00")),
        ApiErrorCode::Unavailable,
        None,
    );
    // Sessions 3 and 2 end; 2's pins were set longer ago, its "a" first.
    let oldest = listed(&s)
        .into_iter()
        .find(|p| {
            p.by == PinBy::Agent {
                kind: AgentKind::Lead,
                session: ses(2),
            }
        })
        .unwrap();
    end(&s, 3);
    end(&s, 2);
    let out = s
        .set_pin(&ses(8), &pin_set("a", vec![text("a")]), t("11:01"))
        .unwrap();
    assert_eq!(out.changes.len(), 2, "{out:?}");
    assert_eq!(
        out.changes[0],
        PinsChange::Removed {
            id: oldest.id.clone()
        }
    );
    assert_eq!(shown_count(&s), i64::try_from(AGENT_ROOM).unwrap());
    let gone: String = s
        .connection()
        .query_row(
            "SELECT gone FROM pins WHERE id=?1",
            [oldest.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(gone, "evicted");
    // Unlike your unpin, an evicted key is set again once its session is back, given room.
    again(&s, 2);
    s.unpin_pin(&UnpinPin { pin: out.pin }, t("11:02")).unwrap();
    let back = set(&mut s, 2, &pin_set("a", vec![text("a")]), "11:03");
    assert_eq!((back.id, back.version), (oldest.id, 2));
}

#[test]
fn a_pin_that_fits_only_unanswered_is_refused() {
    let mut s = store();
    session(&s, 1, "lead");
    let items: Vec<String> = (0..30).map(|n| format!("item{n:02}")).collect();
    let make = |pad: usize| {
        // Five of the largest blocks, at three bytes a character, and a pad to find the edge.
        let mut blocks: Vec<Block> = (0..5).map(|_| text(&"€".repeat(4000))).collect();
        blocks.push(text(&"y".repeat(pad.max(1))));
        blocks.push(choice(
            "q",
            "Which?",
            &["One", "Two", "Three", "Four", "Five", "Six"],
        ));
        blocks.push(buttons("row", &["Retry", "Approve"]));
        blocks.push(checklist(
            "todo",
            &items
                .iter()
                .map(|i| (i.as_str(), false))
                .collect::<Vec<_>>(),
        ));
        pin_set("big", blocks)
    };
    let fits = |s: &mut Store, pad| s.set_pin(&ses(1), &make(pad), t("10:00")).is_ok();
    // The largest pad that sets.
    let (mut lo, mut hi) = (1usize, 4000usize);
    assert!(fits(&mut s, lo) && !fits(&mut s, hi));
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if fits(&mut s, mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let mut pin = set(&mut s, 1, &make(lo), "10:00");
    // The one byte more would have fit as it came, unanswered.
    let mut over = pin.clone();
    over.blocks = make(hi).blocks;
    over.version = 1;
    over.check().unwrap();
    // Every item ticked, the pin is still within its bounds.
    for item in &items {
        pin = pressed(
            &mut s,
            &pin,
            "todo",
            Press::Tick {
                item: bid(item),
                done: true,
            },
        );
    }
    pin = pressed(&mut s, &pin, "q", Press::Choose { index: 5 });
    pin = pressed(&mut s, &pin, "row", Press::Button { id: bid("b1") });
    pin.check().unwrap();
    assert!(serde_json::to_vec(&pin).unwrap().len() <= MAX_PIN_BYTES);
    listed(&s);
}

// ---------------------------------------------------------------------------------------------
// The schema's own rules (V48), each by plain SQL.

const PIN: &str = "pin_00000000000000000000000001";

/// Pin `n` of session `session` (none: a built-in, My MRs of bridge `b{n}`, by it).
fn raw(c: &Connection, n: u32, session: Option<u32>) -> rusqlite::Result<usize> {
    let bridge = session.is_none().then(|| format!("b{n}"));
    c.execute(
        "INSERT INTO pins (id, kind, session, key, by, bridge_id, title, wide, version,
          updated_at, blocks)
         VALUES (?1, ?2, ?3, ?4, iif(?5 IS NULL, NULL, json_object('by','bridge','bridge',?5)),
          ?5, 'Pin', 0, 1, 0, '[]')",
        params![
            format!("pin_{n:026}"),
            if session.is_some() { "agent" } else { "my_mrs" },
            session.map(|s| ses(s).as_str().to_owned()),
            session.map(|_| format!("k{n}")),
            bridge,
        ],
    )
}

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

#[test]
fn what_a_pin_is_never_changes_and_it_is_kept() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "subagent");
    takes(raw(c, 1, Some(1)));
    for column in ["seq", "id", "kind", "session", "key", "by"] {
        aborts(
            sql(c, &format!("UPDATE pins SET {column}={column}")),
            "a pin is what it was made as",
        );
    }
}

#[test]
fn a_pin_changes_only_by_its_next_version() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "subagent");
    takes(raw(c, 1, Some(1)));
    c.execute(
        "INSERT INTO workstreams (id, title, state, created_at, updated_at)
         VALUES ('ws_00000000000000000000000002', 'Another', 'doing', 0, 0)",
        [],
    )
    .unwrap();
    let why = "a pin changes only by its next version";
    aborts(sql(c, "UPDATE pins SET version=3"), why);
    takes(sql(c, "UPDATE pins SET version=2"));
    aborts(sql(c, "UPDATE pins SET version=1"), why);
    for change in [
        "title='Other'",
        &format!("workstream_id='{WS}', workstream='t'"),
        "workstream='u'",
        "workstream_id='ws_00000000000000000000000002'",
        "bridge_id='gitlab'",
        "wide=1",
        "until=5",
        "blocks='[{}]'",
        "ticked='[{}]'",
        "updated_at=5",
    ] {
        aborts(sql(c, &format!("UPDATE pins SET {change}")), why);
        takes(sql(
            c,
            &format!("UPDATE pins SET {change}, version=version+1"),
        ));
    }
    // A field's words raise it with nothing shown changing.
    takes(sql(c, "UPDATE pins SET version=version+1"));
    // Leaving the page empties it with no new version.
    takes(sql(
        c,
        "UPDATE pins SET gone='expired', gone_at=1, blocks='[]', ticked='[]'",
    ));
}

#[test]
fn a_pin_that_left_comes_back_only_by_a_set_unless_you_unpinned_it() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "subagent");
    let why = "a pin that left comes back only by a set";
    for (n, gone) in [(1, "expired"), (2, "evicted")] {
        takes(raw(c, n, Some(1)));
        let at = format!("WHERE id='pin_{n:026}'");
        takes(sql(
            c,
            &format!("UPDATE pins SET gone='{gone}', gone_at=1 {at}"),
        ));
        aborts(
            sql(c, &format!("UPDATE pins SET gone='unpinned' {at}")),
            why,
        );
        aborts(
            sql(c, &format!("UPDATE pins SET gone=NULL, gone_at=NULL {at}")),
            why,
        );
        aborts(sql(c, &format!("UPDATE pins SET title='x' {at}")), why);
        // Nor does it change while gone, even as a next version.
        aborts(
            sql(
                c,
                &format!("UPDATE pins SET title='x', version=version+1 {at}"),
            ),
            why,
        );
        takes(sql(
            c,
            &format!("UPDATE pins SET gone=NULL, gone_at=NULL, version=version+1 {at}"),
        ));
    }
    takes(raw(c, 3, Some(1)));
    let at = "WHERE id='pin_00000000000000000000000003'";
    takes(sql(
        c,
        &format!("UPDATE pins SET gone='unpinned', gone_at=1 {at}"),
    ));
    aborts(
        sql(
            c,
            &format!("UPDATE pins SET gone=NULL, gone_at=NULL, version=version+1 {at}"),
        ),
        why,
    );
    aborts(sql(c, &format!("UPDATE pins SET gone_at=2 {at}")), why);
}

#[test]
fn an_owner_that_ended_neither_sets_nor_takes_a_press() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "subagent");
    takes(raw(c, 1, Some(1)));
    end(&s, 1);
    let why = "its owner has ended";
    aborts(sql(c, "UPDATE pins SET version=version+1"), why);
    aborts(raw(c, 2, Some(1)), why);
    // Leaving the page is not a version.
    takes(sql(c, "UPDATE pins SET gone='evicted', gone_at=1"));
    again(&s, 1);
    takes(raw(c, 2, Some(1)));
}

#[test]
fn room_is_four_a_session_twenty_eight_for_agents_and_thirty_two_in_all() {
    let s = store();
    let c = s.connection();
    let why = "no room for this pin";
    for n in 1..=9 {
        session(&s, n, "lead");
    }
    // A pin of session 9 and a built-in, both gone, to come back later.
    takes(raw(c, 40, Some(9)));
    takes(raw(c, 41, None));
    for seq in [1, 2] {
        takes(sql(
            c,
            &format!("UPDATE pins SET gone='expired', gone_at=1 WHERE seq={seq}"),
        ));
    }
    for n in 1..=4 {
        takes(raw(c, n, Some(1)));
    }
    aborts(raw(c, 5, Some(1)), why);
    // Back after it left needs room too.
    takes(sql(
        c,
        "UPDATE pins SET gone='expired', gone_at=1 WHERE key='k4'",
    ));
    takes(raw(c, 5, Some(1)));
    aborts(
        sql(
            c,
            "UPDATE pins SET gone=NULL, gone_at=NULL, version=2 WHERE key='k4'",
        ),
        why,
    );
    for n in 6..=29 {
        takes(raw(c, n, Some(n.div_ceil(4))));
    }
    // 28 agents' pins: a 29th is refused even in a session with room, new or back.
    aborts(raw(c, 30, Some(8)), why);
    let back = |n: u32| {
        sql(
            c,
            &format!(
                "UPDATE pins SET gone=NULL, gone_at=NULL, version=version+1
                 WHERE id='pin_{n:026}'"
            ),
        )
    };
    aborts(back(40), why);
    for n in 31..=34 {
        takes(raw(c, n, None));
    }
    aborts(raw(c, 35, None), why);
    aborts(back(41), why);
    assert_eq!(shown_count(&s), i64::try_from(MAX_PINS).unwrap());
}

#[test]
fn a_press_is_kept_for_its_pins_owner_as_it_was() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "subagent");
    session(&s, 2, "subagent");
    takes(raw(c, 1, Some(1)));
    let insert = |session: u32| {
        c.execute(
            "INSERT INTO pin_presses (pin_id, session, version, pressed) VALUES (?1, ?2, 1, '{}')",
            params![PIN, ses(session).as_str()],
        )
    };
    aborts(insert(2), "a press is told to its pin's owner");
    takes(insert(1));
    aborts(insert(1), "UNIQUE");
    aborts(
        sql(c, "UPDATE pin_presses SET version=2"),
        "a press is what it was",
    );
    takes(sql(c, "DELETE FROM pin_presses"));
}

#[test]
fn a_pin_row_holds_together() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "subagent");
    let me = format!("'{}'", ses(1).as_str());
    // A built-in's row, by you: each case changes some of it.
    let insert = |changes: &[(&str, &str)]| {
        let mut row = vec![
            ("id", format!("'{PIN}'")),
            ("kind", "'today'".to_owned()),
            ("session", "NULL".to_owned()),
            ("key", "NULL".to_owned()),
            ("by", "'{\"by\":\"you\"}'".to_owned()),
            ("title", "'Pin'".to_owned()),
            ("workstream_id", "NULL".to_owned()),
            ("workstream", "NULL".to_owned()),
            ("wide", "0".to_owned()),
            ("version", "1".to_owned()),
            ("updated_at", "0".to_owned()),
            ("blocks", "'[]'".to_owned()),
            ("ticked", "'[]'".to_owned()),
            ("gone", "NULL".to_owned()),
            ("gone_at", "NULL".to_owned()),
        ];
        for (column, value) in changes {
            row.iter_mut().find(|r| r.0 == *column).unwrap().1 = (*value).to_owned();
        }
        let (columns, values): (Vec<&str>, Vec<String>) = row.into_iter().unzip();
        sql(
            c,
            &format!(
                "INSERT INTO pins ({}) VALUES ({})",
                columns.join(", "),
                values.join(", ")
            ),
        )
    };
    for changes in [
        // An agent's pin has its session and its key, and no byline; another's, the reverse.
        vec![
            ("kind", "'agent'"),
            ("session", me.as_str()),
            ("by", "NULL"),
        ],
        vec![
            ("kind", "'agent'"),
            ("session", me.as_str()),
            ("key", "'k'"),
        ],
        vec![("key", "'k'")],
        vec![("session", me.as_str()), ("key", "'k'"), ("by", "NULL")],
        vec![("by", "NULL")],
        vec![("by", "'not json'")],
        // A workstream by id and title together.
        vec![("workstream_id", &format!("'{WS}'"))],
        vec![("workstream", "'Title'")],
        // Gone with its time, for one of its reasons.
        vec![("gone", "'expired'")],
        vec![("gone_at", "1")],
        vec![("gone", "'hidden'"), ("gone_at", "1")],
        vec![("wide", "2")],
        vec![("version", "0")],
        vec![("version", "4294967296")],
        vec![("blocks", "'not json'")],
        vec![("blocks", "json_array(printf('%.65536c', 'x'))")],
        vec![("ticked", "'not json'")],
    ] {
        aborts(insert(&changes), CHECK);
    }
    takes(insert(&[
        ("kind", "'agent'"),
        ("session", me.as_str()),
        ("key", "'k'"),
        ("by", "NULL"),
        ("workstream_id", &format!("'{WS}'")),
        ("workstream", "'Title'"),
        ("version", "4294967295"),
        ("blocks", "json_array(printf('%.65530c', 'x'))"),
    ]));
}
